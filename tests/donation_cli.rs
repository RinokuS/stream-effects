use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Output, Stdio},
    time::Duration,
};
use tokio_tungstenite::tungstenite::{Message, accept};

mod common;

fn run(dir: &tempfile::TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_stream-effects"))
        .current_dir(dir)
        .env_remove("STREAMERBOT_WS_PASSWORD")
        .arg("donations")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn donation_commands_are_exact() {
    let dir = tempfile::tempdir().unwrap();
    for args in [&[][..], &["run"], &["test", "extra"], &["probe", "extra"]] {
        let out = run(&dir, args);
        assert!(!out.status.success());
        let usage = String::from_utf8_lossy(&out.stderr);
        assert!(usage.contains("donations test") && usage.contains("donations probe"));
        assert!(!usage.contains("donations run"));
    }
}

#[test]
fn donation_probe_needs_its_own_settings() {
    let dir = tempfile::tempdir().unwrap();
    let out = run(&dir, &["probe"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(".local/donations/config.json"));
    assert!(!dir.path().join(".local").exists());
    let path = dir.path().join(".local/donations");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("config.json"), r#"{"port":8080}"#).unwrap();
    let out = run(&dir, &["probe"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("STREAMERBOT_WS_PASSWORD"));
}

fn start_probe(dir: &tempfile::TempDir, kind: &str) -> (Child, TcpListener) {
    let path = dir.path().join(".local").join(kind);
    std::fs::create_dir_all(&path).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut config = if kind == "streamerbot" {
        common::config()
    } else {
        json!({})
    };
    config["port"] = json!(listener.local_addr().unwrap().port());
    std::fs::write(path.join("config.json"), config.to_string()).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_stream-effects"))
        .current_dir(dir)
        .args([kind, "probe"])
        .env("STREAMERBOT_WS_PASSWORD", "fixture-marker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (child, listener)
}

fn next_connection(child: &mut Child, listener: &TcpListener) -> Option<TcpStream> {
    let start = std::time::Instant::now();
    let stream = loop {
        if let Ok((s, _)) = listener.accept() {
            break s;
        }
        if child.try_wait().unwrap().is_some() {
            return None;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    Some(stream)
}

#[test]
fn probes_retry_http_unavailability_but_stop_on_access_denial() {
    for kind in ["donations", "streamerbot"] {
        for statuses in [&[401][..], &[503, 403]] {
            let dir = tempfile::tempdir().unwrap();
            let (mut child, listener) = start_probe(&dir, kind);
            for status in statuses {
                let mut stream =
                    next_connection(&mut child, &listener).expect("expected handshake");
                assert!(
                    BufReader::new(&stream)
                        .lines()
                        .any(|line| line.unwrap().is_empty())
                );
                write!(
                    stream,
                    "HTTP/1.1 {status} Error\r\nX-Test: marker\r\nContent-Length: 6\r\n\r\nmarker"
                )
                .unwrap();
            }
            assert!(
                next_connection(&mut child, &listener).is_none(),
                "{kind} retried after {statuses:?}"
            );
            let out = child.wait_with_output().unwrap();
            assert!(!out.status.success());
            let output = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
            assert!(output.contains("повтор отключён") && !output.contains("marker"));
        }
    }
}

#[test]
fn donation_loopback_displays_presence_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".local/donations");
    let (mut child, listener) = start_probe(&dir, "donations");
    let stream = next_connection(&mut child, &listener).unwrap();
    let mut ws = accept(stream).unwrap();
    let text = |v: Value| Message::Text(v.to_string().into());
    ws.send(text(json!({"request":"Hello","info":{"version":"1.0.0"},"authentication":{"salt":"fixture","challenge":"marker"}}))).unwrap();
    for name in ["Authenticate", "Subscribe"] {
        let q: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(q["request"], name);
        ws.send(text(
            json!({"id":q["id"],"status":"ok","events":{"General":["Custom"]}}),
        ))
        .unwrap();
    }
    let mut v = json!({"event":{"source":"General","type":"Custom"},"data":{
        "kind":"stream-effects.donations.v1","provider":"DonationAlerts","amount":"marker",
        "currency":"present","payment_id":"unmapped","test_flag":"unmapped"}});
    ws.send(text(v.clone())).unwrap();
    v["data"]["amount"] = json!("missing");
    ws.send(text(v)).unwrap();
    ws.send(Message::Ping(Default::default())).unwrap();
    assert!(ws.read().unwrap().is_pong());
    writeln!(child.stdin.as_mut().unwrap(), "quit").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let output = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
    assert!(
        output.contains("NO-GO") && output.contains("1.0.0") && output.contains("General.Custom")
    );
    assert!(
        output.contains("amount=missing currency=present payment_id=unmapped test_flag=unmapped")
    );
    assert_eq!(output.matches("amount=").count(), 1);
    assert!(!output.contains("marker") && !output.contains("started"));
    assert_eq!(std::fs::read_dir(path).unwrap().count(), 1);
}

#[test]
fn donation_test_is_self_contained_and_repeatable() {
    let dir = tempfile::tempdir().unwrap();
    let first = run(&dir, &["test"]);
    let second = run(&dir, &["test"]);
    assert!(first.status.success() && second.status.success());
    assert_eq!(first.stdout, second.stdout);
    assert!(!dir.path().join(".local").exists());
    let text = String::from_utf8(first.stdout).unwrap();
    for label in [
        "TEST",
        "0s donation:A blur started",
        "1s B: ожидание экрана",
        "3s donation:C sensitivity started",
        "10s donation:A restored",
        "10s donation:B blur started",
        "13s donation:C restored",
        "20s donation:B restored",
        "запусков: 3",
        "повтор",
        "конфликт",
        "тест источника",
        "нет тарифа",
        "partial_apply",
        "stopped",
    ] {
        assert!(text.contains(label), "{label}: {text}");
    }
    assert_eq!(text.matches("ручной разбор").count(), 3);
}
