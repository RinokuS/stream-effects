use crate::{Error, Kind, Purchase, RawPurchase, Store, normalize, store::changed_one};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;

const FILE: &str = "payments.jsonl";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Backup {
    source: String,
    operation_id: String,
    preset: String,
    received_ms: u128,
    reason: String,
}

impl Backup {
    pub fn new(p: Purchase, received_ms: u128) -> Self {
        Self {
            source: p.key.source,
            operation_id: p.key.operation_id,
            preset: p.preset.name().into(),
            received_ms,
            reason: "db_error".into(),
        }
    }

    fn parse(line: &[u8]) -> Option<(Purchase, String)> {
        if !line.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        let entry: Self = serde_json::from_slice(line.strip_suffix(b"\n")?).ok()?;
        if entry.reason.trim().is_empty() {
            return None;
        }
        let p = normalize(RawPurchase {
            source: entry.source,
            kind: Kind::Donation,
            operation_id: entry.operation_id,
            preset: Some(entry.preset),
            reward_id: None,
            text: String::new(),
            transport_id: String::new(),
        })
        .ok()??;
        Some((p, entry.reason))
    }
}

pub(crate) fn append(dir: &Path, entry: &Backup) -> Result<(), Error> {
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let mut file = fs::File::options()
        .create(true)
        .read(true)
        .append(true)
        .open(dir.join(FILE))?;
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            // Отделить оборванный хвост и оставить признак повреждения для сверки.
            file.write_all(b"\n\n")?;
        }
    }
    file.write_all(&line)?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn import(dir: &Path, store: &mut Store) -> Result<(), Error> {
    let path = dir.join(FILE);
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let mut damaged = false;
    let tx = store.conn.transaction()?;
    for line in data.split_inclusive(|&byte| byte == b'\n') {
        let Some((p, reason)) = Backup::parse(line) else {
            damaged = true;
            continue;
        };
        let known = tx
            .query_row(
                "SELECT preset = ?3 FROM operations
                 WHERE kind = 'donation' AND source = ?1 AND operation_id = ?2",
                params![p.key.source, p.key.operation_id, p.preset.name()],
                |r| r.get::<_, bool>(0),
            )
            .optional()?;
        if let Some(same) = known {
            damaged |= !same;
            continue;
        }
        changed_one(tx.execute(
            "INSERT INTO operations
             (source, kind, operation_id, preset, resource, phase, review, reason)
             VALUES (?1, 'donation', ?2, ?3, ?4, 'done', 1, ?5)",
            params![
                p.key.source,
                p.key.operation_id,
                p.preset.name(),
                p.preset.resource().name(),
                reason
            ],
        )?)?;
    }
    tx.commit()?;
    if damaged {
        return Err("Повреждение или конфликт записей в payments.jsonl".into());
    }
    fs::remove_file(path)?;
    Ok(())
}
