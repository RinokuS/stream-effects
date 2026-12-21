use rusqlite::{Connection, ErrorCode};
use std::fs;
use std::path::Path;
use stream_effects::Store;

fn open(dir: &Path) -> Connection {
    drop(Store::open(dir).unwrap());
    Connection::open(dir.join("state.sqlite3")).unwrap()
}

#[track_caller]
fn rejected(result: rusqlite::Result<usize>) {
    assert_eq!(
        result.unwrap_err().sqlite_error_code(),
        Some(ErrorCode::ConstraintViolation)
    );
}

const INSERT: &str = "INSERT INTO operations
    (source, kind, operation_id, preset, resource, phase)
    VALUES (?1, 'donation', ?2, 'blur', 'screen', ?3)";

#[test]
fn unique_purchase_and_resource() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.execute(INSERT, ["a", "1", "reserved"]).unwrap();
    rejected(db.execute(INSERT, ["a", "1", "done"]));
    db.execute(INSERT, ["b", "1", "done"]).unwrap();
    db.execute(INSERT, ["a", "2", "waiting"]).unwrap();
    db.execute(
        "INSERT INTO operations (source, kind, operation_id, reward_id, preset, resource, phase)
         VALUES ('a', 'points', '1', 'reward-sensitivity', 'sensitivity', 'mouse', 'reserved')",
        [],
    )
    .unwrap();

    for phase in ["reserved", "armed", "active", "blocked"] {
        db.execute(
            "UPDATE operations SET phase = ?1, snapshot = 37 WHERE seq = 1",
            [phase],
        )
        .unwrap();
        rejected(db.execute(INSERT, ["a", "3", "reserved"]));
    }
    db.execute("UPDATE operations SET phase = 'done' WHERE seq = 1", [])
        .unwrap();
    db.execute(INSERT, ["a", "3", "reserved"]).unwrap();
}

#[test]
fn invalid_state_is_rejected_by_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    db.execute(INSERT, ["a", "1", "reserved"]).unwrap();
    for change in [
        "source = ''",
        "operation_id = ' '",
        "kind = 'other'",
        "kind = 'points'",
        "reward_id = 'reward-blur'",
        "resource = 'mouse'",
        "phase = 'other'",
        "phase = 'armed'",
        "phase = 'active'",
        "phase = 'blocked'",
        "started_ms = -1",
        "ended_ms = -1",
        "elapsed_ms = -1",
        "desired = 'CANCELED'",
        "observed = 'FULFILLED'",
    ] {
        rejected(db.execute(&format!("UPDATE operations SET {change}"), []));
    }
    db.execute("UPDATE operations SET review = 1, phase = 'done'", [])
        .unwrap();
    let updated = db
        .execute(
            "UPDATE operations SET kind = 'points', reward_id = 'reward-blur', review = NULL
         WHERE elapsed_ms IS NULL AND desired IS NULL AND observed IS NULL",
            [],
        )
        .unwrap();
    assert_eq!(updated, 1);
    rejected(db.execute("UPDATE operations SET review = 1", []));
    rejected(db.execute("UPDATE operations SET desired = 'UNFULFILLED'", []));
    rejected(db.execute("UPDATE operations SET observed = 'unknown'", []));
    db.execute(
        "UPDATE operations SET desired = 'CANCELED', observed = 'UNFULFILLED'",
        [],
    )
    .unwrap();
}

#[test]
fn reopen_preserves_history_and_single_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demo");
    let db = open(&path);
    db.execute(INSERT, ["a", "1", "done"]).unwrap();
    rejected(db.execute("INSERT INTO session (id) VALUES (2)", []));
    assert_eq!(
        db.execute(
            "UPDATE session SET stopped = 1 WHERE original_pause IS NULL",
            []
        )
        .unwrap(),
        1
    );
    drop(db);

    let db = open(&path);
    rejected(db.execute(INSERT, ["a", "1", "done"]));
    let stopped: bool = db
        .query_row("SELECT stopped FROM session", [], |row| row.get(0))
        .unwrap();
    assert!(stopped);
    db.execute("DELETE FROM session", []).unwrap();
    drop(db);
    assert!(Store::open(&path).is_err());
}

#[test]
fn unreadable_database_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite3");
    for contents in [b"not a database".as_slice(), b""] {
        fs::write(&path, contents).unwrap();
        assert!(Store::open(dir.path()).is_err());
        assert_eq!(fs::read(&path).unwrap(), contents);
    }
}
