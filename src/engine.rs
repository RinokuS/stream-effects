use crate::executor::{Running, restore};
use crate::{
    Decision, Error, Event, Key, Kind, Purchase, Resource, Review, Store, World, normalize,
    platform,
};
use std::path::Path;
use std::time::Duration;

struct Batch {
    stop: bool,
    error: Option<Error>,
}

pub struct Engine {
    store: Store,
    now: Duration,
    running: Vec<Running>,
    closed: bool,
    pub log: Vec<String>,
}

impl Engine {
    pub fn open(dir: &Path, world: &mut World) -> Result<Self, Error> {
        let store = Store::open(dir)?;
        store.require_idle(true)?;
        let mut engine = Self {
            store,
            now: Duration::ZERO,
            running: Vec::new(),
            closed: false,
            log: Vec::new(),
        };
        engine.reconcile(world)?;
        Ok(engine)
    }

    pub fn stopped(&self) -> Result<bool, Error> {
        self.store.stopped()
    }

    pub fn reviews(&self) -> Result<Vec<Review>, Error> {
        self.store.reviews()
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
        let mut batch = Batch {
            stop: events.iter().any(|e| matches!(e, Event::Stop)),
            error: None,
        };
        let mut deadlines = Ok(());
        while let Some((index, running)) = self
            .running
            .iter()
            .enumerate()
            .min_by_key(|(_, r)| r.deadline)
        {
            if running.deadline > t || (running.deadline == t && batch.stop) {
                break;
            }
            self.now = running.deadline;
            let running = self.running.remove(index);
            let result = match self.finish(running, world, None, &mut batch) {
                Ok(Some(p)) => self.start(p, world, &mut batch),
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            };
            deadlines = deadlines.and(result);
        }
        self.now = t;
        if batch.stop {
            deadlines = deadlines.and(self.stop(world, &mut batch));
        }
        deadlines?;
        for event in events {
            let raw = match event {
                Event::Stop => continue,
                Event::Resume => {
                    if !batch.stop {
                        self.store.resume()?;
                        self.sync_pause(world)?;
                    }
                    continue;
                }
                Event::RetryRestore(resource) => {
                    self.retry_restore(world, *resource)?;
                    continue;
                }
                Event::Purchase(raw) => raw,
                Event::Disconnect => {
                    world.disconnected = true;
                    self.log.push("Связь с платформой потеряна".into());
                    continue;
                }
                Event::Reconnect => {
                    world.disconnected = false;
                    if let Some(error) = self.reconcile(world)? {
                        batch.error.get_or_insert(error);
                    }
                    continue;
                }
                Event::ManualCheckComplete => {
                    self.store.complete_check()?;
                    self.sync_pause(world)?;
                    continue;
                }
            };
            let p = match normalize(raw.clone()) {
                Ok(Some(p)) => p,
                Ok(None) => continue,
                Err(error) => {
                    batch.error.get_or_insert(error);
                    continue;
                }
            };
            if p.key.kind == Kind::Points {
                if let Err(error) = Running::deadline(self.now, p.preset) {
                    batch.error.get_or_insert(error);
                    continue;
                }
                if world.group_pause().is_none() {
                    self.sync_pause(world)?;
                }
            }
            let decision = self
                .store
                .admit_with(&p, world.disconnected.then_some("offline"))?;
            match decision {
                Decision::Duplicate | Decision::Waiting | Decision::Review => continue,
                Decision::Conflict => {
                    batch
                        .error
                        .get_or_insert_with(|| "Данные повторной заявки отличаются".into());
                    continue;
                }
                Decision::Reserved | Decision::Canceled => {}
            }
            if let Some(reward_id) = &p.reward_id {
                world.add_reward(&p.key.operation_id, reward_id);
            }
            if decision == Decision::Canceled {
                self.confirm(world, &p.key, &mut batch)?;
                continue;
            }
            self.sync_pause(world)?;
            self.start(p, world, &mut batch)?;
        }
        batch.error.map_or(Ok(()), Err)
    }

    fn start(
        &mut self,
        mut p: Purchase,
        world: &mut World,
        batch: &mut Batch,
    ) -> Result<(), Error> {
        loop {
            // После ожидания в FIFO срок отсчитывается заново.
            let deadline = Running::deadline(self.now, p.preset);
            let invalid_deadline = deadline.is_err();
            let running = match deadline.and_then(|t| Running::arm(&self.store, world, &p, t)) {
                Ok(running) => running,
                Err(error) => {
                    if p.key.kind == Kind::Donation {
                        self.store.review_unstarted(p.preset.resource())?;
                        self.sync_pause(world)?;
                    }
                    if invalid_deadline {
                        batch.error.get_or_insert(error);
                        return Ok(());
                    }
                    return Err(error);
                }
            };
            if std::mem::take(&mut world.stop_before_apply) {
                self.running.push(running);
                return self.stop(world, batch);
            }
            if let Err(reason) = running.apply(world) {
                let Some(next) = self.finish(running, world, Some(reason), batch)? else {
                    return Ok(());
                };
                p = next;
                continue;
            }
            if let Err(error) = self.store.activate(&p.key, self.now) {
                self.finish(running, world, Some("activation_failed"), batch)?;
                return Err(error);
            }
            self.running.push(running);
            self.record(&p.key, &format!("{} started", p.preset.name()));
            return Ok(());
        }
    }

    fn stop(&mut self, world: &mut World, batch: &mut Batch) -> Result<(), Error> {
        batch.stop = true;
        let mut result = self.store.stop().and_then(|_| self.sync_pause(world));
        // Ошибки записи и подтверждения не должны мешать остальным откатам.
        if result.is_err() {
            self.closed = true;
            world.set_pause(true);
        }
        for running in std::mem::take(&mut self.running) {
            result = result.and(
                self.finish(running, world, Some("stopped"), batch)
                    .map(|_| ()),
            );
        }
        result
    }

    fn finish(
        &mut self,
        running: Running,
        world: &mut World,
        reason: Option<&str>,
        batch: &mut Batch,
    ) -> Result<Option<Purchase>, Error> {
        let (key, blocked, next) = running.finish(&mut self.store, world, self.now, reason)?;
        self.report_restore(&key, blocked);
        if key.kind == Kind::Points {
            self.confirm(world, &key, batch)?;
        }
        self.sync_pause(world)?;
        Ok(next)
    }

    fn retry_restore(&mut self, world: &mut World, resource: Resource) -> Result<(), Error> {
        if let Some((key, snapshot)) = self.store.blocked(resource)? {
            let blocked = restore(world, resource, snapshot).is_err();
            if !blocked {
                self.store.unblock(&key)?;
            }
            self.report_restore(&key, blocked);
            self.sync_pause(world)?;
        }
        Ok(())
    }

    fn report_restore(&mut self, key: &Key, blocked: bool) {
        if blocked {
            self.record(key, "blocked: не удалось восстановить ресурс");
        } else {
            self.record(key, "restored");
        }
    }

    fn sync_pause(&mut self, world: &mut World) -> Result<(), Error> {
        if self.closed || world.disconnected {
            return Ok(());
        }
        let current = world.group_pause();
        if current.is_none() {
            self.require_check(world, "Исходная пауза группы неизвестна")?;
        }
        if let Some(paused) = self.store.sync_pause(current)? {
            world.set_pause(paused);
        }
        Ok(())
    }

    fn require_check(&mut self, world: &World, error: impl std::fmt::Display) -> Result<(), Error> {
        self.store.require_check(world.group_pause())?;
        self.log.push(format!("{error}: нужна ручная сверка"));
        Ok(())
    }

    fn reconcile(&mut self, world: &mut World) -> Result<Option<Error>, Error> {
        let error = match platform::reconcile(&mut self.store, world) {
            Ok(()) => None,
            Err(error) if error.is::<rusqlite::Error>() => return Err(error),
            Err(error) => {
                self.require_check(world, &error)?;
                Some(error)
            }
        };
        self.sync_pause(world)?;
        Ok(error)
    }

    fn record(&mut self, key: &Key, result: &str) {
        self.log.push(format!(
            "{}s {}:{} {result}",
            self.now.as_secs(),
            key.kind.name(),
            key.operation_id
        ));
    }

    fn confirm(&mut self, world: &mut World, key: &Key, batch: &mut Batch) -> Result<(), Error> {
        match platform::deliver(&self.store, world, key) {
            Ok(Some(status)) => self.record(key, &format!("{status} confirmed")),
            Ok(None) => self.record(key, "нет связи, ожидается сверка"),
            Err(error) => {
                self.require_check(world, &error)?;
                self.sync_pause(world)?;
                batch.error.get_or_insert(error);
            }
        }
        Ok(())
    }

    pub fn shutdown(&mut self, _: &mut World) -> Result<(), Error> {
        self.store.require_idle(false)?;
        self.closed = true;
        Ok(())
    }
}
