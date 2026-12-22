mod common;
#[path = "common/cycle.rs"]
mod cycle;
use common::assert_row;
use cycle::*;
use stream_effects::{streamerbot::Config, *};

#[test]
fn legacy_binding_migration_preserves_history_and_restores_first() {
    let root = common::directory(&common::config());
    let dir = root.path().join(".local/streamerbot");
    drop(Store::open(&dir).unwrap());
    let db = rusqlite::Connection::open(dir.join("state.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE binding(id INTEGER PRIMARY KEY,broadcaster TEXT,reward TEXT,reward_group TEXT,preset TEXT,original_pause INTEGER,pause_phase TEXT,owner TEXT);
        INSERT INTO binding VALUES(1,'42','fake-reward','fake-group','blur',0,'requesting',NULL);
        INSERT INTO operations(source,kind,operation_id,reward_id,preset,resource,phase,snapshot,desired,observed)
        VALUES('twitch','points','A','fake-reward','blur','screen','active',37,NULL,NULL),
              ('twitch','points','B','fake-reward','blur','screen','done',42,'FULFILLED','FULFILLED');").unwrap();
    let mut world = World::default();
    let _cycle = Cycle::open(
        &dir,
        Config::load(&dir.join("config.json")).unwrap(),
        &mut world,
    )
    .unwrap();
    assert_eq!(world.screen, 37);
    assert_row(
        &db,
        "SELECT pause_phase='uncertain' AND original_pause=0 AND review=0 FROM binding",
    );
    assert_row(
        &db,
        "SELECT count(*)=2 AND sum(snapshot)=79 AND sum(desired='FULFILLED')=1 AND sum(desired='CANCELED')=1 AND count(manual_result)=0 FROM operations",
    );
    assert!(
        db.execute(
            "UPDATE operations SET manual_result='CANCELED' WHERE seq=2",
            []
        )
        .is_err()
    );
}

#[test]
fn manual_write_failure_never_clears_review() {
    let mut r = Rig::new();
    r.fact(PlatformFact::Subscribed(limited(false, false)));
    r.answer(Request::ReadPause, Reply::Pause(held()));
    r.buy("A");
    r.review();
    r.db.execute_batch("CREATE TRIGGER broken BEFORE UPDATE OF manual_result ON operations BEGIN SELECT RAISE(FAIL,'io'); END;").unwrap();
    let input = runtime::command(Some("resolve 1 1 CANCELED")).unwrap();
    assert!(r.cycle.step(r.now, input, &mut r.world).is_err());
    assert_row(&r.db, "SELECT manual_check AND NOT clean_exit FROM session");
    assert_row(
        &r.db,
        "SELECT manual_result IS NULL AND observed IS NULL AND desired='CANCELED' FROM operations",
    );
}

#[test]
fn mismatched_history_is_never_delivered_to_new_target() {
    let mut r = Rig::ready();
    r.start();
    r.tick(10);
    drop(r.cycle);
    r.db.execute("UPDATE operations SET reward_id='different'", [])
        .unwrap();
    let path = r.root.path().join(".local/streamerbot");
    assert!(
        Cycle::open(
            &path,
            Config::load(&path.join("config.json")).unwrap(),
            &mut r.world
        )
        .is_err()
    );
}

fn reopen(r: Rig, fresh: bool) -> Rig {
    let Rig {
        root,
        db,
        cycle,
        mut world,
        ..
    } = r;
    drop(cycle);
    let path = root.path().join(".local/streamerbot");
    if fresh {
        world = World::default()
    }
    let cycle = Cycle::open(
        &path,
        Config::load(&path.join("config.json")).unwrap(),
        &mut world,
    )
    .unwrap();
    Rig {
        root,
        db,
        cycle,
        world,
        now: Default::default(),
        epoch: 2,
    }
}

#[test]
fn recover_reservation_snapshot_application_rollback_and_decision() {
    for phase in ["reserved", "armed", "active", "rolled_back", "finished"] {
        for fresh in [true, false] {
            let mut r = Rig::ready();
            if phase == "reserved" {
                r.buy("A")
            } else {
                r.start();
                match phase {
                    "armed" => {
                        r.db.execute_batch("UPDATE operations SET phase='armed', started_ms=NULL")
                            .unwrap();
                        r.world.screen = 37;
                    }
                    "rolled_back" => {
                        r.world.screen = 37;
                        r.world.restores = 1;
                    }
                    "finished" => r.tick(10),
                    _ => {}
                }
            }
            let mut r = reopen(r, fresh);
            assert_row(
                &r.db,
                "SELECT stopped AND manual_check AND NOT payment_check FROM session",
            );
            if phase != "finished" {
                assert_row(
                    &r.db,
                    "SELECT phase='done' AND desired='CANCELED' AND elapsed_ms IS NULL FROM operations",
                )
            } else {
                assert_row(
                    &r.db,
                    "SELECT phase='done' AND desired='FULFILLED' AND elapsed_ms=10000 FROM operations",
                )
            }
            if phase != "reserved" {
                assert_row(&r.db, "SELECT pause_phase='uncertain' FROM binding");
                if phase != "finished" {
                    assert_eq!(r.world.screen, 37)
                }
            }
            assert!(r.world.restores <= 1);
            let starts = r.world.starts;
            r.step(Input::Resume);
            r.step(Input::Checked);
            r.buy("A");
            assert_eq!(r.world.starts, starts);
            assert!(!r.cycle.ready().unwrap());
            assert!(r.cycle.next_deadline().is_none());
        }
    }
}

#[test]
fn restart_needs_separate_checked_and_resume() {
    let mut r = Rig::ready();
    r.buy("A");
    let mut r = reopen(r, false);
    r.fact(PlatformFact::Subscribed(Profile::Synthetic));
    r.answer(Request::ReadPause, Reply::Pause(pause(None)));
    r.answer(Request::Read(purchase("A")), status("A", Status::Canceled));
    r.answer(Request::Pending(None), page(&[], None));
    r.step(Input::Resume);
    assert_row(&r.db, "SELECT stopped AND manual_check FROM session");
    r.step(Input::Checked);
    assert_row(&r.db, "SELECT stopped AND NOT manual_check FROM session");
    r.step(Input::Resume);
    assert!(r.cycle.ready().unwrap());
    r.buy("A");
    assert_eq!(r.world.starts, 0);
}

#[test]
fn lock_binding_and_lost_history() {
    let mut r = Rig::ready();
    let path = r.root.path().join(".local/streamerbot");
    let open = |world: &mut World| {
        Cycle::open(
            &path,
            Config::load(&path.join("config.json")).unwrap(),
            world,
        )
    };
    assert!(open(&mut r.world).is_err());
    r.start();
    drop(r.cycle);
    let mut config = common::config();
    config["group"] = "other".into();
    std::fs::write(path.join("config.json"), config.to_string()).unwrap();
    assert!(open(&mut r.world).is_err());
    assert_eq!(r.world.screen, 37);
    assert_row(&r.db, "SELECT reward_group='fake-group' FROM binding");
    drop(r.db);
    std::fs::remove_file(path.join("state.sqlite3")).unwrap();
    assert!(open(&mut r.world).is_err());
    assert!(!path.join("state.sqlite3").exists());
    assert!(!r.root.path().join(".local/demo").exists());
}

#[test]
fn failed_writes_cannot_start_or_prevent_rollback() {
    for stop in [true, false] {
        let mut r = Rig::ready();
        if stop {
            r.start()
        }
        r.db.execute_batch("CREATE TRIGGER broken BEFORE UPDATE ON session BEGIN SELECT RAISE(FAIL,'io'); END;
            CREATE TRIGGER arm_broken BEFORE UPDATE OF snapshot ON operations BEGIN SELECT RAISE(FAIL,'io'); END;").unwrap();
        let input = if stop {
            Input::Stop
        } else {
            r.buy("A");
            r.hold();
            Input::Network(
                1,
                PlatformFact::Reply(
                    r.next(Request::Read(purchase("A"))),
                    status("A", Status::Unfulfilled),
                ),
            )
        };
        assert!(r.cycle.step(r.now, input, &mut r.world).is_err());
        assert_eq!(
            (r.world.screen, r.world.starts, r.world.restores),
            (37, usize::from(stop), usize::from(stop))
        );
        assert!(!r.cycle.ready().unwrap());
        assert_row(&r.db, "SELECT NOT clean_exit FROM session");
    }
}

#[test]
fn cli_recovers_even_with_invalid_config_then_refuses_without_network() {
    let mut r = Rig::ready();
    r.start();
    drop(r.cycle);
    std::fs::write(
        r.root.path().join(".local/streamerbot/config.json"),
        "invalid",
    )
    .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_stream-effects"))
        .current_dir(r.root.path())
        .env_remove("STREAMERBOT_WS_PASSWORD")
        .args(["streamerbot", "run"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("NO-GO"));
    assert_row(
        &r.db,
        "SELECT desired='CANCELED' AND phase='done' FROM operations",
    );
    assert_row(
        &r.db,
        "SELECT stopped AND manual_check AND NOT payment_check FROM session",
    );
    assert!(!r.root.path().join(".local/demo").exists());
}
