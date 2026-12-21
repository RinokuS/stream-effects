use std::process::Command;
use stream_effects::Store;

#[test]
fn stopped_demo_requires_operator_without_creating_a_purchase() {
    let dir = tempfile::tempdir().unwrap();
    let demo = dir.path().join(".local/demo");
    drop(Store::open(&demo).unwrap());
    let db = rusqlite::Connection::open(demo.join("state.sqlite3")).unwrap();
    db.execute("UPDATE session SET stopped = 1", []).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_stream-effects"))
        .current_dir(dir.path())
        .arg("demo")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("остановлен"));
    let stopped_and_empty: bool = db
        .query_row(
            "SELECT stopped AND NOT EXISTS(SELECT 1 FROM operations) FROM session",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(stopped_and_empty);
}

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
