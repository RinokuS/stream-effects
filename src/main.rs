use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};
use stream_effects::{Engine, Error, Event, Kind, RawPurchase, World};

fn review_report(engine: &Engine) -> Result<(), Error> {
    println!("Платежи на разбор:");
    for review in engine.reviews()? {
        let elapsed = review
            .elapsed_ms
            .map_or_else(|| "unknown".into(), |ms| format!("{ms}ms"));
        println!(
            "{}:{} {} {} {elapsed}",
            review.key.source.escape_debug(),
            review.key,
            review.preset,
            review.reason.escape_debug()
        );
    }
    Ok(())
}

fn demo() -> Result<(), Error> {
    let mut world = World::default();
    let mut engine = Engine::open(Path::new(".local/demo"), &mut world)?;
    let stopped = engine.stopped()?;
    let check = engine.manual_check()?;
    if stopped || check {
        for line in &engine.log {
            eprintln!("{line}");
        }
        review_report(&engine)?;
        engine.shutdown(&mut world)?;
        if stopped {
            return Err("Сеанс остановлен: требуется команда Resume от оператора".into());
        }
        return Err("Требуется ручная сверка".into());
    }
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_nanos();
    let reward = Event::Purchase(RawPurchase {
        source: "twitch-sim".into(),
        kind: Kind::Points,
        operation_id: format!("r{stamp}-{}", std::process::id()),
        reward_id: Some("reward-blur".into()),
        preset: None,
        text: String::new(),
        transport_id: String::new(),
    });
    engine.advance_to(Duration::ZERO, &[reward], &mut world)?;
    engine.advance_to(Duration::from_secs(10), &[], &mut world)?;
    engine.shutdown(&mut world)?;
    for line in &engine.log {
        println!("{line}");
    }
    review_report(&engine)
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = if args == ["demo"] {
        demo()
    } else if args == ["windows", "blur"] {
        stream_effects::overlay::blur()
    } else if args == ["windows", "blur", "--debug"] {
        stream_effects::overlay::blur_with_debug(true)
    } else if args == ["windows", "blur", "--obs"] {
        stream_effects::overlay::blur_with_obs(false)
    } else if args == ["windows", "blur", "--obs", "--debug"] {
        stream_effects::overlay::blur_with_obs(true)
    } else if args == ["donations", "test"] {
        stream_effects::donations::test().map_err(|_| "TEST: ошибка репетиции донатов".into())
    } else if args == ["donations", "probe"] {
        stream_effects::runtime::donation_probe()
    } else if args == ["streamerbot", "test"] {
        stream_effects::runtime::test()
    } else if args == ["streamerbot", "probe"] {
        stream_effects::runtime::probe()
    } else if args == ["streamerbot", "run"] {
        stream_effects::runtime::run()
    } else {
        Err("Использование: stream-effects demo | windows blur [--obs] [--debug] | streamerbot probe | streamerbot test | streamerbot run | donations test | donations probe".into())
    };
    exit_code(result)
}

fn exit_code(result: Result<(), Error>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is::<stream_effects::overlay::Reported>() => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[test]
fn blocked_overlay_stderr_cannot_prevent_exit() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::time::Instant;
    use stream_effects::overlay::Reported;

    const CASE: &str = "STREAM_EFFECTS_TEST_BLOCKED_STDERR";
    if let Ok(case) = std::env::var(CASE) {
        let (ready, locked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut stderr = std::io::stderr().lock();
            ready.send(()).unwrap();
            loop {
                stderr.write_all(&[0; 8192]).unwrap();
            }
        });
        locked.recv().unwrap();
        let message = match case.as_str() {
            "stop" => "Прервано: стоп оператора",
            "removal" => "Ошибка снятия слоя",
            _ => unreachable!(),
        };
        assert_eq!(exit_code(Err(Reported(message).into())), ExitCode::FAILURE);
        std::process::exit(1);
    }

    for case in ["stop", "removal"] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "blocked_overlay_stderr_cannot_prevent_exit",
                "--nocapture",
            ])
            .env(CASE, case)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(1), "{case}");
                break;
            }
            if started.elapsed() > Duration::from_secs(2) {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{case}: процесс завис при занятом stderr");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
