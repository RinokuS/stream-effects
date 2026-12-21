use crate::{Error, Key, Preset, Purchase, Resource, Store, World};
use std::time::Duration;

pub(crate) struct Running {
    pub key: Key,
    pub resource: Resource,
    pub snapshot: i32,
    pub deadline: Duration,
}

impl Running {
    pub fn deadline(now: Duration, preset: Preset) -> Result<Duration, Error> {
        let deadline = now
            .checked_add(preset.duration())
            .ok_or("Недопустимый срок эффекта")?;
        // Оба момента должны помещаться в INTEGER до резервирования ресурса.
        i64::try_from(deadline.as_millis())?;
        Ok(deadline)
    }

    pub fn start(
        store: &Store,
        world: &mut World,
        purchase: Purchase,
        now: Duration,
        deadline: Duration,
    ) -> Result<Self, Error> {
        let resource = purchase.preset.resource();
        let snapshot = world.read(resource);
        store.arm(&purchase.key, snapshot)?;
        let target = world.apply(purchase.preset);
        if world.read(resource) != target {
            restore(world, resource, snapshot)?;
            return Err("Не удалось проверить запуск".into());
        }
        if let Err(error) = store.activate(&purchase.key, now) {
            restore(world, resource, snapshot)?;
            return Err(error);
        }
        Ok(Self {
            key: purchase.key,
            resource,
            snapshot,
            deadline,
        })
    }
}

pub(crate) fn restore(world: &mut World, resource: Resource, snapshot: i32) -> Result<(), Error> {
    if world.read(resource) != snapshot {
        world.reset(resource, snapshot);
        if world.read(resource) != snapshot {
            return Err("Не удалось восстановить исходное значение".into());
        }
    }
    Ok(())
}
