use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};
use stream_effects::{Engine, Error, Event, Kind, RawPurchase, World};

fn demo() -> Result<(), Error> {
    let mut world = World::default();
    let mut engine = Engine::open(Path::new(".local/demo"), &mut world)?;
    if engine.stopped()? {
        return Err("Сеанс остановлен: требуется команда Resume от оператора".into());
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
    for line in engine.log {
        println!("{line}");
    }
    Ok(())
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
