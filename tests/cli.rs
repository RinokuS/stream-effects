use std::process::Command;

#[test]
fn demo_order() {
    let dir = tempfile::tempdir().unwrap();
    let run = |arg: &str| {
        Command::new(env!("CARGO_BIN_EXE_stream-effects"))
            .current_dir(dir.path())
            .arg(arg)
            .output()
            .unwrap()
    };
    let invalid = run("unknown");
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("demo"));
    let db = dir.path().join(".local/demo/state.sqlite3");
    assert!(!db.exists());

    for _ in 0..2 {
        let output = run("demo");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        let start = text.find(" blur started").unwrap();
        let key = text[..start].strip_prefix("0s points:").unwrap();
        assert!(!key.is_empty());
        let restored = text.find(&format!("10s points:{key} restored")).unwrap();
        let confirmed = text
            .find(&format!("10s points:{key} FULFILLED confirmed"))
            .unwrap();
        assert!(start < restored && restored < confirmed);
        assert_eq!(text.matches(" started").count(), 1);
    }
    let count: i64 = rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "SELECT count(DISTINCT operation_id) FROM operations WHERE observed = 'FULFILLED'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}
