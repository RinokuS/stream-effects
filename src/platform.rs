use crate::{Decision, Error, Key, Status, Store, World, normalize};

pub(crate) fn deliver(
    store: &Store,
    world: &mut World,
    key: &Key,
) -> Result<Option<String>, Error> {
    if world.disconnected {
        return Ok(None);
    }
    let id = &key.operation_id;
    let (reward_id, desired) = store.desired(key)?;
    let target = match desired.as_str() {
        "CANCELED" => Status::Canceled,
        "FULFILLED" => Status::Fulfilled,
        _ => return Err("Нет решения по награде".into()),
    };
    let mut status = world.status(id, &reward_id);
    if status == Some(Status::Unfulfilled) {
        world.send(id, target);
        if world.disconnected {
            return Ok(None);
        }
        // Доставка не подтверждает результат: нужен отдельный запрос.
        status = world.status(id, &reward_id);
    }
    let observed = match status {
        Some(Status::Canceled) => "CANCELED",
        Some(Status::Fulfilled) => "FULFILLED",
        Some(Status::Unfulfilled) => "UNFULFILLED",
        None => return Err(format!("{key} статус награды недоступен").into()),
    };
    store.observe(key, observed)?;
    if observed != desired {
        return Err(format!("{key} статус {observed} не совпадает с решением {desired}").into());
    }
    Ok(Some(desired))
}

fn check_status(
    store: &Store,
    world: &mut World,
    key: Key,
    confirmed: &mut Vec<(Key, String)>,
    issues: &mut Vec<String>,
) -> Result<(), Error> {
    match deliver(store, world, &key) {
        Ok(Some(status)) => confirmed.push((key, status)),
        Ok(None) => {}
        Err(error) if error.is::<rusqlite::Error>() => return Err(error),
        Err(error) => issues.push(error.to_string()),
    }
    Ok(())
}

pub(crate) fn reconcile(
    store: &mut Store,
    world: &mut World,
    confirmed: &mut Vec<(Key, String)>,
) -> Result<(), Error> {
    let mut issues = Vec::new();
    for key in store.unconfirmed()? {
        check_status(store, world, key, confirmed, &mut issues)?;
    }
    let Some(pending) = world.pending() else {
        issues.push("Недоступен список ожидающих наград".into());
        return Err(issues.join("; ").into());
    };
    for raw in pending {
        let p = match normalize(raw) {
            Ok(Some(p)) => p,
            Ok(None) => continue,
            Err(error) => {
                issues.push(error.to_string());
                continue;
            }
        };
        // Повтор известного ключа, включая активный, не меняет его решение.
        match store.admit_with(&p, Some("missed"))? {
            Decision::Duplicate => {}
            Decision::Canceled => check_status(store, world, p.key, confirmed, &mut issues)?,
            _ => issues.push(format!("{} конфликт награды", p.key)),
        }
    }
    if world.disconnected {
        issues.push("Связь потеряна при сверке наград".into());
    }
    if !issues.is_empty() {
        return Err(issues.join("; ").into());
    }
    Ok(())
}
