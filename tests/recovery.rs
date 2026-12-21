use rusqlite::Connection;
use std::process::Command;
use std::time::Duration;
use stream_effects::{Engine, Event, Resource, Status, World};

mod common;
use common::{assert_row, reward};

const NOW: Duration = Duration::ZERO;
const END: Duration = Duration::from_secs(10);

#[test]
fn restart_matrix() {
    for checkpoint in ["reserved", "armed", "active", "restored", "committed"] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World {
            mouse: 37,
            ..World::default()
        };
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        let purchase = reward("r", "reward-sensitivity");
        match checkpoint {
            "reserved" | "armed" => {
                // Между резервом, снимком и применением нет внешних событий.
                world.add_reward("r", "reward-sensitivity");
                db.execute(
                    "INSERT INTO operations
                     (source, kind, operation_id, reward_id, preset, resource, phase, snapshot)
                     VALUES ('twitch-sim', 'points', 'r', 'reward-sensitivity', 'sensitivity',
                     'mouse', ?1, CASE WHEN ?1 = 'armed' THEN 37 END)",
                    [checkpoint],
                )
                .unwrap();
            }
            _ => {
                engine
                    .advance_to(NOW, std::slice::from_ref(&purchase), &mut world)
                    .unwrap();
                if checkpoint == "restored" {
                    db.execute_batch(
                        "CREATE TRIGGER reject_finish BEFORE UPDATE ON operations
                         WHEN NEW.phase = 'done' BEGIN SELECT RAISE(ABORT, 'finish'); END;",
                    )
                    .unwrap();
                    engine.advance_to(END, &[], &mut world).unwrap_err();
                    db.execute_batch("DROP TRIGGER reject_finish").unwrap();
                    assert_eq!((world.mouse, world.commands), (37, 0));
                } else if checkpoint == "committed" {
                    world.lose_reply = true;
                    engine.advance_to(END, &[], &mut world).unwrap();
                    assert_row(
                        &db,
                        "SELECT desired = 'FULFILLED' AND observed IS NULL FROM operations",
                    );
                    world.disconnected = false;
                }
            }
        }
        drop(engine);
        drop(db);

        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        assert!(engine.stopped().unwrap() && world.paused, "{checkpoint}");
        assert_eq!(world.mouse, 37);
        let expected = if checkpoint == "committed" {
            Status::Fulfilled
        } else {
            Status::Canceled
        };
        assert_eq!(world.rewards["r"], expected);
        let starts = world.starts;
        assert!(starts <= 1);
        assert_eq!(world.restores, starts);
        engine
            .advance_to(
                NOW,
                &[Event::ManualCheckComplete, Event::Resume, purchase],
                &mut world,
            )
            .unwrap();
        engine.advance_to(END, &[], &mut world).unwrap();
        assert!(!world.paused);
        assert_eq!(
            (world.starts, world.restores, world.commands),
            (starts, starts, 1)
        );
        assert_eq!(world.rewards["r"], expected);
        engine.shutdown(&mut world).unwrap();
        drop(engine);
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        assert_row(&db, "SELECT clean_exit AND NOT stopped FROM session");
        assert_row(
            &db,
            "SELECT phase = 'done' AND desired = observed AND
            elapsed_ms IS CASE WHEN desired = 'FULFILLED' THEN 10000 END FROM operations",
        );
    }
}

#[test]
fn second_instance_cannot_recover_live_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    assert!(Engine::open(dir.path(), &mut world).is_err());
    engine
        .advance_to(NOW, &[reward("r", "reward-blur")], &mut world)
        .unwrap();
    assert!(Engine::open(dir.path(), &mut world).is_err());
    assert_eq!((world.screen, world.restores), (1, 0));
    assert!(engine.shutdown(&mut world).is_err());
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(&db, "SELECT NOT clean_exit FROM session");
}

#[test]
fn missing_database_requires_operator_instead_of_recreating_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(NOW, &[reward("paid", "reward-blur")], &mut world)
        .unwrap();
    engine.advance_to(END, &[], &mut world).unwrap();
    engine.shutdown(&mut world).unwrap();
    drop(engine);
    let path = dir.path().join("state.sqlite3");
    std::fs::remove_file(&path).unwrap();
    for _ in 0..2 {
        let Err(error) = Engine::open(dir.path(), &mut world) else {
            panic!("Нельзя принимать покупки при утрате истории");
        };
        assert!(error.to_string().contains("оператор"), "{error}");
        assert!(!path.exists());
    }
    assert_eq!(world.starts, 1);
}

#[test]
fn legacy_database_with_unfinished_work_requires_permission() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(NOW, &[reward("r", "reward-blur")], &mut world)
        .unwrap();
    drop(engine);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    // В US4 clean_exit оставался единицей даже при активной операции.
    db.execute_batch(
        "ALTER TABLE session DROP COLUMN payment_check;
         UPDATE session SET clean_exit = 1;",
    )
    .unwrap();
    drop(db);
    let engine = Engine::open(dir.path(), &mut world).unwrap();
    assert!(engine.stopped().unwrap());
    assert_eq!((world.screen, world.restores), (0, 1));
    assert_eq!(world.rewards["r"], Status::Canceled);
}

#[test]
fn blocked_restart_preserves_decision() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        fail_restore: Some(Resource::Screen),
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(NOW, &[reward("r", "reward-blur")], &mut world)
        .unwrap();
    drop(engine);
    let engine = Engine::open(dir.path(), &mut world).unwrap();
    assert!(engine.log.iter().any(|line| line.contains("blocked")));
    assert_eq!(world.rewards["r"], Status::Canceled);
    drop(engine);
    world.fail_restore = None;
    let _engine = Engine::open(dir.path(), &mut world).unwrap();
    assert_eq!((world.screen, world.restores, world.commands), (0, 1, 1));
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'done' AND desired = 'CANCELED' AND observed = desired FROM operations",
    );
}

#[test]
fn unrecorded_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_stop BEFORE UPDATE ON session
         WHEN NEW.stopped BEGIN SELECT RAISE(ABORT, 'stop'); END;",
    )
    .unwrap();
    engine
        .advance_to(NOW, &[reward("r", "reward-blur")], &mut world)
        .unwrap();
    engine
        .advance_to(END, &[Event::Stop], &mut world)
        .unwrap_err();
    assert!(engine.shutdown(&mut world).is_err());
    drop(engine);
    assert_row(&db, "SELECT NOT stopped AND NOT clean_exit FROM session");
    db.execute_batch("DROP TRIGGER reject_stop").unwrap();
    drop(db);

    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            NOW,
            &[
                Event::Reconnect,
                Event::ManualCheckComplete,
                reward("closed", "reward-blur"),
            ],
            &mut world,
        )
        .unwrap();
    let admission_open = !engine.stopped().unwrap();
    assert!(!admission_open);
    assert_eq!(world.rewards["closed"], Status::Canceled);
    engine
        .advance_to(
            NOW,
            &[Event::Resume, reward("r", "reward-blur")],
            &mut world,
        )
        .unwrap();
    assert!(!world.paused);
    assert_eq!((world.starts, world.restores), (1, 1));
    assert_eq!(world.rewards["r"], Status::Canceled);
    engine
        .advance_to(NOW, &[reward("fresh", "reward-blur")], &mut world)
        .unwrap();
    assert_eq!(world.starts, 2);
}

#[test]
fn demo_reports_crash_and_exits_cleanly_without_resuming() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".local/demo");
    drop(Engine::open(&path, &mut World::default()).unwrap());
    let result = Command::new(env!("CARGO_BIN_EXE_stream-effects"))
        .current_dir(dir.path())
        .arg("demo")
        .output()
        .unwrap();
    assert!(!result.status.success());
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(
        message.contains("Resume") && message.contains("сверка"),
        "{message}"
    );
    let db = Connection::open(path.join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT clean_exit AND stopped AND manual_check AND NOT EXISTS(SELECT 1 FROM operations) FROM session",
    );
}
