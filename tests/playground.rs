use std::process::Command;

#[test]
fn offline_preview_matches_isolated_gateway_runs() {
    let output = Command::new(env!("CARGO_BIN_EXE_remora"))
        .args(["playground", "--html"])
        .env("REMORA_TOKEN", "unused-operator-marker")
        .env("REMORA_CUSTOMER_TOKEN", "unused-buyer-marker")
        .output()
        .unwrap();
    assert!(output.status.success() && output.stderr.is_empty());
    let page = String::from_utf8(output.stdout).unwrap();
    for private in [
        "unused-",
        "Bearer ",
        "messages",
        "모의 응답",
        "127.0.0.1",
        "<script",
    ] {
        assert!(!page.contains(private));
    }
    assert_eq!(page.matches("<article ").count(), 12);
    assert_eq!(page.matches("HTTP 403").count(), 2);
    assert_eq!(page.matches("HTTP 503").count(), 3);
    assert_eq!(page.matches("Failover succeeded").count(), 1);
    assert!(
        page == include_str!("../docs/playground.html"),
        "Review the results and regenerate docs/playground.html with ./remora playground --html"
    );
}
