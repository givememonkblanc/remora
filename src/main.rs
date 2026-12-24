mod playground;
mod sandbox;
use anyhow::{Result, ensure};
use remora::config::Config;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

fn write_secret_file(path: &Path, content: &str) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4().simple()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn ensure_quickstart_config(port: u16) -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("HOME not set"))?;
    let cfg_dir = home.join(".config").join("remora");
    let cfg_path = cfg_dir.join("router.json");
    if cfg_path.is_file() {
        return Ok(cfg_path);
    }
    std::fs::create_dir_all(&cfg_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&cfg_dir, std::fs::Permissions::from_mode(0o700));
    }
    let op_key = cfg_dir.join("operator.key");
    let manta_key = cfg_dir.join("manta.key");
    for key_path in [&op_key, &manta_key] {
        if !key_path.is_file() {
            let key = format!("{}{}\n", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            write_secret_file(key_path, &key)?;
        }
    }
    let state_dir = home.join(".local").join("state").join("remora");
    std::fs::create_dir_all(&state_dir)?;
    let state_file = state_dir.join("ledger.sqlite");
    let doc = json!({
        "port": port,
        "tokenFile": op_key,
        "stateFile": state_file,
        "customerKeyFiles": {
            "manta": manta_key,
        },
        "models": [],
        "aliases": {},
        "rules": {}
    });
    write_secret_file(
        &cfg_path,
        &format!("{}\n", serde_json::to_string_pretty(&doc)?),
    )?;
    Ok(cfg_path)
}

async fn check(config: Config) -> Result<bool> {
    let token = config.token.clone();
    let models: Vec<_> = config
        .models
        .iter()
        .map(|m| {
            (
                m.id.clone(),
                m.engine().to_owned(),
                m.streaming != Some(false),
                m.tools == Some(true),
                m.queue_ms + m.timeout_ms + 7500,
            )
        })
        .collect();
    let last = Arc::new(Mutex::new(Value::Null));
    let capture = last.clone();
    let (listener, app) = remora::bind(
        Config {
            port: 0,
            state_file: None,
            rules: Default::default(),
            mock_prepaid: false,
            ..config
        },
        None,
        Arc::new(move |event| {
            if event["phase"] == "model" {
                *capture.lock().unwrap() = event;
            }
        }),
    )
    .await?;
    let url = format!("http://{}/v1/chat/completions", listener.local_addr()?);
    let server = tokio::spawn(axum::serve(listener, app).into_future());
    let client = remora::client()?;
    let mut success = true;
    for (id, runtime, streaming, tools, timeout) in models {
        let mut checks = json!({});
        for (name, stream, tool) in [
            ("json", false, false),
            ("sse", true, false),
            ("sse-tools", true, true),
            ("json-tools", false, true),
        ] {
            if (stream && !streaming) || (tool && (!tools || stream != streaming)) {
                continue;
            }
            let trace = Uuid::new_v4().to_string();
            let prompt = if tool {
                "Call remora_ping with no arguments."
            } else {
                "Reply with OK."
            };
            let mut body = json!({"model":id,"messages":[{"role":"user","content":prompt}],"stream":stream,"max_tokens":64});
            if tool {
                body["tools"] = json!([{"type":"function","function":{"name":"remora_ping","parameters":{"type":"object","properties":{}}}}]);
            }
            let ok = async {
                let mut response = client
                    .post(&url)
                    .bearer_auth(&token)
                    .header("x-trace-id", &trace)
                    .timeout(Duration::from_millis(timeout))
                    .json(&body)
                    .send()
                    .await
                    .ok()?
                    .error_for_status()
                    .ok()?;
                while response.chunk().await.ok()?.is_some() {}
                let sample = last.lock().unwrap();
                Some(
                    sample["trace"] == trace
                        && sample["result"] == "ok"
                        && (!tool || (sample["calls"] == 1 && sample["finish"] == "tool_calls")),
                )
            }
            .await
            .unwrap_or(false);
            checks[name] = json!(ok);
        }
        let ok = checks.as_object().unwrap().values().all(|v| v == true);
        success &= ok;
        println!(
            "{}",
            json!({"model":id,"runtime":runtime,"checks":checks,"ok":ok})
        );
    }
    server.abort();
    Ok(success)
}

struct ModelDelta {
    id: String,
    completed: u64,
    micro_usd: f64,
    simple: u64,
    quality: u64,
}

async fn fetch_metrics_snapshot(
    client: &reqwest::Client,
    port: u16,
    op_key: &str,
) -> std::collections::BTreeMap<String, (u64, f64, u64, u64)> {
    let mut out = std::collections::BTreeMap::new();
    let Ok(resp) = client
        .get(format!("http://127.0.0.1:{port}/metrics"))
        .bearer_auth(op_key)
        .timeout(Duration::from_millis(800))
        .send()
        .await
    else {
        return out;
    };
    let Ok(val) = resp.json::<Value>().await else {
        return out;
    };
    let Some(models) = val.get("models").and_then(Value::as_array) else {
        return out;
    };
    for m in models {
        let Some(id) = m.get("id").and_then(Value::as_str) else {
            continue;
        };
        let completed = m.get("completed").and_then(Value::as_u64).unwrap_or(0);
        let micro_usd = m
            .get("estimatedMicroUsd")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let simple = m.get("adaptiveSimple").and_then(Value::as_u64).unwrap_or(0);
        let quality = m
            .get("adaptiveQuality")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.insert(id.to_owned(), (completed, micro_usd, simple, quality));
    }
    out
}

async fn run_wrapped_tool(cmd: &str, tool_args: &[String]) -> Result<bool> {
    let port: u16 = std::env::var("REMORA_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8343);
    let cfg_path = ensure_quickstart_config(port)?;
    let cfg_dir = cfg_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid config path"))?;
    let manta_key = std::fs::read_to_string(cfg_dir.join("manta.key"))?
        .trim()
        .to_owned();
    let op_key = std::fs::read_to_string(cfg_dir.join("operator.key"))
        .unwrap_or_default()
        .trim()
        .to_owned();

    let client = remora::client()?;
    let health_url = format!("http://127.0.0.1:{port}/healthz");
    let already_up = client
        .get(&health_url)
        .timeout(Duration::from_millis(300))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success());

    let mut spawned_daemon = if !already_up {
        let exe = std::env::current_exe()?;
        let child = std::process::Command::new(exe)
            .arg("route")
            .arg(&cfg_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;
        let mut ready = false;
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if client
                .get(&health_url)
                .timeout(Duration::from_millis(250))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                ready = true;
                break;
            }
        }
        ensure!(ready, "Remora failed to start on 127.0.0.1:{port}");
        Some(child)
    } else {
        None
    };

    let before = if !op_key.is_empty() {
        fetch_metrics_snapshot(&client, port, &op_key).await
    } else {
        Default::default()
    };

    let status = std::process::Command::new(cmd)
        .args(tool_args)
        .env("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("ANTHROPIC_API_KEY", &manta_key)
        .env("OPENAI_BASE_URL", format!("http://127.0.0.1:{port}/v1"))
        .env("OPENAI_API_KEY", &manta_key)
        .status();

    let after = if !op_key.is_empty() {
        fetch_metrics_snapshot(&client, port, &op_key).await
    } else {
        Default::default()
    };

    if let Some(ref mut daemon) = spawned_daemon {
        let _ = daemon.kill();
        let _ = daemon.wait();
    }

    let mut deltas = Vec::new();
    for (id, (c_after, usd_after, s_after, q_after)) in &after {
        let (c_before, usd_before, s_before, q_before) =
            before.get(id).copied().unwrap_or((0, 0.0, 0, 0));
        let dc = c_after.saturating_sub(c_before);
        if dc > 0 {
            deltas.push(ModelDelta {
                id: id.clone(),
                completed: dc,
                micro_usd: (usd_after - usd_before).max(0.0),
                simple: s_after.saturating_sub(s_before),
                quality: q_after.saturating_sub(q_before),
            });
        }
    }
    if !deltas.is_empty() {
        deltas.sort_by(|a, b| b.completed.cmp(&a.completed).then_with(|| a.id.cmp(&b.id)));
        let turns: u64 = deltas.iter().map(|d| d.completed).sum();
        let total_usd: f64 = deltas.iter().map(|d| d.micro_usd).sum::<f64>() / 1_000_000.0;
        let simple_turns: u64 = deltas.iter().map(|d| d.simple).sum();
        let quality_turns: u64 = deltas.iter().map(|d| d.quality).sum();
        let breakdown: Vec<String> = deltas
            .iter()
            .map(|d| format!("{} ({})", d.id, d.completed))
            .collect();
        eprintln!("\n┌─ Remora Session Summary ─────────────────────────────────────┐");
        if simple_turns > 0 || quality_turns > 0 {
            eprintln!(
                "  {turns} turns · ${total_usd:.4} actual ({simple_turns} routine · {quality_turns} flagship)"
            );
        } else {
            eprintln!("  {turns} turns · ${total_usd:.4} actual");
        }
        eprintln!("  Models: {}", breakdown.join(", "));
        eprintln!("  Console: http://127.0.0.1:{port}/console?page=overview");
        eprintln!("└──────────────────────────────────────────────────────────────┘");
    }

    let status = status.map_err(|e| anyhow::anyhow!("Failed to launch `{cmd}`: {e}"))?;
    Ok(status.success())
}

async fn run() -> Result<bool> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("--help");
    match mode {
        "--bench-worker" if args.len() == 1 => remora::bench::worker().await?,
        "bench" if args[1..] == ["--verify"] || args[1..] == ["--isolated", "--verify"] => {
            let (passed, runs) = remora::bench::verify_mode(args.len() == 3).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({"passed":passed,"runs":runs}))?
            );
            return Ok(passed);
        }
        "bench" if args.get(1).is_some_and(|s| s == "--isolated") => {
            let options = remora::bench::Options::parse(&args[2..])?;
            let report = remora::bench::run_isolated(options, false).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(report.checks_passed());
        }
        "bench" => {
            let wal = args.get(1).is_some_and(|s| s == "--wal");
            let options = remora::bench::Options::parse(&args[1 + usize::from(wal)..])?;
            let report = remora::bench::run_with_storage(options, wal).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(report.checks_passed());
        }
        "keygen" => {
            use std::io::Write;
            ensure!(args.len() == 2, "key path");
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&args[1])?;
            writeln!(
                file,
                "{}{}",
                Uuid::new_v4().simple(),
                Uuid::new_v4().simple()
            )?;
            file.sync_all()?;
        }
        "arena-fit" if args.len() == 3 => {
            let mapping = serde_json::from_slice(&std::fs::read(&args[2])?)?;
            let fit = serde_json::from_reader(std::io::stdin().lock())?;
            let arena = remora::adaptive::import(&args[1], mapping, &fit)?;
            println!("{}", serde_json::to_string_pretty(&arena)?);
        }
        "plan" if args.len() == 3 => {
            let config = serde_json::from_slice(&std::fs::read(&args[1])?)?;
            let cases = serde_json::from_slice(&std::fs::read(&args[2])?)?;
            let report = remora::plan_offline(config, cases)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(report["passed"] == true);
        }
        "claude" => {
            return run_wrapped_tool("claude", &args[1..]).await;
        }
        "run" => {
            ensure!(args.len() >= 2, "usage: remora run <command> [args...]");
            return run_wrapped_tool(&args[1], &args[2..]).await;
        }
        "start" => {
            ensure!(args.len() <= 2, "start port");
            let port = match args.get(1) {
                Some(raw) => raw.parse::<u16>()?,
                None => 8343,
            };
            let cfg_path = ensure_quickstart_config(port)?;
            let mut config = Config::read(&cfg_path, false)?;
            if args.len() == 2 {
                config.port = port;
            }
            remora::serve_quickstart(config).await?;
        }
        "route" | "serve" | "check" => {
            ensure!(args.len() == 2, "configuration");
            let config = Config::read(Path::new(&args[1]), false)?;
            if mode == "check" {
                return check(config).await;
            }
            remora::serve(config, None).await?;
        }
        "playground" if args.len() == 1 || args[1..] == ["--html"] => {
            playground::run(args.len() == 2).await?;
        }
        "demo" | "sandbox" => {
            ensure!(
                args.iter().enumerate().skip(1).all(|(i, a)| {
                    !args[1..i].contains(a)
                        && (a == "--fail-primary"
                            || (mode == "sandbox"
                                && matches!(a.as_str(), "--prepaid" | "--serving")))
                }),
                "arguments"
            );
            sandbox::run(
                mode == "demo",
                args.iter().any(|s| s == "--fail-primary"),
                args.iter().any(|s| s == "--prepaid"),
                args.iter().any(|s| s == "--serving"),
            )
            .await?;
        }
        "-h" | "--help" => println!(
            "Remora — Adaptive Rust LLM Routing Gateway\n  remora start [PORT]          Zero-config local gateway + 1-click setup link (default 8343)\n  remora claude [ARGS...]      Run Claude Code through Remora with a live session cost receipt\n  remora run <CMD> [ARGS...]   Run any coding agent (aider, opencode, manta, ...) via Remora\n  remora playground [--html]   Open offline failover & margin simulator\n  remora bench [--wal | --isolated] [--requests 1000] [--rps 1000] [--concurrency 32]\n  remora bench [--isolated] --verify\n  remora keygen FILE\n  remora route CONFIG.json     Run with an explicit router.json (alias: serve)\n  remora arena-fit fin|manta MAP.json < FIT.json\n  remora plan CONFIG.json CASES.json\n  remora check CONFIG.json\n  remora demo [--fail-primary]\n  remora sandbox [--fail-primary] [--prepaid] [--serving]  (REMORA_TOKEN)"
        ),
        _ => anyhow::bail!("unknown command `{mode}`"),
    }
    Ok(true)
}
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("Remora error: {err:#}\nRun `remora --help` for usage.");
            ExitCode::from(2)
        }
    }
}
