use crate::{Error, Key, Status, Store, World};

pub(crate) fn deliver(store: &Store, world: &mut World, key: &Key) -> Result<String, Error> {
    let desired = store.desired(key)?;
    let target = match desired.as_str() {
        "CANCELED" => Status::Canceled,
        "FULFILLED" => Status::Fulfilled,
        _ => return Err("Нет решения по награде".into()),
    };
    world.send(&key.operation_id, target);
    let observed = match world.rewards.get(&key.operation_id) {
        Some(Status::Canceled) => "CANCELED",
        Some(Status::Fulfilled) => "FULFILLED",
        Some(Status::Unfulfilled) => "UNFULFILLED",
        None => return Err("Статус награды недоступен".into()),
    };
    store.observe(key, observed)?;
    if observed != desired {
        return Err("Статус награды не совпадает с решением".into());
    }
    Ok(desired)
}
