use crate::{Engine, Error, Event, Kind, RawPurchase, Resource, World};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

#[derive(Default)]
struct Payments(HashMap<String, (i64, String)>);

fn cents(amount: &str) -> Option<i64> {
    let (whole, fraction) = amount.split_once('.').unwrap_or((amount, "00"));
    if !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || !(1..=2).contains(&fraction.len())
    {
        return None;
    }
    let minor = fraction.parse::<i64>().ok()? * if fraction.len() == 1 { 10 } else { 1 };
    let total = whole
        .parse::<i64>()
        .ok()?
        .checked_mul(100)?
        .checked_add(minor)?;
    (total > 0).then_some(total)
}

fn sample(id: &str, amount: &str) -> Value {
    json!({"provider":"DonationAlerts","id":id,"is_test":false,"amount":amount,"currency":"RUB"})
}

impl Payments {
    fn admit(&mut self, v: &Value) -> Result<Event, &'static str> {
        let id = v["id"].as_str().ok_or("отказ")?;
        let currency = v["currency"].as_str().ok_or("отказ")?;
        let amount = v["amount"].as_str().and_then(cents).ok_or("отказ")?;
        if v["provider"] != "DonationAlerts"
            || !(1..=64).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || currency.len() != 3
            || !currency.bytes().all(|b| b.is_ascii_uppercase())
        {
            return Err("отказ");
        }
        if v["is_test"].as_bool().ok_or("отказ")? {
            return Err("тест источника");
        }
        let pair = (amount, currency.to_owned());
        if let Some(first) = self.0.get(id) {
            return Err(if *first == pair {
                "повтор"
            } else {
                "конфликт"
            });
        }
        self.0.insert(id.into(), pair);
        let preset = match (amount, currency) {
            (10000, "RUB") => "blur",
            (20000, "RUB") => "sensitivity",
            _ => return Err("нет тарифа"),
        };
        Ok(Event::Purchase(RawPurchase {
            source: "payment-sim".into(),
            kind: Kind::Donation,
            operation_id: id.into(),
            reward_id: None,
            preset: Some(preset.into()),
            text: String::new(),
            transport_id: String::new(),
        }))
    }
}

pub fn test() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let mut world = World {
        screen: 37,
        mouse: 21,
        ..World::default()
    };
    let mut engine = Engine::open(dir.path(), &mut world)?;
    let mut payments = Payments::default();
    println!("TEST DonationAlerts");
    for (time, input, expected) in [
        (0, Some(("A", "100")), (1, 0, 1, 21)),
        (1, Some(("B", "100.00")), (1, 0, 1, 21)),
        (3, Some(("C", "200")), (2, 0, 1, 80)),
        (10, None, (3, 1, 1, 80)),
        (13, None, (3, 2, 1, 21)),
        (20, None, (3, 3, 37, 21)),
    ] {
        let event = input
            .map(|(id, amount)| payments.admit(&sample(id, amount)))
            .transpose()?;
        engine.advance_to(Duration::from_secs(time), event.as_slice(), &mut world)?;
        if (world.starts, world.restores, world.screen, world.mouse) != expected {
            return Err("TEST: нарушен график эффектов".into());
        }
        if time == 1 {
            println!("1s B: ожидание экрана");
        }
        for line in engine.log.drain(..) {
            println!("{line}");
        }
    }
    engine.shutdown(&mut world)?;
    drop(engine);
    let mut engine = Engine::open(dir.path(), &mut world)?;
    let mut provider_test = sample("D", "100");
    provider_test["is_test"] = json!(true);
    for (v, expected) in [
        (sample("A", "100.0"), "повтор"),
        (sample("A", "200"), "конфликт"),
        (provider_test, "тест источника"),
        (sample("E", "101"), "нет тарифа"),
        (sample("F", "100.001"), "отказ"),
    ] {
        let reason = payments.admit(&v).err();
        if reason != Some(expected) {
            return Err("TEST: неверный допуск".into());
        }
        println!("{}: {expected}", v["id"].as_str().ok_or("TEST: нет ID")?);
    }
    if world.starts != 3 || !engine.reviews()?.is_empty() || world.commands != 0 {
        return Err("TEST: ошибка повторного входа".into());
    }
    println!(
        "TEST запусков: {}, восстановлений: {}",
        world.starts, world.restores
    );
    println!("TEST ошибка и стоп");
    let failed = payments.admit(&sample("D", "100"))?;
    world.partial_apply = Some(Resource::Screen);
    engine.advance_to(Duration::ZERO, &[failed], &mut world)?;
    if (world.starts, world.restores, world.screen) != (4, 4, 37) {
        return Err("TEST: ошибка отката".into());
    }
    world.partial_apply = None;
    let pending = [
        payments.admit(&sample("G", "100"))?,
        payments.admit(&sample("H", "100"))?,
    ];
    engine.advance_to(Duration::ZERO, &pending, &mut world)?;
    engine.advance_to(Duration::from_secs(10), &[Event::Stop], &mut world)?;
    engine.advance_to(Duration::from_secs(10), &[Event::Resume], &mut world)?;
    engine.advance_to(Duration::from_secs(30), &pending, &mut world)?;
    let reviews = engine.reviews()?;
    let expected = [
        ("D", "partial_apply", None),
        ("G", "stopped", Some(10000)),
        ("H", "stopped", None),
    ];
    if (world.starts, world.restores, world.screen, world.commands) != (5, 5, 37, 0)
        || !reviews
            .iter()
            .map(|r| (r.key.operation_id.as_str(), r.reason.as_str(), r.elapsed_ms))
            .eq(expected)
    {
        return Err("TEST: ошибка остановки или разбора".into());
    }
    for r in reviews {
        println!("{}: ручной разбор ({})", r.key, r.reason);
    }
    engine.shutdown(&mut world)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_positive_cents() {
        for amount in ["100", "100.0", "100.00"] {
            assert_eq!(cents(amount), Some(10000));
        }
        assert_eq!(cents("0.01"), Some(1));
        assert_eq!(cents("1.2"), Some(120));
        assert_eq!(cents("92233720368547758.07"), Some(i64::MAX));
        for amount in [
            "",
            "0",
            "0.00",
            "-1",
            "+1",
            " 100",
            "100 ",
            ".1",
            "1.",
            "1.2.3",
            "1e2",
            "1,0",
            "100.001",
            "１",
            "1.+1",
            "92233720368547758.08",
            "92233720368547759",
            "99999999999999999999",
        ] {
            assert_eq!(cents(amount), None, "{amount}");
        }
    }

    #[test]
    fn invalid_fields_never_reserve_an_id() {
        let mut p = Payments::default();
        for (field, invalid) in [
            ("provider", json!("other")),
            ("id", json!("")),
            ("id", json!(" ")),
            ("id", json!("Я")),
            ("id", json!("a/b")),
            ("id", json!("x".repeat(65))),
            ("is_test", json!("false")),
            ("is_test", json!(0)),
            ("amount", json!(100)),
            ("amount", json!("0")),
            ("currency", json!("rub")),
            ("currency", json!("US")),
            ("currency", json!("R1B")),
        ] {
            let mut v = sample("X", "100");
            v[field] = invalid;
            assert_eq!(p.admit(&v).err(), Some("отказ"));
            v.as_object_mut().unwrap().remove(field);
            assert_eq!(p.admit(&v).err(), Some("отказ"));
        }
        assert!(p.0.is_empty());
        assert!(p.admit(&sample(&"X_1-".repeat(16), "100")).is_ok());
    }

    #[test]
    fn compare_original_pair_before_tariff() {
        let mut p = Payments::default();
        let mut v = sample("X", "100");
        v["is_test"] = json!(true);
        assert_eq!(p.admit(&v).err(), Some("тест источника"));
        v["is_test"] = json!(false);
        v["text"] = json!("sensitivity");
        v["name"] = json!("other");
        v["transport_id"] = json!("other");
        v["daAmountMain"] = json!(200);
        let Event::Purchase(raw) = p.admit(&v).unwrap() else {
            panic!()
        };
        assert_eq!(raw.operation_id, "X");
        assert_eq!(raw.preset.as_deref(), Some("blur"));
        assert!(raw.text.is_empty() && raw.transport_id.is_empty());
        v["currency"] = json!("USD");
        assert_eq!(p.admit(&v).err(), Some("конфликт"));
        assert_eq!(p.admit(&sample("X", "200")).err(), Some("конфликт"));
        assert_eq!(p.admit(&sample("X", "100.00")).err(), Some("повтор"));
        v["id"] = json!("x");
        assert_eq!(p.admit(&v).err(), Some("нет тарифа"));
        assert_eq!(p.admit(&v).err(), Some("повтор"));
        assert_eq!(p.admit(&sample("x", "100")).err(), Some("конфликт"));
        assert_eq!(p.admit(&sample("a", "100.01")).err(), Some("нет тарифа"));
    }
}
