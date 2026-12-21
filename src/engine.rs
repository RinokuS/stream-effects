use crate::executor::{Running, restore};
use crate::{Decision, Error, Event, Key, Kind, Status, Store, World, normalize, platform};
use std::path::Path;
use std::time::Duration;

pub struct Engine {
    store: Store,
    now: Duration,
    running: Option<Running>,
    closed: bool,
    pub log: Vec<String>,
}

impl Engine {
    pub fn open(dir: &Path, _: &mut World) -> Result<Self, Error> {
        let store = Store::open(dir)?;
        store.require_idle()?;
        Ok(Self {
            store,
            now: Duration::ZERO,
            running: None,
            closed: false,
            log: Vec::new(),
        })
    }

    pub fn advance_to(
        &mut self,
        t: Duration,
        events: &[Event],
        world: &mut World,
    ) -> Result<(), Error> {
        if self.closed {
            return Err("Сеанс завершён".into());
        }
        if t < self.now {
            return Err("Нельзя перемещать время назад".into());
        }
        if events
            .iter()
            .any(|e| !matches!(e, Event::Purchase(p) if p.kind == Kind::Points))
        {
            return Err("Поддерживаются только награды за баллы".into());
        }

        while let Some(running) = &self.running
            && running.deadline <= t
        {
            self.now = running.deadline;
            restore(world, running.resource, running.snapshot)?;
            self.store.finish(&running.key, self.now)?;
            let key = self.running.take().unwrap().key;
            self.record(&key, "restored");
            if self.store.release_pause()? {
                world.paused = false;
            }
            self.confirm(world, &key)?;
        }
        self.now = t;
        let mut purchase_error = None;
        for event in events {
            let Event::Purchase(raw) = event else {
                unreachable!()
            };
            let p = match normalize(raw.clone()) {
                Ok(Some(p)) => p,
                Ok(None) => continue,
                Err(error) => {
                    purchase_error.get_or_insert(error);
                    continue;
                }
            };
            let deadline = Running::deadline(self.now, p.preset)?;
            let decision = self.store.admit(&p)?;
            match decision {
                Decision::Duplicate => continue,
                Decision::Conflict => {
                    purchase_error
                        .get_or_insert_with(|| "Данные повторной заявки отличаются".into());
                    continue;
                }
                Decision::Waiting | Decision::Review => {
                    return Err("Неожиданное решение для награды".into());
                }
                Decision::Reserved | Decision::Canceled => {}
            }
            world
                .rewards
                .entry(p.key.operation_id.clone())
                .or_insert(Status::Unfulfilled);
            if decision == Decision::Canceled {
                self.confirm(world, &p.key)?;
                continue;
            }
            self.store.pause(world.paused)?;
            world.paused = true;
            let preset = p.preset;
            let running = Running::start(&self.store, world, p, self.now, deadline)?;
            self.record(&running.key, &format!("{} started", preset.name()));
            self.running = Some(running);
        }
        purchase_error.map_or(Ok(()), Err)
    }

    fn record(&mut self, key: &Key, result: &str) {
        self.log.push(format!(
            "{}s points:{} {result}",
            self.now.as_secs(),
            key.operation_id
        ));
    }

    fn confirm(&mut self, world: &mut World, key: &Key) -> Result<(), Error> {
        let status = platform::deliver(&self.store, world, key)?;
        self.record(key, &format!("{status} confirmed"));
        Ok(())
    }

    pub fn shutdown(&mut self, _: &mut World) -> Result<(), Error> {
        self.store.require_idle()?;
        self.closed = true;
        Ok(())
    }
}
