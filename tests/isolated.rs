use serde_json::{Value, json};
use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_remora"))
        .env_clear()
        .env("REMORA_TOKEN", "must-not-be-used")
        .args(["bench", "--isolated"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn isolated_reports_three_paths_without_counting_operator_as_customer() {
    let result = run(&["--requests", "16", "--concurrency", "4", "--rps", "200"]);
    assert!(result.status.success() && result.stderr.is_empty());
    let text = String::from_utf8(result.stdout).unwrap();
    for forbidden in [
        "must-not-be-used",
        "Bearer",
        "messages",
        "ping",
        "127.0.0.1",
        "customerKey",
        "tokenFile",
    ] {
        assert!(!text.contains(forbidden));
    }
    let data: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(data["storage"], "memory");
    assert_eq!(
        data["operatorP95DeltaUs"],
        data["operator"]["p95Us"].as_i64().unwrap() - data["direct"]["p95Us"].as_i64().unwrap()
    );
    assert!(data["operatorMatchedLoad"].is_boolean());
    assert_eq!(data["sampleOrder"], json!(["direct", "operator", "routed"]));
    for name in ["direct", "operator", "routed"] {
        let s = &data[name];
        assert_eq!(s["succeeded"], 16);
        assert!(s["p95ScheduledUs"].as_u64().unwrap() >= s["p95Us"].as_u64().unwrap());
        if s.get("cpuTicks").is_some() {
            for process in ["router", "driver", "provider"] {
                assert!(s["cpuTicks"][process].is_u64());
            }
        }
    }
    assert_eq!(data["sampleWriter"]["operations"], 32);
    assert_eq!(data["writer"]["operations"], 36);
    for name in ["regionBlocked", "failoverOk", "duplicateBlocked"] {
        assert_eq!(data[name], true);
    }
}

#[test]
fn isolated_rejects_external_targets_and_invalid_options() {
    for args in [
        &["--requests", "0"][..],
        &["--port", "8341"],
        &["--wal"],
        &["--concurrency", "257"],
    ] {
        let result = run(args);
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
    }
}
