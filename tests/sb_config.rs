mod common;
use common::*;
use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};
use tokio_tungstenite::tungstenite::{Message, accept};

fn cli(dir: &tempfile::TempDir) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_stream-effects"));
    c.current_dir(dir.path())
        .env_remove("STREAMERBOT_WS_PASSWORD");
    c
}

#[test]
fn isolated_test_mode() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let root = tempfile::tempdir().unwrap();
    let run = || {
        let out = cli(&root)
            .args(["streamerbot", "test"])
            .env("STREAMERBOT_WS_PASSWORD", "fake-secret-marker")
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.lines().all(|l| l.starts_with("TEST ")));
        assert!(!text.contains("fake-"));
        assert_eq!(text.matches("started").count(), 1);
        assert_eq!(text.matches("restored").count(), 1);
        assert!(text.find("restored 37").unwrap() < text.find("FULFILLED").unwrap());
        assert!(
            text.contains("restored 37")
                && text.contains("op-2 CANCELED confirmed")
                && text.contains("op-1 FULFILLED confirmed")
        );
        text
    };
    let first = run();
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    let dir = root.path().join(".local/streamerbot");
    let demo = root.path().join(".local/demo");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir(&demo).unwrap();
    let mut v = config();
    v["port"] = json!(listener.local_addr().unwrap().port());
    v["preset"] = json!("fake-invalid");
    let traps = [
        (dir.join("config.json"), v.to_string()),
        (dir.join("state.sqlite3"), "fake-state".into()),
        (demo.join("state.sqlite3"), "fake-demo".into()),
    ];
    for (path, text) in &traps {
        std::fs::write(path, text).unwrap();
    }
    assert_eq!(run(), first);
    assert!(
        !cli(&root)
            .args(["streamerbot", "test", "--host", "127.0.0.1"])
            .output()
            .unwrap()
            .status
            .success()
    );
    for (path, text) in traps {
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 2);
    assert_eq!(std::fs::read_dir(demo).unwrap().count(), 1);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn rejected_before_network_or_history() {
    let root = directory(&config());
    for args in [
        vec!["streamerbot"],
        vec!["streamerbot", "other"],
        vec!["streamerbot", "probe", "--force"],
    ] {
        let out = cli(&root).args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("probe"));
    }
    let mut invalid = vec![config().to_string().replacen('{', r#"{"port":1,"#, 1)];
    for (field, val) in [
        ("port", json!(0)),
        ("port", json!(65536)),
        ("auth", json!("auto")),
        ("host", json!("fake-host")),
        ("group", json!("x\n")),
        ("preset", json!("shell")),
        ("reward_id", json!(" ")),
        ("broadcaster_id", json!("")),
        ("actions", json!({"pause":"fake"})),
        ("actions", Value::Null),
    ] {
        let mut c = config();
        c[field] = val;
        invalid.push(c.to_string());
    }
    let mut c = config();
    c["actions"]["pause"] = json!("d");
    invalid.push(c.to_string());
    for v in invalid {
        std::fs::write(root.path().join(".local/streamerbot/config.json"), v).unwrap();
        let out = cli(&root).args(["streamerbot", "probe"]).output().unwrap();
        assert!(!out.status.success());
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(text.contains("config.json") && !text.contains("fake"));
    }
    let mut c = config();
    c["auth"] = json!("required");
    let root = directory(&c);
    let out = cli(&root).args(["streamerbot", "probe"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("STREAMERBOT_WS_PASSWORD"));
    assert!(
        !root
            .path()
            .join(".local/streamerbot/instance.lock")
            .exists()
    );
    assert!(!root.path().join(".local/demo").exists());
}

#[test]
fn real_loopback_probe_is_read_only_and_redacts_frames() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut c = config();
    c["port"] = json!(listener.local_addr().unwrap().port());
    c.as_object_mut().unwrap().remove("actions");
    let root = directory(&c);
    let mut child = cli(&root)
        .args(["streamerbot", "probe"])
        .env("STREAMERBOT_WS_PASSWORD", "fake-marker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut previous = Value::Null;
    for (index, e) in events().iter().take(2).enumerate() {
        let start = std::time::Instant::now();
        let stream = loop {
            if let Ok((s, _)) = listener.accept() {
                break s;
            }
            assert!(child.try_wait().unwrap().is_none() && start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut ws = accept(stream).unwrap();
        let mut s = session();
        ws.send(Message::Text(s["Hello"].to_string().into()))
            .unwrap();
        for name in ["GetBroadcaster", "GetEvents", "Subscribe"] {
            let v: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(v["request"], name);
            if name == "GetBroadcaster" {
                assert_ne!(previous, v["id"]);
                previous = v["id"].clone();
            }
            s[name]["id"] = v["id"].clone();
            ws.send(Message::Text(s[name].to_string().into())).unwrap();
        }
        let mut synthetic = e.clone();
        synthetic["data"]["isTest"] = json!(true);
        synthetic["data"]["redemptionId"] = json!("fake-test");
        ws.send(Message::Text(synthetic.to_string().into()))
            .unwrap();
        ws.send(Message::Text(e.to_string().into())).unwrap();
        ws.send(Message::Ping(Default::default())).unwrap();
        assert!(ws.read().unwrap().is_pong());
        if index == 0 {
            ws.close(None).unwrap();
        }
    }
    writeln!(child.stdin.as_mut().unwrap(), "stop\nquit").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success() && text.contains("NO-GO") && text.contains("1.0.0"));
    assert_eq!(text.matches("op-1").count(), 2);
    assert_eq!(text.matches("test event ignored").count(), 2);
    assert!(!text.contains("op-2"));
    assert_eq!(text.matches("Streamer.bot 1.0.0").count(), 2);
    assert!(!text.contains("fake") && !text.contains("started"));
    assert!(
        !root
            .path()
            .join(".local/streamerbot/state.sqlite3")
            .exists()
    );
    assert!(!root.path().join(".local/demo").exists());
}

#[test]
fn run_without_profile_is_no_go() {
    let root = directory(&config());
    let out = cli(&root).args(["streamerbot", "run"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("NO-GO"));
    assert!(!root.path().join(".local/demo").exists());
    let db =
        rusqlite::Connection::open(root.path().join(".local/streamerbot/state.sqlite3")).unwrap();
    assert_row(
        &db,
        "SELECT clean_exit AND manual_check AND NOT EXISTS(SELECT 1 FROM operations) FROM session",
    );
}
