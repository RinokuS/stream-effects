use crate::{Decision, Error, Key, Kind, Preset, Purchase, Resource, Review};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::fs;
use std::path::Path;
use std::time::Duration;

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Points => "points",
            Self::Donation => "donation",
        }
    }
}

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

fn donation_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<Key> {
    Ok(Key {
        source: row.get(0)?,
        kind: Kind::Donation,
        operation_id: row.get(1)?,
    })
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
        let kind = p.key.kind.name();
        let resource = p.preset.resource().name();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let same = tx
            .query_row(
                "SELECT reward_id IS ?4 AND preset = ?5 FROM operations
                 WHERE source = ?1 AND kind = ?2 AND operation_id = ?3",
                params![
                    p.key.source,
                    kind,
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
                   WHERE resource = ?1 AND phase = 'blocked') THEN 'blocked'
                 WHEN EXISTS(SELECT 1 FROM operations
                   WHERE phase IN ('reserved', 'armed', 'active', 'blocked')
                   AND (?2 = 'points' OR resource = ?1)) THEN 'busy' END
                 FROM session WHERE id = 1",
                [resource, kind],
                |r| r.get(0),
            )?;
            let (decision, phase) = match (p.key.kind, reason.as_deref()) {
                (_, None) => (Decision::Reserved, "reserved"),
                (Kind::Points, _) => (Decision::Canceled, "done"),
                (Kind::Donation, Some("busy")) => (Decision::Waiting, "waiting"),
                (Kind::Donation, _) => (Decision::Review, "done"),
            };
            changed_one(tx.execute(
                "INSERT INTO operations
                 (source, kind, operation_id, reward_id, preset, resource, phase, reason, desired, review)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    p.key.source,
                    kind,
                    p.key.operation_id,
                    p.reward_id,
                    p.preset.name(),
                    resource,
                    phase,
                    reason,
                    (decision == Decision::Canceled).then_some("CANCELED"),
                    (decision == Decision::Review).then_some(true),
                ],
            )?)?;
            decision
        };
        tx.commit()?;
        Ok(decision)
    }

    pub(crate) fn reviews(&self) -> Result<Vec<Review>, Error> {
        let mut stmt = self.conn.prepare(
            "SELECT source, operation_id, preset, reason, elapsed_ms FROM operations
             WHERE kind = 'donation' AND review = 1 ORDER BY seq",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Review {
                key: donation_key(r)?,
                preset: r.get(2)?,
                reason: r.get(3)?,
                elapsed_ms: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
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

    pub(crate) fn pause(&mut self, original: bool, stop: bool) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        changed_one(tx.execute(
            "UPDATE session SET stopped = stopped OR ?2,
             original_pause = ?1 AND NOT own_pause, own_pause = own_pause OR NOT ?1
             WHERE id = 1",
            [original, stop],
        )?)?;
        if stop {
            tx.execute(
                "UPDATE operations SET phase = 'done', review = 1, reason = 'stopped'
                 WHERE phase = 'waiting' AND kind = 'donation'",
                [],
            )?;
        }
        tx.commit()?;
        Ok(())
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
            "UPDATE operations SET phase = 'armed', snapshot = ?4
             WHERE source = ?1 AND kind = ?2 AND operation_id = ?3 AND phase = 'reserved'",
            params![key.source, key.kind.name(), key.operation_id, snapshot],
        )?)
    }

    pub(crate) fn activate(&self, key: &Key, now: Duration) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE operations SET phase = 'active', started_ms = ?4
             WHERE source = ?1 AND kind = ?2 AND operation_id = ?3 AND phase = 'armed'",
            params![
                key.source,
                key.kind.name(),
                key.operation_id,
                i64::try_from(now.as_millis())?
            ],
        )?)
    }

    pub(crate) fn review_unstarted(&self, resource: Resource) -> Result<(), Error> {
        self.conn.execute(
            "UPDATE operations SET phase = 'done', review = 1, reason = 'start_failed'
             WHERE phase IN ('reserved', 'waiting') AND kind = 'donation' AND resource = ?1",
            [resource.name()],
        )?;
        Ok(())
    }

    pub(crate) fn finish(
        &mut self,
        key: &Key,
        resource: Resource,
        now: Duration,
        reason: Option<&str>,
        blocked: bool,
    ) -> Result<Option<Purchase>, Error> {
        let tx = self.conn.transaction()?;
        let reason = reason.or(blocked.then_some("restore_failed"));
        changed_one(tx.execute(
            "UPDATE operations SET phase = ?5, reason = ?6,
             desired = CASE WHEN kind = 'donation' THEN NULL
                       WHEN ?6 IS NULL THEN 'FULFILLED' ELSE 'CANCELED' END,
             review = CASE WHEN kind = 'donation' THEN ?6 IS NOT NULL END,
             ended_ms = ?4, elapsed_ms = ?4 - started_ms
             WHERE source = ?1 AND kind = ?2 AND operation_id = ?3
             AND (phase = 'active' OR (phase = 'armed' AND ?6 IS NOT NULL))",
            params![
                key.source,
                key.kind.name(),
                key.operation_id,
                i64::try_from(now.as_millis())?,
                if blocked { "blocked" } else { "done" },
                reason,
            ],
        )?)?;
        let next = if blocked || reason == Some("activation_failed") {
            let cause = if blocked {
                "blocked"
            } else {
                "activation_failed"
            };
            tx.execute(
                "UPDATE operations SET phase = 'done', review = 1, reason = ?2
                 WHERE phase = 'waiting' AND kind = 'donation' AND resource = ?1",
                [resource.name(), cause],
            )?;
            None
        } else if reason == Some("stopped") {
            None
        } else {
            tx.query_row(
                "UPDATE operations SET phase = 'reserved', reason = NULL
                 WHERE seq = (SELECT min(seq) FROM operations
                   WHERE phase = 'waiting' AND kind = 'donation' AND resource = ?1)
                 RETURNING source, operation_id, preset",
                [resource.name()],
                |r| {
                    Ok(Purchase {
                        key: donation_key(r)?,
                        reward_id: None,
                        preset: match r.get::<_, String>(2)?.as_str() {
                            "blur" => Preset::Blur,
                            "sensitivity" => Preset::Sensitivity,
                            _ => return Err(rusqlite::Error::InvalidQuery),
                        },
                    })
                },
            )
            .optional()?
        };
        tx.commit()?;
        Ok(next)
    }

    pub(crate) fn blocked(&self, resource: Resource) -> Result<Option<(Key, i32)>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT source, operation_id, snapshot, kind = 'points' FROM operations
                 WHERE phase = 'blocked' AND resource = ?1",
                [resource.name()],
                |r| {
                    Ok((
                        Key {
                            source: r.get(0)?,
                            kind: if r.get(3)? {
                                Kind::Points
                            } else {
                                Kind::Donation
                            },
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
             WHERE source = ?1 AND kind = ?2 AND operation_id = ?3 AND phase = 'blocked'",
            params![key.source, key.kind.name(), key.operation_id],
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
