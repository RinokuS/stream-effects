use std::time::Duration;
use stream_effects::{Kind, Preset, RawPurchase, Resource, normalize};

fn reward() -> RawPurchase {
    RawPurchase {
        source: "twitch-sim".into(),
        kind: Kind::Points,
        operation_id: "r1".into(),
        reward_id: Some("reward-blur".into()),
        preset: None,
        text: "sensitivity".into(),
        transport_id: "reward-sensitivity".into(),
    }
}

fn donation() -> RawPurchase {
    RawPurchase {
        source: "payment-sim".into(),
        kind: Kind::Donation,
        operation_id: "p1".into(),
        reward_id: None,
        preset: Some("sensitivity".into()),
        text: "blur".into(),
        transport_id: "reward-blur".into(),
    }
}

#[test]
fn reject_invalid_purchase() {
    let mut empty_id = reward();
    empty_id.operation_id.clear();
    assert!(normalize(empty_id).is_err());

    let mut foreign = reward();
    foreign.reward_id = Some("other".into());
    assert!(matches!(normalize(foreign), Ok(None)));

    let mut unknown = donation();
    unknown.preset = Some("stop".into());
    assert!(normalize(unknown).is_err());
    let mut overridden = reward();
    overridden.preset = Some("unknown".into());
    assert!(normalize(overridden).is_err());

    let mut missing = reward();
    missing.reward_id = None;
    assert!(normalize(missing).is_err());
    let mut blank = reward();
    blank.reward_id = Some("  ".into());
    assert!(normalize(blank).is_err());
    let mut mixed = donation();
    mixed.reward_id = Some("reward-blur".into());
    assert!(normalize(mixed).is_err());
    let mut wrong_source = donation();
    wrong_source.source = "twitch-sim".into();
    assert!(normalize(wrong_source).is_err());
}

#[test]
fn only_configured_ids_select_the_effect() {
    let points = normalize(reward()).unwrap().unwrap();
    assert_eq!(points.key.operation_id, "r1");
    assert_eq!(points.key.kind, Kind::Points);
    assert_eq!(points.reward_id.as_deref(), Some("reward-blur"));
    assert_eq!(points.preset, Preset::Blur);
    assert_eq!(points.preset.resource(), Resource::Screen);
    assert_eq!(points.preset.duration(), Duration::from_secs(10));

    let payment = normalize(donation()).unwrap().unwrap();
    assert_eq!(payment.key.operation_id, "p1");
    assert_eq!(payment.key.source, "payment-sim");
    assert_eq!(payment.preset, Preset::Sensitivity);
    assert_eq!(payment.preset.resource(), Resource::Mouse);
    assert_eq!(payment.preset.duration(), Duration::from_secs(10));

    let mut mouse = reward();
    mouse.reward_id = Some("reward-sensitivity".into());
    assert_eq!(
        normalize(mouse).unwrap().unwrap().preset,
        Preset::Sensitivity
    );
    let mut screen = donation();
    screen.preset = Some("blur".into());
    assert_eq!(normalize(screen).unwrap().unwrap().preset, Preset::Blur);
}
