use crate::Error;
use rusqlite::Connection;
use std::fs;
use std::path::Path;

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
}
