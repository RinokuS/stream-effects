use rusqlite::Connection;
use std::time::Duration;
use stream_effects::{Engine, Event, Kind, RawPurchase, Resource, Status, World};

mod common;
use common::{assert_row, reward};

fn donation(id: &str, preset: &str) -> Event {
    Event::Purchase(RawPurchase {
        source: "payment-sim".into(),
        kind: Kind::Donation,
        operation_id: id.into(),
        reward_id: None,
        preset: Some(preset.into()),
        text: String::new(),
        transport_id: String::new(),
    })
}

fn seconds(db: &Connection, sql: &str) -> Vec<i64> {
    db.prepare(sql)
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn each_batch_issue_is_logged_with_its_escaped_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [
        donation("bad\t", "unknown"),
        donation("a\n", "blur"),
        donation("b\x1b", "blur"),
        donation("a\n", "sensitivity"),
        donation("b\x1b", "sensitivity"),
    ];
    engine
        .advance_to(Duration::ZERO, &events, &mut world)
        .unwrap_err();
    assert_eq!(world.starts, 1);
    for key in [r"donation:bad\t", r"donation:a\n", r"donation:b\u{1b}"] {
        assert!(
            engine
                .log
                .iter()
                .any(|line| line.contains(key) && !line.contains("started")),
            "{key}"
        );
    }
    assert!(
        engine
            .log
            .iter()
            .all(|line| !line.contains(char::is_control))
    );
}

#[test]
fn independent_deadlines() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[reward("same", "reward-blur")], &mut world)
        .unwrap();
    engine
        .advance_to(
            Duration::from_secs(3),
            &[donation("same", "sensitivity")],
            &mut world,
        )
        .unwrap();
    assert_eq!((world.screen, world.mouse), (1, 80));
    engine
        .advance_to(
            Duration::from_secs(10),
            &[reward("late", "reward-blur")],
            &mut world,
        )
        .unwrap();
    assert_eq!((world.screen, world.mouse), (0, 80));
    assert!(world.paused);
    assert_eq!(world.rewards["same"], Status::Fulfilled);
    assert_eq!(world.rewards["late"], Status::Canceled);
    engine
        .advance_to(Duration::from_secs(13), &[], &mut world)
        .unwrap();
    assert!(!world.paused);
    assert_eq!(world.mouse, 0);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    let finish_seconds = seconds(
        &db,
        "SELECT ended_ms / 1000 FROM operations WHERE operation_id = 'same' ORDER BY seq",
    );
    assert_eq!(finish_seconds, [10, 13]);
    assert_row(
        &db,
        "SELECT started_ms = 3000 AND elapsed_ms = 10000 AND phase = 'done'
         AND review IS NOT 1 FROM operations WHERE kind = 'donation'",
    );
}

#[test]
fn fifo_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        screen: 37,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER no_early_unpause BEFORE UPDATE ON session
         WHEN OLD.own_pause AND NOT NEW.own_pause AND
           (SELECT count(*) FROM operations WHERE phase = 'done') < 3
         BEGIN SELECT RAISE(ABORT, 'early unpause'); END;",
    )
    .unwrap();
    engine
        .advance_to(
            Duration::ZERO,
            &[reward("reward", "reward-blur")],
            &mut world,
        )
        .unwrap();
    let first = donation("z", "blur");
    let events = [first.clone(), donation("a", "blur"), first.clone()];
    engine
        .advance_to(Duration::from_secs(3), &events, &mut world)
        .unwrap();
    assert_eq!(world.starts, 1);
    assert_row(
        &db,
        "SELECT count(*) = 2 FROM operations WHERE phase = 'waiting'",
    );
    engine
        .advance_to(Duration::from_secs(30), &[first], &mut world)
        .unwrap();
    let start_seconds = seconds(&db, "SELECT started_ms / 1000 FROM operations ORDER BY seq");
    assert_eq!(start_seconds, [0, 10, 20]);
    assert_row(
        &db,
        "SELECT count(*) = 3 FROM operations WHERE snapshot = 37
         AND elapsed_ms = 10000 AND phase = 'done'",
    );
    assert_eq!((world.starts, world.restores, world.screen), (3, 3, 37));
    assert_eq!(world.rewards.len(), 1);
    assert!(!world.paused);
}

#[test]
fn stop_removes_queue_and_resume_never_replays_payments() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let payments = [donation("active", "blur"), donation("waiting", "blur")];
    engine
        .advance_to(Duration::ZERO, &payments, &mut world)
        .unwrap();
    engine
        .advance_to(
            Duration::from_millis(2234),
            &[Event::Stop, donation("late", "sensitivity")],
            &mut world,
        )
        .unwrap();
    assert!(world.paused);
    engine.shutdown(&mut world).unwrap();
    drop(engine);
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[Event::Resume], &mut world)
        .unwrap();
    engine
        .advance_to(Duration::from_secs(30), &payments, &mut world)
        .unwrap();
    assert_eq!((world.starts, world.restores), (1, 1));
    assert!(!world.paused);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT count(*) = 3 FROM operations WHERE phase = 'done' AND review = 1
         AND reason = 'stopped' AND elapsed_ms IS CASE WHEN operation_id = 'active' THEN 2234 END",
    );
}

#[test]
fn blocked_resource_drains_only_its_queue_and_retry_keeps_review() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World {
        fail_restore: Some(Resource::Screen),
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            Duration::ZERO,
            &[
                donation("active", "blur"),
                donation("waiting", "blur"),
                donation("mouse", "sensitivity"),
                donation("next-mouse", "sensitivity"),
            ],
            &mut world,
        )
        .unwrap();
    let t = Duration::from_secs(10);
    engine
        .advance_to(
            t,
            &[donation("late", "blur"), donation("other", "sensitivity")],
            &mut world,
        )
        .unwrap();
    assert_eq!(world.starts, 3);
    assert_eq!(world.mouse, 80);
    assert_eq!(engine.reviews().unwrap()[0].elapsed_ms, None);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'blocked' AND review = 1 FROM operations WHERE operation_id = 'active'",
    );
    engine
        .advance_to(Duration::from_secs(30), &[], &mut world)
        .unwrap();
    assert_eq!(world.starts, 4);
    assert_row(
        &db,
        "SELECT count(*) = 3 FROM operations WHERE resource = 'mouse'
         AND phase = 'done' AND elapsed_ms = 10000 AND review IS NOT 1",
    );
    assert!(world.paused);
    world.fail_restore = None;
    engine
        .advance_to(
            Duration::from_secs(30),
            &[Event::RetryRestore(Resource::Screen)],
            &mut world,
        )
        .unwrap();
    assert!(!world.paused);
    assert_eq!((world.screen, world.mouse), (0, 0));
    assert_eq!(engine.reviews().unwrap()[0].elapsed_ms, None);
    assert_row(
        &db,
        "SELECT count(*) = 3 FROM operations WHERE resource = 'screen'
         AND phase = 'done' AND review = 1 AND reason IS NOT NULL",
    );
}

#[test]
fn queued_start_failure_restores_and_marks_for_review() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(
            Duration::ZERO,
            &[donation("first", "blur"), donation("second", "blur")],
            &mut world,
        )
        .unwrap();
    world.partial_apply = Some(Resource::Screen);
    engine
        .advance_to(Duration::from_secs(10), &[], &mut world)
        .unwrap();
    assert_eq!((world.starts, world.restores, world.screen), (2, 2, 0));
    assert!(!world.paused);
    let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT phase = 'done' AND review = 1 AND reason = 'partial_apply'
         AND elapsed_ms IS NULL FROM operations WHERE operation_id = 'second'",
    );
}

#[test]
fn failed_start_write_does_not_strand_queued_payments() {
    for (phase, attempts) in [("active", 2), ("armed", 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::default();
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        let events = [
            donation("first", "blur"),
            donation("second", "blur"),
            donation("third", "blur"),
        ];
        engine
            .advance_to(Duration::ZERO, &events, &mut world)
            .unwrap();
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER reject_start BEFORE UPDATE ON operations
             WHEN NEW.phase = '{phase}' BEGIN SELECT RAISE(ABORT, 'start'); END;",
        ))
        .unwrap();
        let error = engine
            .advance_to(Duration::from_secs(10), &[], &mut world)
            .unwrap_err();
        assert!(error.is::<rusqlite::Error>());
        assert_eq!(
            (world.starts, world.restores, world.screen),
            (attempts, attempts, 0)
        );
        assert_row(
            &db,
            "SELECT count(*) = 2 FROM operations WHERE phase = 'done'
             AND review = 1 AND reason IS NOT NULL AND elapsed_ms IS NULL",
        );
    }
}

#[test]
fn new_payments_with_unrepresentable_deadlines_all_reach_review() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let t = Duration::from_millis(i64::MAX as u64);
    let events = [donation("screen", "blur"), donation("mouse", "sensitivity")];
    engine.advance_to(t, &events, &mut world).unwrap_err();
    let reviews = engine.reviews().unwrap();
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[0].key.operation_id, "screen");
    assert_eq!(reviews[1].key.operation_id, "mouse");
    assert!(
        reviews
            .iter()
            .all(|r| r.reason == "start_failed" && r.elapsed_ms.is_none())
    );
    assert_eq!((world.starts, world.restores), (0, 0));
    assert!(!world.paused);
    engine.advance_to(t, &events, &mut world).unwrap();
    assert_eq!(engine.reviews().unwrap().len(), 2);
}

#[test]
fn stopped_payment_reaches_review_without_checking_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    engine
        .advance_to(Duration::ZERO, &[Event::Stop], &mut world)
        .unwrap();
    let t = Duration::from_millis(i64::MAX as u64);
    engine
        .advance_to(t, &[donation("late", "blur")], &mut world)
        .unwrap();
    let reviews = engine.reviews().unwrap();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].key.operation_id, "late");
    assert_eq!(reviews[0].reason, "stopped");
    assert!(world.paused);
    assert_eq!(world.starts, 0);
}

#[test]
fn queued_deadline_must_fit_before_applying() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::default();
    let mut engine = Engine::open(dir.path(), &mut world).unwrap();
    let events = [donation("first", "blur"), donation("second", "blur")];
    let end = Duration::from_millis(i64::MAX as u64);
    engine
        .advance_to(end - Duration::from_secs(10), &events, &mut world)
        .unwrap();
    engine
        .advance_to(end, &[donation("third", "sensitivity")], &mut world)
        .unwrap_err();
    assert_eq!((world.starts, world.restores), (1, 1));
    let reviews = engine.reviews().unwrap();
    assert_eq!(reviews.len(), 2);
    assert_eq!(reviews[0].key.operation_id, "second");
    assert_eq!(reviews[1].key.operation_id, "third");
}

#[test]
fn confirmation_error_does_not_skip_other_restore_at_deadline_or_stop() {
    for stop in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut world = World::default();
        let mut engine = Engine::open(dir.path(), &mut world).unwrap();
        let events = [reward("r", "reward-blur"), donation("p", "sensitivity")];
        engine
            .advance_to(Duration::ZERO, &events, &mut world)
            .unwrap();
        world.rewards.insert(
            "r".into(),
            if stop {
                Status::Fulfilled
            } else {
                Status::Canceled
            },
        );
        let events = if stop { &[Event::Stop][..] } else { &[] };
        let error = engine
            .advance_to(Duration::from_secs(10), events, &mut world)
            .unwrap_err();
        assert!(error.to_string().contains("не совпадает"), "{error}");
        assert_eq!((world.screen, world.mouse, world.restores), (0, 0, 2));
        assert!(world.paused);
        let db = Connection::open(dir.path().join("state.sqlite3")).unwrap();
        assert_row(&db, "SELECT manual_check FROM session");
        assert_eq!(engine.stopped().unwrap(), stop);
        assert_row(
            &db,
            "SELECT phase = 'done' AND elapsed_ms = 10000
             AND (review IS 1) = (SELECT stopped FROM session)
             FROM operations WHERE operation_id = 'p'",
        );
    }
}
