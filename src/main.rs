mod playground;
mod sandbox;
use anyhow::{Result, ensure};
use remora::config::Config;
use serde_json::{Value, json};
use std::{
    path::Path,
    process::ExitCode,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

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
            "Remora by Manta\n  remora playground [--html]\n  remora bench [--wal | --isolated] [--requests 1000] [--rps 1000] [--concurrency 32]\n  remora bench [--isolated] --verify\n  remora keygen FILE\n  remora route CONFIG.json  (serve 별칭 지원)\n  remora arena-fit fin|manta MAP.json < FIT.json\n  remora plan CONFIG.json CASES.json\n  remora check CONFIG.json\n  remora demo [--fail-primary]\n  remora sandbox [--fail-primary] [--prepaid] [--serving]  (REMORA_TOKEN)"
        ),
        _ => anyhow::bail!("arguments"),
    }
    Ok(true)
}
#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(_) => {
            eprintln!("Remora 실행 인수와 설정을 확인하세요. remora --help");
            ExitCode::from(2)
        }
    }
}
