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
    if !std::env::args_os().skip(1).eq(["demo"]) {
        eprintln!("Использование: stream-effects demo");
        return ExitCode::FAILURE;
    }
    match demo() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
