use anyhow::{Context, Result};
use remora::{Engines, config::Config};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{process::Command, task::JoinHandle, time::sleep};

struct ManagedWorker {
    signature: (String, u16, usize, usize),
    handle: JoinHandle<()>,
}

async fn supervise(mut command: Command, running: Arc<AtomicBool>, id: String) {
    let mut backoff = 1;
    loop {
        let start = Instant::now();
        if let Ok(mut child) = command.spawn() {
            running.store(true, Ordering::Release);
            let _ = child.wait().await;
            running.store(false, Ordering::Release);
        }
        if start.elapsed() > Duration::from_secs(60) {
            backoff = 1;
        }
        eprintln!("Local engine unavailable {id}, retry in {backoff}s");
        sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}

fn spawn_workers(
    settings: &Config,
    existing: &mut HashMap<String, ManagedWorker>,
    engines: &mut Engines,
) -> Result<()> {
    let mut active_ids = HashMap::new();
    for model in &settings.models {
        let Some(file) = &model.gguf else {
            continue;
        };
        let port = model.port.context("port")?;
        let threads = model.threads.unwrap_or(2);
        let context = model.context.unwrap_or(4096);
        let sig = (file.display().to_string(), port, threads, context);
        active_ids.insert(model.id.clone(), sig.clone());

        if existing.get(&model.id).is_some_and(|w| w.signature == sig) {
            continue;
        }
        if let Some(old) = existing.remove(&model.id) {
            old.handle.abort();
        }
        let running = engines
            .entry(model.id.clone())
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone();
        running.store(false, Ordering::Release);

        let mut command = Command::new(settings.llama_server.as_ref().context("executable")?);
        command
            .arg("--model")
            .arg(file)
            .arg("--alias")
            .arg(&model.id)
            .args(["--host", "127.0.0.1", "--port"])
            .arg(port.to_string())
            .arg("--api-key-file")
            .arg(model.key_file.as_ref().context("key")?)
            .arg("--threads")
            .arg(threads.to_string())
            .arg("--parallel")
            .arg(model.parallel.to_string())
            .arg("--ctx-size")
            .arg((context * model.parallel).to_string())
            .args(["--no-webui", "--log-disable"])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let handle = tokio::spawn(supervise(command, running, model.id.clone()));
        existing.insert(
            model.id.clone(),
            ManagedWorker {
                signature: sig,
                handle,
            },
        );
    }

    existing.retain(|id, worker| {
        if active_ids.contains_key(id) {
            true
        } else {
            worker.handle.abort();
            false
        }
    });
    Ok(())
}

#[cfg(unix)]
fn spawn_sighup_reloader(
    path: PathBuf,
    port: u16,
    token: String,
    workers: Arc<Mutex<HashMap<String, ManagedWorker>>>,
    engines: Arc<Mutex<Engines>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(mut sighup) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        else {
            return;
        };
        let http = remora::client().ok();
        while sighup.recv().await.is_some() {
            match Config::read(&path, true) {
                Ok(next) => {
                    let reconciled = {
                        let mut w = workers.lock().unwrap();
                        let mut e = engines.lock().unwrap();
                        spawn_workers(&next, &mut w, &mut e)
                    };
                    if let Err(err) = reconciled {
                        eprintln!("remora-serving reload worker reconcile failed: {err}");
                        continue;
                    }
                    if let Some(ref c) = http {
                        let _ = c
                            .post(format!("http://127.0.0.1:{port}/admin/reload"))
                            .header("authorization", format!("Bearer {token}"))
                            .send()
                            .await;
                    }
                }
                Err(err) => {
                    eprintln!("remora-serving SIGHUP config reload rejected: {err}");
                }
            }
        }
    })
}

async fn run_with_path(path: &Path) -> Result<()> {
    let settings = Config::read(path, true)?;
    let port = settings.port;
    let token = settings.token.clone();
    let mut engines = Engines::new();
    let mut workers_map = HashMap::new();
    spawn_workers(&settings, &mut workers_map, &mut engines)?;

    let workers = Arc::new(Mutex::new(workers_map));
    let engines_shared = Arc::new(Mutex::new(engines.clone()));

    #[cfg(unix)]
    let reloader = spawn_sighup_reloader(
        path.to_path_buf(),
        port,
        token,
        Arc::clone(&workers),
        Arc::clone(&engines_shared),
    );

    let result = remora::serve(settings, Some(engines)).await;

    #[cfg(unix)]
    reloader.abort();
    for (_, w) in workers.lock().unwrap().drain() {
        w.handle.abort();
    }
    let _ = engines_shared;
    result
}

async fn run() -> Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .context("configuration")?;
    run_with_path(&path).await
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("remora-serving CONFIG.json · 서빙 설정과 실행 경로를 확인하세요.");
            ExitCode::from(2)
        }
    }
}
