use crate::{Decision, Error, Key, Kind, Preset, Purchase, Resource};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::fs;
use std::path::Path;
use std::time::Duration;

impl Preset {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Blur => "blur",
            Self::Sensitivity => "sensitivity",
        }
    }
}

impl Resource {
    fn name(self) -> &'static str {
        match self {
            Self::Screen => "screen",
            Self::Mouse => "mouse",
        }
    }
}

fn changed_one(count: usize) -> Result<(), Error> {
    if count != 1 {
        return Err("Неожиданное состояние операции".into());
    }
    Ok(())
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self, Error> {
        fs::create_dir_all(dir)?;
        let path = dir.join("state.sqlite3");
        let existing = path.try_exists()?;
        let mut store = Self {
            conn: Connection::open(path)?,
        };
        let tx = store.conn.transaction()?;
        if existing {
            // Потеря истории или сеанса не должна выглядеть как первый запуск.
            tx.prepare("SELECT seq FROM operations")?;
            tx.query_row(
                "SELECT clean_exit FROM session WHERE id = 1",
                [],
                |_| Ok(()),
            )?;
        } else {
            tx.execute_batch(include_str!("schema.sql"))?;
        }
        tx.commit()?;
        Ok(store)
    }

    pub fn admit(&mut self, p: &Purchase) -> Result<Decision, Error> {
        if p.key.kind != Kind::Points {
            return Err("Донаты пока не поддерживаются".into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let same = tx
            .query_row(
                "SELECT reward_id IS ?3 AND preset = ?4 FROM operations
                 WHERE source = ?1 AND kind = 'points' AND operation_id = ?2",
                params![
                    p.key.source,
                    p.key.operation_id,
                    p.reward_id,
                    p.preset.name()
                ],
                |r| r.get::<_, bool>(0),
            )
            .optional()?;
        let decision = if let Some(same) = same {
            if same {
                Decision::Duplicate
            } else {
                Decision::Conflict
            }
        } else {
            let reason: Option<String> = tx.query_row(
                "SELECT CASE WHEN stopped THEN 'stopped'
                 WHEN EXISTS(SELECT 1 FROM operations
                   WHERE phase IN ('reserved', 'armed', 'active', 'blocked')) THEN 'busy' END
                 FROM session WHERE id = 1",
                [],
                |r| r.get(0),
            )?;
            let (decision, phase, desired) = if reason.is_some() {
                (Decision::Canceled, "done", Some("CANCELED"))
            } else {
                (Decision::Reserved, "reserved", None)
            };
            changed_one(tx.execute(
                "INSERT INTO operations
                 (source, kind, operation_id, reward_id, preset, resource, phase, reason, desired)
                 VALUES (?1, 'points', ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    p.key.source,
                    p.key.operation_id,
                    p.reward_id,
                    p.preset.name(),
                    p.preset.resource().name(),
                    phase,
                    reason,
                    desired
                ],
            )?)?;
            decision
        };
        tx.commit()?;
        Ok(decision)
    }

    pub(crate) fn require_idle(&self) -> Result<(), Error> {
        let ready: bool = self.conn.query_row(
            "SELECT clean_exit AND NOT manual_check AND (stopped OR NOT own_pause)
             AND NOT EXISTS(SELECT 1 FROM operations WHERE phase != 'done' OR desired IS NOT observed)
             FROM session WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        if !ready {
            return Err("Нужна проверка оператора: сеанс не завершён или приём закрыт".into());
        }
        Ok(())
    }

    pub(crate) fn stopped(&self) -> Result<bool, Error> {
        Ok(self
            .conn
            .query_row("SELECT stopped FROM session WHERE id = 1", [], |r| r.get(0))?)
    }

    pub(crate) fn pause(&self, original: bool, stop: bool) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE session SET stopped = stopped OR ?2,
             original_pause = ?1 AND NOT own_pause, own_pause = own_pause OR NOT ?1
             WHERE id = 1",
            [original, stop],
        )?)
    }

    pub(crate) fn resume(&self) -> Result<(), Error> {
        changed_one(
            self.conn
                .execute("UPDATE session SET stopped = 0 WHERE id = 1", [])?,
        )
    }

    pub(crate) fn release_pause(&self) -> Result<bool, Error> {
        Ok(self.conn.execute(
            "UPDATE session SET own_pause = 0 WHERE id = 1 AND own_pause = 1 AND NOT stopped
             AND NOT EXISTS(SELECT 1 FROM operations
               WHERE phase IN ('reserved', 'armed', 'active', 'blocked'))",
            [],
        )? == 1)
    }

    pub(crate) fn arm(&self, key: &Key, snapshot: i32) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE operations SET phase = 'armed', snapshot = ?3
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2 AND phase = 'reserved'",
            params![key.source, key.operation_id, snapshot],
        )?)
    }

    pub(crate) fn activate(&self, key: &Key, now: Duration) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE operations SET phase = 'active', started_ms = ?3
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2 AND phase = 'armed'",
            params![
                key.source,
                key.operation_id,
                i64::try_from(now.as_millis())?
            ],
        )?)
    }

    pub(crate) fn finish(
        &self,
        key: &Key,
        now: Duration,
        reason: Option<&str>,
        blocked: bool,
    ) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE operations SET phase = ?4, reason = ?5,
             desired = CASE WHEN ?5 IS NULL THEN 'FULFILLED' ELSE 'CANCELED' END,
             ended_ms = ?3, elapsed_ms = ?3 - started_ms
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2
             AND (phase = 'active' OR (phase = 'armed' AND ?5 IS NOT NULL))",
            params![
                key.source,
                key.operation_id,
                i64::try_from(now.as_millis())?,
                if blocked { "blocked" } else { "done" },
                reason.or(blocked.then_some("restore_failed")),
            ],
        )?)
    }

    pub(crate) fn blocked(&self, resource: Resource) -> Result<Option<(Key, i32)>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT source, operation_id, snapshot FROM operations
                 WHERE phase = 'blocked' AND kind = 'points' AND resource = ?1",
                [resource.name()],
                |r| {
                    Ok((
                        Key {
                            source: r.get(0)?,
                            kind: Kind::Points,
                            operation_id: r.get(1)?,
                        },
                        r.get(2)?,
                    ))
                },
            )
            .optional()?)
    }

    pub(crate) fn unblock(&self, key: &Key) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE operations SET phase = 'done'
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2 AND phase = 'blocked'",
            params![key.source, key.operation_id],
        )?)
    }

    pub(crate) fn desired(&self, key: &Key) -> Result<String, Error> {
        Ok(self.conn.query_row(
            "SELECT desired FROM operations
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2",
            params![key.source, key.operation_id],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn observe(&self, key: &Key, status: &str) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE operations SET observed = ?3
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2",
            params![key.source, key.operation_id, status],
        )?)
    }
}
