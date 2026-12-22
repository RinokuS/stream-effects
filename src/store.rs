use crate::streamerbot::Config;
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
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Screen => "screen",
            Self::Mouse => "mouse",
        }
    }
}

pub(crate) fn changed_one(count: usize) -> Result<(), Error> {
    if count != 1 {
        return Err(rusqlite::Error::StatementChangedRows(count).into());
    }
    Ok(())
}

pub(crate) fn require_finished(conn: &Connection) -> Result<(), Error> {
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operations WHERE phase != 'done')",
        [],
        |r| r.get(0),
    )?;
    if pending {
        return Err("Не завершено восстановление ресурсов".into());
    }
    Ok(())
}

fn require_no_unstarted(conn: &Connection, resource: Option<Resource>) -> Result<(), Error> {
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operations WHERE phase IN ('waiting', 'reserved')
         AND (?1 IS NULL OR resource = ?1))",
        [resource.map(Resource::name)],
        |r| r.get(0),
    )?;
    if pending {
        return Err("Не удалось обработать очередь покупок".into());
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
    pub(crate) conn: Connection,
    _lock: fs::File,
}

pub(crate) struct Operation {
    pub seq: i64,
    pub desired: Option<String>,
    pub observed: Option<String>,
    pub manually_resolved: bool,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self, Error> {
        let store = Self::open_for_recovery(dir)?;
        store.conn.query_row(
            "SELECT clean_exit FROM session WHERE id = 1",
            [],
            |_| Ok(()),
        )?;
        Ok(store)
    }

    // Engine проверяет session в begin_session после возврата читаемых снимков.
    pub(crate) fn open_for_recovery(dir: &Path) -> Result<Self, Error> {
        Self::open_db(dir, None)
    }

    pub(crate) fn open_db(dir: &Path, binding: Option<&Config>) -> Result<Self, Error> {
        fs::create_dir_all(dir)?;
        let lock_path = dir.join("instance.lock");
        let (lock, new_instance) = match fs::File::create_new(&lock_path) {
            Ok(file) => (file, true),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (
                fs::File::options().read(true).write(true).open(lock_path)?,
                false,
            ),
            Err(error) => return Err(error.into()),
        };
        lock.try_lock()?;
        let path = dir.join("state.sqlite3");
        let existing = path.try_exists()?;
        if !existing && !new_instance {
            return Err("Утрачена история state.sqlite3: требуется вмешательство оператора".into());
        }
        let mut store = Self {
            conn: Connection::open(path)?,
            _lock: lock,
        };
        let tx = store.conn.transaction()?;
        if existing {
            tx.prepare("SELECT seq FROM operations")?;
        } else {
            tx.execute_batch(include_str!("schema.sql"))?;
            if let Some(c) = binding {
                tx.execute_batch(include_str!("streamerbot.sql"))?;
                changed_one(tx.execute(
                    "INSERT INTO binding (id, broadcaster, reward, reward_group, preset)
                     VALUES (1, ?1, ?2, ?3, ?4)",
                    params![c.broadcaster_id, c.reward_id, c.group, c.preset.name()],
                )?)?;
            }
        }
        tx.commit()?;
        Ok(store)
    }

    pub(crate) fn verify_binding(&self, c: &Config) -> Result<(), Error> {
        self.conn
            .query_row(
                "SELECT id FROM binding WHERE id = 1 AND broadcaster = ?1 AND reward = ?2
             AND reward_group = ?3 AND preset = ?4
             AND NOT EXISTS (SELECT 1 FROM operations WHERE source != 'twitch'
               OR kind != 'points' OR reward_id IS NOT ?2 OR preset != ?4)",
                params![c.broadcaster_id, c.reward_id, c.group, c.preset.name()],
                |_| Ok(()),
            )
            .map_err(|_| "Проверьте привязку и историю обработки".into())
    }

    pub(crate) fn pause(&self) -> Result<(String, Option<String>), Error> {
        Ok(self.conn.query_row(
            "SELECT pause_phase,owner FROM binding WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub(crate) fn next_review(&self) -> Result<i64, Error> {
        Ok(self.conn.query_row(
            "UPDATE binding SET review=review+1 WHERE id=1 RETURNING review",
            [],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn resolve(&self, seq: i64, target: &str) -> Result<bool, Error> {
        Ok(self.conn.execute(
            "UPDATE operations SET manual_result=?2
            WHERE seq=?1 AND desired=?2 AND manual_result IS NULL
            AND (observed IS NULL OR observed='UNFULFILLED')",
            params![seq, target],
        )? == 1)
    }

    pub(crate) fn conflict(&self) -> Result<bool, Error> {
        Ok(self.conn.query_row(
            "SELECT conflict OR EXISTS(SELECT 1 FROM operations
            WHERE observed IN ('CANCELED','FULFILLED') AND desired IS NOT observed)
            FROM binding WHERE id=1",
            [],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn flag_conflict(&self) -> Result<(), Error> {
        changed_one(
            self.conn
                .execute("UPDATE binding SET conflict=1 WHERE id=1", [])?,
        )
    }

    pub(crate) fn save_pause(
        &self,
        phase: &str,
        original: Option<bool>,
        owner: Option<&str>,
    ) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE binding SET pause_phase = ?1, owner = ?3,
             original_pause = CASE WHEN ?1 = 'uncertain' AND pause_phase != 'none'
               THEN original_pause ELSE ?2 END WHERE id = 1",
            params![phase, original, owner],
        )?)
    }

    pub(crate) fn result(&self, key: &Key) -> Result<Option<Operation>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT seq, desired, observed, manual_result IS NOT NULL FROM operations
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2",
                params![key.source, key.operation_id],
                |r| {
                    Ok(Operation {
                        seq: r.get(0)?,
                        desired: r.get(1)?,
                        observed: r.get(2)?,
                        manually_resolved: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn admit(&mut self, p: &Purchase) -> Result<Decision, Error> {
        self.admit_with(p, None)
    }

    pub(crate) fn admit_with(
        &mut self,
        p: &Purchase,
        points_closed: Option<&str>,
    ) -> Result<Decision, Error> {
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
                "SELECT CASE WHEN ?3='missed' THEN 'missed' WHEN stopped THEN 'stopped'
                 WHEN ?2 = 'points' AND ?3 IS NOT NULL THEN ?3
                 WHEN ?2 = 'points' AND manual_check THEN 'manual_check'
                 WHEN EXISTS(SELECT 1 FROM operations
                   WHERE resource = ?1 AND phase = 'blocked') THEN 'blocked'
                 WHEN EXISTS(SELECT 1 FROM operations
                   WHERE phase IN ('reserved', 'armed', 'active', 'blocked')
                   AND (?2 = 'points' OR resource = ?1)) THEN 'busy' END
                 FROM session WHERE id = 1",
                params![resource, kind, points_closed],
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

    pub(crate) fn begin_session(&mut self, points_only: bool) -> Result<(), Error> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if points_only != tx.table_exists(None, "binding")? {
            return Err("Не совпадает схема истории".into());
        }
        let uncertain = if points_only {
            // Старая CHECK на pause_phase требует перестроить только binding.
            if !tx.column_exists(None, "binding", "review")? {
                tx.execute_batch("ALTER TABLE binding RENAME TO previous_binding")?;
                tx.execute_batch(include_str!("streamerbot.sql"))?;
                tx.execute_batch("INSERT INTO binding(id,broadcaster,reward,reward_group,preset,original_pause,pause_phase,owner)
                     SELECT id,broadcaster,reward,reward_group,preset,original_pause,pause_phase,owner FROM previous_binding;
                     DROP TABLE previous_binding;")?;
            }
            tx.prepare("SELECT manual_result FROM operations")?;
            changed_one(tx.execute(
                "UPDATE binding SET owner = NULL,
                 pause_phase = CASE WHEN pause_phase = 'none' THEN 'none' ELSE 'uncertain' END
                 WHERE id = 1",
                [],
            )?)?;
            tx.query_row(
                "SELECT pause_phase='uncertain' FROM binding WHERE id=1",
                [],
                |row| row.get::<_, bool>(0),
            )?
        } else {
            false
        };
        if !tx.column_exists(None, "session", "payment_check")? {
            tx.execute_batch(
                "ALTER TABLE session ADD COLUMN payment_check INTEGER NOT NULL
                 DEFAULT 0 CHECK (payment_check IN (0, 1))",
            )?;
        }
        let interrupted: bool = tx.query_row(
            "SELECT clean_exit IS NOT 1 OR EXISTS(SELECT 1 FROM operations WHERE phase != 'done')
             FROM session WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        // После аварии нельзя отличить полный отказ обоих хранилищ от обычного сбоя.
        changed_one(tx.execute(
            "UPDATE session SET stopped = stopped OR ?1, manual_check = manual_check OR ?1 OR ?2,
             payment_check = payment_check OR ?3, clean_exit = 0 WHERE id = 1",
            [interrupted, uncertain, interrupted && !points_only],
        )?)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn end_session(&mut self) -> Result<(), Error> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_finished(&tx)?;
        changed_one(tx.execute("UPDATE session SET clean_exit = 1 WHERE id = 1", [])?)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn manual_check(&self) -> Result<bool, Error> {
        Ok(self
            .conn
            .query_row("SELECT manual_check FROM session WHERE id = 1", [], |r| {
                r.get(0)
            })?)
    }

    pub(crate) fn payment_check(&self) -> Result<bool, Error> {
        Ok(self
            .conn
            .query_row("SELECT payment_check FROM session WHERE id = 1", [], |r| {
                r.get(0)
            })?)
    }

    pub(crate) fn require_payment_check(&self) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE session SET stopped = 1, manual_check = 1, payment_check = 1 WHERE id = 1",
            [],
        )?)
    }

    pub(crate) fn stopped(&self) -> Result<bool, Error> {
        Ok(self
            .conn
            .query_row("SELECT stopped FROM session WHERE id = 1", [], |r| r.get(0))?)
    }

    pub(crate) fn stop(&mut self) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        changed_one(tx.execute("UPDATE session SET stopped = 1 WHERE id = 1", [])?)?;
        tx.execute(
            "UPDATE operations SET phase = 'done', review = 1, reason = 'stopped'
             WHERE phase = 'waiting' AND kind = 'donation'",
            [],
        )?;
        require_no_unstarted(&tx, None)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn resume(&self) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE session SET stopped = payment_check WHERE id = 1",
            [],
        )?)
    }

    pub(crate) fn require_check(&self, current: Option<bool>) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE session SET manual_check = 1,
             original_pause = CASE WHEN manual_check OR own_pause THEN original_pause ELSE ?1 END
             WHERE id = 1",
            [current],
        )?)
    }

    pub(crate) fn complete_check(&self) -> Result<(), Error> {
        changed_one(self.conn.execute(
            "UPDATE session SET manual_check = 0, payment_check = 0 WHERE id = 1",
            [],
        )?)
    }

    pub(crate) fn sync_pause(&self, current: Option<bool>) -> Result<Option<bool>, Error> {
        let (required, owned): (bool, bool) = self.conn.query_row(
            "SELECT stopped OR manual_check OR EXISTS(SELECT 1 FROM operations
               WHERE phase IN ('reserved', 'armed', 'active', 'blocked')),
               own_pause AND original_pause IS 0 FROM session WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if required {
            if !owned {
                changed_one(self.conn.execute(
                    "UPDATE session SET original_pause =
                       CASE WHEN manual_check AND ?1 IS NOT 0 THEN original_pause ELSE ?1 END,
                     own_pause = ?1 IS 0 WHERE id = 1",
                    [current],
                )?)?;
            }
            return Ok(Some(true));
        }
        if owned && current.is_some() {
            changed_one(
                self.conn
                    .execute("UPDATE session SET own_pause = 0 WHERE id = 1", [])?,
            )?;
            return Ok(Some(false));
        }
        Ok(None)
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

    pub(crate) fn fail_start(&mut self, resource: Resource) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE operations SET phase = 'done', reason = 'start_failed',
             review = CASE WHEN kind = 'donation' THEN 1 END,
             desired = CASE WHEN kind = 'points' THEN 'CANCELED' END
             WHERE phase IN ('reserved', 'waiting') AND resource = ?1",
            [resource.name()],
        )?;
        require_no_unstarted(&tx, Some(resource))?;
        tx.commit()?;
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
             ended_ms = ?4, elapsed_ms = CASE WHEN ?5 = 'done' THEN ?4 - started_ms END
             WHERE source = ?1 AND kind = ?2 AND operation_id = ?3
             AND (phase = 'active' OR (phase IN ('armed','reserved') AND ?6 IS NOT NULL))",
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
        if next.is_none() {
            require_no_unstarted(&tx, Some(resource))?;
        }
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

    pub(crate) fn unconfirmed(&self) -> Result<Vec<Key>, Error> {
        let mut stmt = self
            .conn
            .prepare(if self.conn.table_exists(None, "binding")? {
                "SELECT source, operation_id FROM operations WHERE kind='points'
             AND desired IS NOT NULL AND desired IS NOT observed
             AND (manual_result IS NULL OR observed IN ('CANCELED','FULFILLED')) ORDER BY seq"
            } else {
                "SELECT source, operation_id FROM operations WHERE kind = 'points'
             AND desired IS NOT NULL AND desired IS NOT observed ORDER BY seq"
            })?;
        let keys = stmt.query_map([], |r| {
            Ok(Key {
                source: r.get(0)?,
                kind: Kind::Points,
                operation_id: r.get(1)?,
            })
        })?;
        Ok(keys.collect::<Result<_, _>>()?)
    }

    pub(crate) fn desired(&self, key: &Key) -> Result<(String, String), Error> {
        Ok(self.conn.query_row(
            "SELECT reward_id, desired FROM operations
             WHERE source = ?1 AND kind = 'points' AND operation_id = ?2",
            params![key.source, key.operation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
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
