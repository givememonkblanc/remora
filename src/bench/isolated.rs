//! Private pipes carry one fixture per worker. Only the chosen loopback port comes back.
use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

#[derive(serde::Deserialize, Serialize)]
enum Worker {
    Provider(String),
    Router {
        options: Options,
        keys: Keys,
        provider_port: u16,
    },
}

fn valid_port(port: u16) -> bool {
    port > 1024 && !matches!(port, 8341 | 18098)
}

pub async fn worker() -> Result<()> {
    let mut input = BufReader::new(tokio::io::stdin().take(4096));
    let mut line = String::new();
    input.read_line(&mut line).await?;
    let (listener, app) = match serde_json::from_str::<Worker>(&line)? {
        Worker::Provider(key) => mock(&key).await?,
        Worker::Router {
            options,
            keys,
            provider_port,
        } => {
            options.validate()?;
            ensure!(valid_port(provider_port), "invalid mock port");
            gateway(options, &keys, provider_port, None).await?
        }
    };
    let port = listener.local_addr()?.port();
    ensure!(valid_port(port), "reserved port");
    println!("{port}");
    // EOF on the private pipe also stops the worker if the driver disappears.
    tokio::select! {
        result = axum::serve(listener, app).into_future() => result?,
        _ = input.read_u8() => (),
    }
    Ok(())
}

async fn start(role: Worker) -> Result<(Child, u16)> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--bench-worker")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut message = serde_json::to_vec(&role)?;
    message.push(b'\n');
    child.stdin.as_mut().unwrap().write_all(&message).await?;
    let mut answer = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    timeout(Duration::from_secs(10), answer.read_line(&mut line)).await??;
    let port = line.trim().parse()?;
    ensure!(valid_port(port), "invalid worker port");
    Ok((child, port))
}

pub async fn run(o: Options, reverse: bool) -> Result<Report> {
    o.validate()?;
    let keys = Keys::new();
    let (provider, provider_port) = start(Worker::Provider(keys.provider.clone())).await?;
    let (router, gateway_port) = start(Worker::Router {
        options: o,
        keys: keys.clone(),
        provider_port,
    })
    .await?;
    let pids = [
        std::process::id(),
        provider.id().unwrap(),
        router.id().unwrap(),
    ];
    let result = measure(
        o,
        keys,
        provider_port,
        gateway_port,
        false,
        Some(pids),
        reverse,
    )
    .await;
    for mut child in [router, provider] {
        drop(child.stdin.take());
        ensure!(
            timeout(Duration::from_secs(5), child.wait())
                .await??
                .success(),
            "worker exited"
        );
    }
    result
}

// Linux /proc reports user and system CPU in clock ticks. Keep native units.
fn ticks(pid: u32) -> Option<u64> {
    let data = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = data.rsplit_once(')')?.1.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    user.checked_add(fields.next()?.parse().ok()?)
}

#[derive(Serialize)]
pub(super) struct CpuTicks {
    driver: u64,
    provider: u64,
    router: u64,
}

pub(super) fn cpu(pids: [u32; 3]) -> Option<CpuTicks> {
    Some(CpuTicks {
        driver: ticks(pids[0])?,
        provider: ticks(pids[1])?,
        router: ticks(pids[2])?,
    })
}

impl CpuTicks {
    pub(super) fn since(self, start: Self) -> Self {
        Self {
            driver: self.driver.saturating_sub(start.driver),
            provider: self.provider.saturating_sub(start.provider),
            router: self.router.saturating_sub(start.router),
        }
    }
}
