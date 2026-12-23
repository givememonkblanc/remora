use anyhow::{Context, Result};
use remora::{Engines, config::Config};
use std::{
    path::PathBuf,
    process::{ExitCode, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{process::Command, task::JoinSet, time::sleep};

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

async fn run() -> Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .context("configuration")?;
    let settings = Config::read(&path, true)?;
    let mut engines = Engines::new();
    let mut workers = JoinSet::new();
    for model in &settings.models {
        let Some(file) = &model.gguf else {
            continue;
        };
        let running = Arc::new(AtomicBool::new(false));
        engines.insert(model.id.clone(), running.clone());
        let mut command = Command::new(settings.llama_server.as_ref().context("executable")?);
        command
            .arg("--model")
            .arg(file)
            .arg("--alias")
            .arg(&model.id)
            .args(["--host", "127.0.0.1", "--port"])
            .arg(model.port.context("port")?.to_string())
            .arg("--api-key-file")
            .arg(model.key_file.as_ref().context("key")?)
            .arg("--threads")
            .arg(model.threads.unwrap_or(2).to_string())
            .arg("--parallel")
            .arg(model.parallel.to_string())
            .arg("--ctx-size")
            .arg((model.context.unwrap_or(4096) * model.parallel).to_string())
            .args(["--no-webui", "--log-disable"])
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        workers.spawn(supervise(command, running, model.id.clone()));
    }
    let result = remora::serve(settings, Some(engines)).await;
    workers.shutdown().await;
    result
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
