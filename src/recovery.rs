use crate::{Error, Resource, Store, World, executor::restore, store::changed_one};

pub(crate) fn recover(store: &mut Store, world: &mut World) -> Result<(), Error> {
    let snapshots = store
        .conn
        .prepare(
            "SELECT seq, resource = 'mouse', snapshot FROM operations
             WHERE phase IN ('armed', 'active', 'blocked')",
        )?
        .query_map([], |row| {
            let resource = if row.get(1)? {
                Resource::Mouse
            } else {
                Resource::Screen
            };
            Ok((row.get::<_, i64>(0)?, resource, row.get::<_, i32>(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // Сначала оба отката: запись первого итога может завершиться ошибкой.
    let mut blocked = Vec::new();
    for (seq, resource, snapshot) in snapshots {
        if restore(world, resource, snapshot).is_err() {
            blocked.push(seq);
        }
    }

    let tx = store.conn.transaction()?;
    tx.execute(
        "UPDATE operations SET phase = 'done',
         reason = CASE WHEN phase = 'blocked' THEN reason ELSE 'interrupted' END,
         desired = CASE WHEN kind = 'points' THEN coalesce(desired, 'CANCELED') END,
         review = CASE WHEN kind = 'donation' THEN 1 END
         WHERE phase != 'done'",
        [],
    )?;
    for seq in blocked {
        changed_one(tx.execute(
            "UPDATE operations SET phase = 'blocked' WHERE seq = ?1",
            [seq],
        )?)?;
    }
    tx.commit()?;
    Ok(())
}
