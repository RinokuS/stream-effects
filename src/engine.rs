use crate::executor::{Running, restore};
use crate::{
    Decision, Error, Event, Key, Kind, Purchase, Resource, Review, Store, World, journal,
    normalize, platform, recovery,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Batch {
    stop: bool,
    error: Option<Error>,
    processed: usize,
}

enum Session {
    Open,
    StorageFailure,
    Closed,
}

pub struct Engine {
    store: Store,
    now: Duration,
    running: Vec<Running>,
    dir: PathBuf,
    session: Session,
    pub log: Vec<String>,
}

impl Engine {
    pub fn open(dir: &Path, world: &mut World) -> Result<Self, Error> {
        let mut store = Store::open(dir)?;
        recovery::recover(&mut store, world)?;
        let mut engine = Self {
            store,
            now: Duration::ZERO,
            running: Vec::new(),
            dir: dir.into(),
            session: Session::Open,
            log: Vec::new(),
        };
        for resource in [Resource::Screen, Resource::Mouse] {
            if let Some((key, _)) = engine.store.blocked(resource)? {
                engine.report_restore(&key, true);
            }
        }
        engine.import_payments()?;
        if engine.store.payment_check()? {
            engine
                .log
                .push("Возможен пропуск платежей: нужна ручная сверка до Resume".into());
        }
        engine.reconcile(world)?;
        Ok(engine)
    }

    fn import_payments(&mut self) -> Result<Option<Error>, Error> {
        match journal::import(&self.dir, &mut self.store) {
            Ok(()) => Ok(None),
            Err(error) if error.is::<rusqlite::Error>() => Err(error),
            Err(error) => {
                self.store.require_payment_check()?;
                self.log.push(format!("Ошибка резервного журнала: {error}"));
                Ok(Some(error))
            }
        }
    }

    pub fn stopped(&self) -> Result<bool, Error> {
        Ok(matches!(self.session, Session::StorageFailure) || self.store.stopped()?)
    }

    pub fn manual_check(&self) -> Result<bool, Error> {
        Ok(matches!(self.session, Session::StorageFailure) || self.store.manual_check()?)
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
        if matches!(self.session, Session::Closed) {
            return Err("Сеанс завершён".into());
        }
        if t < self.now {
            return Err("Нельзя перемещать время назад".into());
        }
        let mut batch = Batch {
            stop: events.iter().any(|e| matches!(e, Event::Stop)),
            error: None,
            processed: 0,
        };
        let result = if matches!(self.session, Session::StorageFailure) {
            Err("Хранилище недоступно до перезапуска".into())
        } else {
            self.process(t, events, world, &mut batch)
        };
        if let Err(error) = result {
            self.now = t;
            self.storage_failure(world, &error);
            self.backup(&events[batch.processed..])?;
            return Err(error);
        }
        batch.error.map_or(Ok(()), Err)
    }

    fn storage_failure(&mut self, world: &mut World, error: &Error) {
        self.session = Session::StorageFailure;
        world.set_pause(true);
        for running in std::mem::take(&mut self.running) {
            let (key, _, blocked) = running.rollback(world);
            self.report_restore(&key, blocked);
        }
        self.log.push(format!("Приём закрыт: {error}"));
    }

    fn backup(&mut self, events: &[Event]) -> Result<(), Error> {
        let mut failed = false;
        for event in events {
            let Event::Purchase(raw) = event else {
                continue;
            };
            let Ok(Some(p)) = normalize(raw.clone()) else {
                continue;
            };
            if p.key.kind == Kind::Donation {
                let entry = journal::Backup::new(p, self.now.as_millis());
                failed |= journal::append(&self.dir, &entry).is_err();
            }
        }
        if failed {
            let warning = "Отказ БД и резерва: возможен пропуск платежей, нужна ручная сверка";
            self.log.push(warning.into());
            return Err(warning.into());
        }
        Ok(())
    }

    fn process(
        &mut self,
        t: Duration,
        events: &[Event],
        world: &mut World,
        batch: &mut Batch,
    ) -> Result<(), Error> {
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
            if let Some(p) = self.finish(running, world, None, batch)? {
                self.start(p, world, batch)?;
            }
        }
        self.now = t;
        if batch.stop {
            self.stop(world, batch)?;
        }
        for (index, event) in events.iter().enumerate() {
            batch.processed = index;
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
                    if self.store.payment_check()?
                        && let Some(error) = self.import_payments()?
                    {
                        batch.error.get_or_insert(error);
                        continue;
                    }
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
            batch.processed += 1;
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
                self.confirm(world, &p.key, batch)?;
                continue;
            }
            self.sync_pause(world)?;
            self.start(p, world, batch)?;
        }
        Ok(())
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
                    }
                    if invalid_deadline {
                        self.sync_pause(world)?;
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
        self.store.stop()?;
        self.sync_pause(world)?;
        while let Some(running) = self.running.pop() {
            self.finish(running, world, Some("stopped"), batch)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        running: Running,
        world: &mut World,
        reason: Option<&str>,
        batch: &mut Batch,
    ) -> Result<Option<Purchase>, Error> {
        let (key, resource, blocked) = running.rollback(world);
        self.report_restore(&key, blocked);
        let next = self
            .store
            .finish(&key, resource, self.now, reason, blocked)?;
        if key.kind == Kind::Points {
            self.confirm(world, &key, batch)?;
        }
        if reason != Some("activation_failed") {
            self.sync_pause(world)?;
        }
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
        if world.disconnected {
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
        let mut confirmed = Vec::new();
        let result = platform::reconcile(&mut self.store, world, &mut confirmed);
        for (key, status) in confirmed {
            self.record_confirmation(&key, &status);
        }
        let error = match result {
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
        self.log
            .push(format!("{}s {key} {result}", self.now.as_secs()));
    }

    fn record_confirmation(&mut self, key: &Key, status: &str) {
        self.record(key, &format!("{status} confirmed"));
    }

    fn confirm(&mut self, world: &mut World, key: &Key, batch: &mut Batch) -> Result<(), Error> {
        match platform::deliver(&self.store, world, key) {
            Ok(Some(status)) => self.record_confirmation(key, &status),
            Ok(None) => self.record(key, "нет связи, ожидается сверка"),
            Err(error) if error.is::<rusqlite::Error>() => return Err(error),
            Err(error) => {
                self.require_check(world, &error)?;
                self.sync_pause(world)?;
                batch.error.get_or_insert(error);
            }
        }
        Ok(())
    }

    pub fn shutdown(&mut self, world: &mut World) -> Result<(), Error> {
        if !matches!(self.session, Session::Open) {
            return Err("Сеанс закрыт или хранилище недоступно".into());
        }
        if let Err(error) = self.store.end_session() {
            if error.is::<rusqlite::Error>() {
                self.storage_failure(world, &error);
            }
            return Err(error);
        }
        self.session = Session::Closed;
        Ok(())
    }
}
