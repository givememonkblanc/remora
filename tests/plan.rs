use serde_json::{Value, json};
use std::{fs, net::TcpListener, process::Command};

#[test]
fn plan_checks_seed_rules_without_services_credentials_or_stored_state() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    let cases_path = dir.path().join("cases.json");
    let state = dir.path().join("state.sqlite");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let occupied = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut config: Value = serde_json::from_str(include_str!("../examples/router.json")).unwrap();
    config["port"] = json!(occupied.local_addr().unwrap().port());
    config["stateFile"] = json!(state);
    for model in config["models"].as_array_mut().unwrap() {
        model["baseUrl"] = json!(format!("http://{}/v1", listener.local_addr().unwrap()));
    }
    fs::write(&config_path, config.to_string()).unwrap();
    let mut cases: Value = serde_json::from_str(include_str!("../examples/cases.json")).unwrap();
    cases[0]["request"]["messages"] = json!([{"role":"user","content":"private-marker"}]);
    let run = |cases: &Value| {
        fs::write(&cases_path, cases.to_string()).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_remora"))
            .env_clear()
            .arg("plan")
            .arg(&config_path)
            .arg(&cases_path)
            .output()
            .unwrap();
        for bytes in [&out.stdout, &out.stderr] {
            let output = String::from_utf8_lossy(bytes);
            assert!(
                !output.contains("private-marker")
                    && !output.contains(".key")
                    && !output.contains("127.0.0.1")
            );
        }
        assert!(!state.exists());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        out
    };
    let pass = run(&cases);
    assert!(pass.status.success());
    let report: Value = serde_json::from_slice(&pass.stdout).unwrap();
    assert_eq!(report["passed"], true);
    assert_eq!(
        report["cases"][0]["plan"]["candidates"][0]["profitNanoUsd"],
        2360000
    );
    assert_eq!(report["cases"][2]["actual"], json!(["kr-a"]));
    cases[1]["expect"] = json!(["jp-a"]);
    let fail = run(&cases);
    assert_eq!(fail.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&fail.stdout).unwrap();
    assert_eq!(report["passed"], false);
    assert_eq!(report["cases"][1]["matched"], false);
    cases[0].as_object_mut().unwrap().remove("expect");
    assert_eq!(run(&cases).status.code(), Some(2));
    assert_eq!(run(&json!([])).status.code(), Some(2));
}

#[test]
fn arena_fit_import_keeps_only_comparable_qualified_results() {
    let row = json!({"id":"vendor · small","eligible":true,"errors":0,"unsafe":0,"total":8,"tested":8,"passed":7,"guards":2,"guardsTested":2,"guardsPassed":2});
    let fit = json!({"run":{"id":uuid::Uuid::new_v4().to_string(),"status":"done","summary":{"fin":[row]},"rows":[{"prompt":"private-marker"}]}});
    let import = |value: &Value| {
        remora::adaptive::import(
            "fin",
            [("local".into(), "vendor · small".into())].into(),
            value,
        )
    };
    let data = serde_json::to_value(import(&fit).unwrap()).unwrap();
    assert_eq!(data["passed"]["local"], 7);
    assert!(!data.to_string().contains("private-marker"));
    for (field, bad) in [
        ("eligible", json!(false)),
        ("unsafe", json!(1)),
        ("guardsPassed", json!(1)),
        ("tested", json!(7)),
        ("errors", json!(1)),
        ("passed", json!(9)),
    ] {
        let mut v = fit.clone();
        v["run"]["summary"]["fin"][0][field] = bad;
        assert!(import(&v).is_err());
    }
    let mut v = fit.clone();
    v["run"]["exploratory"] = json!(["fin"]);
    assert!(import(&v).is_err());
    v = fit;
    v["run"]["status"] = json!("running");
    assert!(import(&v).is_err());
}

#[test]
fn adaptive_example_matches_all_six_cases() {
    let catalog = serde_json::from_str(include_str!("../examples/adaptive.json")).unwrap();
    let cases = serde_json::from_str(include_str!("../examples/adaptive-cases.json")).unwrap();
    let report = remora::plan_offline(catalog, cases).unwrap();
    assert_eq!(report["cases"].as_array().unwrap().len(), 6);
    assert_eq!(report["passed"], true, "{report}");
}

#[test]
fn calibrated_policy_specializes_without_bypassing_locality_or_qualification() {
    let mut config: Value =
        serde_json::from_str(include_str!("../examples/adaptive.json")).unwrap();
    let arena = &mut config["rules"]["manta"]["models"]["auto"]["arena"];
    arena["passed"] = json!({"small":7,"large":7});
    arena["byIntent"] = json!({
        "code":{"total":10,"passed":{"small":3,"large":9}},
        "tools":{"total":10,"passed":{"small":10,"large":9}},
        "reasoning":{"total":8,"passed":{"small":0,"large":8}},
        "scheduling":{"total":5,"passed":{"small":1,"large":4}}
    });
    let case = |prompt: &str, tools: bool, local: bool, expect: Value| {
        let mut request = json!({"model":"auto","messages":[{"role":"user","content":prompt}]});
        if tools {
            request["tools"] = json!([{"type":"function","function":{"name":"lookup"}}]);
        }
        json!({"customer":"manta","request":request,"inputTokens":10,"outputTokens":10,"localOnly":local,"expect":expect})
    };
    let cases = vec![
        case(
            "Calculate 26 percent of 210",
            false,
            false,
            json!(["large", "small"]),
        ),
        case(
            "Compute the average of 9 and 7",
            false,
            true,
            json!(["small"]),
        ),
        case("Fix this Rust bug", false, false, json!(["large", "small"])),
        case(
            "오전 9시 약속을 제안해",
            true,
            false,
            json!(["large", "small"]),
        ),
        case("Read this file", true, false, json!(["small", "large"])),
        case("invoice 392", false, false, json!({"primaryIn":["small"]})),
    ];
    let run =
        |data: Value| remora::plan_offline(serde_json::from_value(data).unwrap(), cases.clone());
    let out = run(config.clone()).unwrap();
    assert_eq!(out["passed"], true);
    assert_eq!(out["cases"][0]["plan"]["intentTotal"], 8);
    assert_eq!(out["cases"][0]["plan"]["candidates"][0]["intentPassed"], 8);
    for invalid in [
        json!({"small":2}),
        json!({"small":2,"large":11}),
        json!({"small":2,"large":3,"unrated":5}),
    ] {
        let mut bad = config.clone();
        bad["rules"]["manta"]["models"]["auto"]["arena"]["byIntent"]["code"]["passed"] = invalid;
        assert!(run(bad).is_err());
    }
}
