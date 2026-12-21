use rusqlite::Connection;
use std::fs;
use std::time::Duration;
use stream_effects::{Engine, Event, Kind, RawPurchase, Resource, Status, World};

mod common;
use common::{assert_row, reward};

const NOW: Duration = Duration::ZERO;
const END: Duration = Duration::from_secs(10);
const REJECT: &str = "CREATE TRIGGER reject_insert BEFORE INSERT ON operations
    BEGIN SELECT RAISE(ABORT, 'insert'); END;";
const LINE: &str = "{\"source\":\"payment-sim\",\"operation_id\":\"p\",\"preset\":\"blur\",\"received_ms\":33,\"reason\":\"db_error\"}\n";

fn payment(id: &str, preset: &str) -> Event {
    Event::Purchase(RawPurchase {
        source: "payment-sim".into(),
        kind: Kind::Donation,
        operation_id: id.into(),
        reward_id: None,
        preset: Some(preset.into()),
        text: "private-message".into(),
        transport_id: "private-transport".into(),
    })
}

#[test]
fn retry_after_failed_stop_or_finish_uses_memory_and_keeps_admission_closed() {
    for failure in [
        "session WHEN NEW.stopped",
        "operations WHEN NEW.phase = 'blocked'",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World {
            screen: 37,
            fail_restore: Some(Resource::Screen),
            ..World::default()
        };
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        engine
            .advance_to(NOW, &[reward("r", "reward-blur")], &mut world)
            .unwrap();
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER reject BEFORE UPDATE ON {failure}
             BEGIN SELECT RAISE(ABORT, 'write'); END;"
        ))
        .unwrap();
        engine
            .advance_to(END, &[Event::Stop, payment("a", "blur")], &mut world)
            .unwrap_err();
        assert_eq!((world.screen, world.restores), (1, 0));
        let retry = Event::RetryRestore(Resource::Screen);
        engine
            .advance_to(END, &[retry.clone(), payment("b", "blur")], &mut world)
            .unwrap_err();
        world.fail_restore = None;
        engine
            .advance_to(END, &[Event::RetryRestore(Resource::Mouse)], &mut world)
            .unwrap();
        assert_eq!(world.screen, 1);
        engine
            .advance_to(END, &[retry.clone(), retry], &mut world)
            .unwrap();
        assert_eq!((world.screen, world.restores), (37, 1));
        engine
            .advance_to(END, &[Event::Resume, payment("c", "blur")], &mut world)
            .unwrap_err();
        assert!(world.paused && engine.stopped().unwrap());
        assert_eq!((world.commands, world.starts), (0, 1));
        db.execute_batch("DROP TRIGGER reject").unwrap();
        drop(engine);
        let engine = Engine::open(dir.path(), &mut world).unwrap();
        assert_eq!(engine.reviews().unwrap().len(), 3);
        assert_eq!(world.rewards["r"], Status::Canceled);
        assert_eq!((world.starts, world.restores), (1, 1));
    }
}

#[test]
fn retry_in_the_failing_batch_still_restores_a_previously_blocked_resource() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        fail_restore: Some(Resource::Screen),
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(NOW, &[payment("active", "blur")], &mut world)
        .unwrap();
    engine.advance_to(END, &[], &mut world).unwrap();
    world.fail_restore = None;
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(REJECT).unwrap();
    let events = [
        payment("late", "blur"),
        Event::RetryRestore(Resource::Screen),
    ];
    engine.advance_to(END, &events, &mut world).unwrap_err();
    assert_eq!((world.screen, world.restores), (0, 1));
    assert!(engine.stopped().unwrap() && world.paused);
    assert!(dir.path().join("payments.jsonl").exists());
}

#[test]
fn failed_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        mouse: 37,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    engine
        .advance_to(NOW, &[reward("r", "reward-blur")], &mut world)
        .unwrap();
    engine
        .advance_to(
            Duration::from_secs(3),
            &[
                payment("active", "sensitivity"),
                payment("queued", "sensitivity"),
            ],
            &mut world,
        )
        .unwrap();
    // Отложенный внешний ключ отклоняет именно COMMIT, не сам UPDATE.
    db.execute_batch(
        "CREATE TABLE invalid (id INTEGER REFERENCES session(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER reject_finish AFTER UPDATE ON operations
         BEGIN INSERT INTO invalid VALUES (2); END;",
    )
    .unwrap();
    engine
        .advance_to(END, &[payment("late", "blur")], &mut world)
        .unwrap_err();
    assert_eq!((world.screen, world.mouse, world.restores), (0, 37, 2));
    assert_eq!(world.rewards["r"], Status::Unfulfilled);
    assert_eq!(world.commands, 0);
    assert!(
        engine
            .log
            .iter()
            .any(|line| line.contains("points:r restored"))
    );
    assert!(world.paused);
    assert_row(
        &db,
        "SELECT desired IS NULL FROM operations WHERE kind = 'points'",
    );
    db.execute_batch("DROP TRIGGER reject_finish").unwrap();
    drop(db);
    drop(engine);
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    assert_eq!(world.rewards["r"], Status::Canceled);
    let reviews = engine.reviews().unwrap();
    assert_eq!(
        reviews
            .iter()
            .map(|r| r.key.operation_id.as_str())
            .collect::<Vec<_>>(),
        ["active", "queued", "late"]
    );
    assert!(reviews.iter().all(|r| r.elapsed_ms.is_none()));
    engine
        .advance_to(
            END,
            &[
                Event::ManualCheckComplete,
                Event::Resume,
                payment("queued", "sensitivity"),
            ],
            &mut world,
        )
        .unwrap();
    assert_eq!((world.starts, world.restores), (2, 2));
}

#[test]
fn all_unrecorded_payments_reach_backup() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(REJECT).unwrap();
    let events = [
        payment("a", "blur"),
        reward("r", "reward-blur"),
        payment("", "blur"),
        payment("b", "sensitivity"),
    ];
    engine
        .advance_to(Duration::from_millis(33), &events, &mut world)
        .unwrap_err();
    engine
        .advance_to(END, &[Event::Resume, payment("c", "blur")], &mut world)
        .unwrap_err();
    assert_eq!(world.starts, 0);
    assert!(world.paused && engine.stopped().unwrap());
    let journal = dir.path().join("payments.jsonl");
    let data = fs::read_to_string(&journal).unwrap();
    assert_eq!(data.lines().count(), 3);
    assert!(!data.contains("private"));
    assert!(data.lines().next().unwrap().contains("\"received_ms\":33"));
    assert!(
        data.lines()
            .last()
            .unwrap()
            .contains("\"received_ms\":10000")
    );
    db.execute_batch("DROP TRIGGER reject_insert").unwrap();
    drop(engine);
    let engine = Engine::open(dir.path(), &mut world).unwrap();
    let reviews = engine.reviews().unwrap();
    assert_eq!(
        reviews
            .iter()
            .map(|r| r.key.operation_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    assert_eq!(reviews[1].preset, "sensitivity");
    assert_eq!(world.starts, 0);
}

#[test]
fn journal_replay() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("payments.jsonl");
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(NOW, &[payment("done", "blur")], &mut world)
        .unwrap();
    engine.advance_to(END, &[], &mut world).unwrap();
    engine.shutdown(&mut world).unwrap();
    drop(engine);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    let data = format!("{LINE}{}", LINE.replace("\"p\"", "\"done\""));
    fs::write(&journal, &data).unwrap();
    for rejection in [
        REJECT,
        "CREATE TRIGGER reject_insert BEFORE INSERT ON operations
        BEGIN SELECT RAISE(IGNORE); END;",
    ] {
        db.execute_batch(rejection).unwrap();
        assert!(Engine::open(dir.path(), &mut world).is_err());
        assert_eq!(fs::read_to_string(&journal).unwrap(), data);
        db.execute_batch("DROP TRIGGER reject_insert").unwrap();
    }
    for _ in 0..2 {
        // Состояние после commit, если процесс упал перед удалением файла.
        fs::write(&journal, &data).unwrap();
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        assert!(!journal.exists() || fs::read(&journal).unwrap().is_empty());
        engine
            .advance_to(
                NOW,
                &[
                    Event::ManualCheckComplete,
                    Event::Resume,
                    payment("p", "blur"),
                ],
                &mut world,
            )
            .unwrap();
        let review_count = engine.reviews().unwrap().len();
        assert_eq!(review_count, 1);
        assert_eq!(world.starts, 1);
        assert_row(
            &db,
            "SELECT phase = 'done' AND review AND reason = 'db_error' AND elapsed_ms IS NULL FROM operations WHERE operation_id = 'p'",
        );
        assert_row(
            &db,
            "SELECT NOT review AND elapsed_ms = 10000 FROM operations WHERE operation_id = 'done'",
        );
        engine.shutdown(&mut world).unwrap();
    }
}

#[test]
fn broken_tail() {
    for tail in [
        "{\"source\":",
        LINE.trim_end(),
        &LINE.replace("blur", "sensitivity"),
        &LINE.replace("payment-sim", "unknown"),
        "[\"payment-sim\",\"x\",\"blur\",33,\"db_error\"]\n",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("payments.jsonl");
        let data = format!("{LINE}{tail}");
        fs::write(&journal, &data).unwrap();
        let mut world = World::default();
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        assert!(world.paused && engine.log.iter().any(|s| s.contains("сверка")));
        assert_eq!(fs::read_to_string(&journal).unwrap(), data);
        let reviews = engine.reviews().unwrap();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].preset, "blur");
        engine
            .advance_to(NOW, &[Event::Resume, payment("other", "blur")], &mut world)
            .unwrap();
        assert_eq!(world.starts, 0);
    }
}

#[test]
fn new_payment_after_torn_write_is_imported_separately() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("payments.jsonl");
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(REJECT).unwrap();
    fs::write(&journal, b"{\"source\":").unwrap();
    engine
        .advance_to(NOW, &[payment("later", "blur")], &mut world)
        .unwrap_err();
    db.execute_batch("DROP TRIGGER reject_insert").unwrap();
    drop(engine);
    let engine = Engine::open(dir.path(), &mut world).unwrap();
    assert_eq!(engine.reviews().unwrap().len(), 1);
    assert_eq!(engine.reviews().unwrap()[0].key.operation_id, "later");
    assert!(fs::read(&journal).unwrap().starts_with(b"{\"source\":"));
}

#[test]
fn repaired_journal_is_imported_before_resume() {
    let dir = tempfile::tempdir().unwrap();
    let journal = dir.path().join("payments.jsonl");
    fs::write(&journal, LINE.trim_end()).unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    fs::write(&journal, LINE).unwrap();
    engine
        .advance_to(
            NOW,
            &[
                Event::ManualCheckComplete,
                Event::Resume,
                payment("p", "blur"),
            ],
            &mut world,
        )
        .unwrap();
    assert_eq!(world.starts, 0);
    assert_eq!(engine.reviews().unwrap().len(), 1);
}

#[test]
fn failed_start_never_reopens_group() {
    for phase in ["armed", "active"] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::default();
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER reject_start BEFORE UPDATE ON operations
            WHEN NEW.phase = '{phase}' BEGIN SELECT RAISE(ABORT, 'start'); END;"
        ))
        .unwrap();
        engine
            .advance_to(
                NOW,
                &[payment("first", "blur"), payment("late", "blur")],
                &mut world,
            )
            .unwrap_err();
        assert_eq!(world.unpause_commands, 0);
        assert_eq!(world.screen, 0);
        assert_eq!(world.starts, usize::from(phase == "active"));
        drop(engine);
        let engine = Engine::open(dir.path(), &mut world).unwrap();
        assert_eq!(engine.reviews().unwrap().len(), 2);
    }
}

#[test]
fn rejected_session_write_still_restores_both_resources() {
    for failure in [
        "DELETE FROM session;",
        "CREATE TRIGGER reject_session BEFORE UPDATE ON session
         BEGIN SELECT RAISE(ABORT, 'session'); END;",
        // Старая схема доступна для чтения, ALTER TABLE невозможен.
        "ALTER TABLE session RENAME TO legacy;
         CREATE VIEW session AS SELECT id, clean_exit FROM legacy;",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World {
            screen: 5,
            mouse: 37,
            ..World::default()
        };
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        engine
            .advance_to(
                NOW,
                &[reward("r", "reward-blur"), payment("p", "sensitivity")],
                &mut world,
            )
            .unwrap();
        drop(engine);
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch(failure).unwrap();
        world.paused = false;
        assert!(Engine::open(dir.path(), &mut world).is_err());
        assert!(world.paused);
        assert_eq!((world.screen, world.mouse, world.restores), (5, 37, 2));
        assert_eq!((world.commands, world.starts), (0, 2));
        assert_row(
            &db,
            "SELECT count(*) = 2 FROM operations WHERE phase = 'active'",
        );
    }
}

#[test]
fn ignored_queue_transition_closes_admission_until_recovery() {
    for action in ["stop", "blocked", "promote"] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::default();
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        let events = [payment("active", "blur"), payment("waiting", "blur")];
        engine.advance_to(NOW, &events, &mut world).unwrap();
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER skip_waiting BEFORE UPDATE ON operations
             WHEN OLD.phase = 'waiting' BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
        world.fail_restore = (action == "blocked").then_some(Resource::Screen);
        let events = if action == "stop" {
            &[Event::Stop][..]
        } else {
            &[]
        };
        engine.advance_to(END, events, &mut world).unwrap_err();
        assert!(world.paused && engine.stopped().unwrap());
        assert_row(&db, "SELECT NOT stopped FROM session");
        assert_row(
            &db,
            "SELECT phase = 'active' FROM operations WHERE operation_id = 'active'",
        );
        db.execute_batch("DROP TRIGGER skip_waiting").unwrap();
        world.fail_restore = None;
        engine
            .advance_to(END, &[Event::Resume], &mut world)
            .unwrap_err();
        drop(engine);
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        assert_eq!(engine.reviews().unwrap().len(), 2);
        let events = [
            Event::ManualCheckComplete,
            Event::Resume,
            payment("fresh", "blur"),
        ];
        engine.advance_to(NOW, &events, &mut world).unwrap();
        engine.advance_to(END, &[], &mut world).unwrap();
        assert_eq!((world.starts, world.restores), (2, 2));
    }
}

#[test]
fn ignored_unstarted_payment_aborts_the_whole_review() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let end = Duration::from_millis(i64::MAX as u64);
    let events = [
        payment("active", "blur"),
        payment("next", "blur"),
        payment("last", "blur"),
    ];
    engine.advance_to(end - END, &events, &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER skip_waiting BEFORE UPDATE ON operations
         WHEN OLD.phase = 'waiting' AND NEW.phase = 'done' BEGIN SELECT RAISE(IGNORE); END;",
    )
    .unwrap();
    engine.advance_to(end, &[], &mut world).unwrap_err();
    assert!(engine.stopped().unwrap() && world.paused);
    assert_row(
        &db,
        "SELECT count(*) = 2 FROM operations WHERE phase IN ('reserved', 'waiting')",
    );
}

#[test]
fn ignored_waiting_payment_aborts_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            NOW,
            &[payment("active", "blur"), payment("waiting", "blur")],
            &mut world,
        )
        .unwrap();
    drop(engine);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER skip_waiting BEFORE UPDATE ON operations
         WHEN OLD.phase = 'waiting' BEGIN SELECT RAISE(IGNORE); END;",
    )
    .unwrap();
    assert!(Engine::open(dir.path(), &mut world).is_err());
    assert_row(
        &db,
        "SELECT count(*) = 2 FROM operations WHERE phase IN ('active', 'waiting')",
    );
    assert_eq!((world.screen, world.restores), (0, 1));
    db.execute_batch("DROP TRIGGER skip_waiting").unwrap();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            NOW,
            &[
                Event::ManualCheckComplete,
                Event::Resume,
                payment("fresh", "blur"),
            ],
            &mut world,
        )
        .unwrap();
    engine.advance_to(END, &[], &mut world).unwrap();
    assert_eq!((world.starts, world.restores), (2, 2));
    assert_eq!(engine.reviews().unwrap().len(), 2);
}

#[test]
fn failed_clean_exit_closes_admission() {
    for (failure, time) in [("ABORT, 'exit'", Duration::MAX), ("IGNORE", NOW)] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::default();
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER reject_clean BEFORE UPDATE ON session
             WHEN NEW.clean_exit BEGIN SELECT RAISE({failure}); END;",
        ))
        .unwrap();
        engine.shutdown(&mut world).unwrap_err();
        engine
            .advance_to(time, &[payment("late", "blur")], &mut world)
            .unwrap_err();
        assert!(engine.stopped().unwrap() && world.paused);
        assert_row(&db, "SELECT NOT clean_exit FROM session");
        assert!(dir.path().join("payments.jsonl").exists());
        drop(engine);
        let engine = Engine::open(dir.path(), &mut world).unwrap();
        assert_eq!(engine.reviews().unwrap().len(), 1);
        assert_eq!(world.starts, 0);
    }
}

#[test]
fn double_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(REJECT).unwrap();
    let journal = dir.path().join("payments.jsonl");
    fs::create_dir(&journal).unwrap();
    let error = engine
        .advance_to(NOW, &[payment("lost", "blur")], &mut world)
        .unwrap_err();
    assert!(error.to_string().contains("ручная сверка"), "{error}");
    assert!(engine.manual_check().unwrap());
    assert!(world.paused);
    drop(engine);
    db.execute_batch("DROP TRIGGER reject_insert").unwrap();
    fs::remove_dir(&journal).unwrap();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    assert_row(&db, "SELECT manual_check AND stopped FROM session");
    engine
        .advance_to(
            NOW,
            &[
                Event::Resume,
                payment("late", "blur"),
                reward("blocked", "reward-blur"),
            ],
            &mut world,
        )
        .unwrap();
    assert_eq!(world.starts, 0);
    assert_eq!(world.rewards["blocked"], Status::Canceled);
    engine
        .advance_to(
            NOW,
            &[
                Event::ManualCheckComplete,
                Event::Resume,
                payment("new", "blur"),
            ],
            &mut world,
        )
        .unwrap();
    assert_eq!(world.starts, 1);
}
