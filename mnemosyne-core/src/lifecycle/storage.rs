use super::*;
use rusqlite::{OptionalExtension, Params, Transaction, TransactionBehavior};

impl Db<'_> {
    pub(super) fn batch(&self, sql: &str) -> WriteResult<()> {
        self.conn.execute_batch(sql).map_err(Into::into)
    }

    pub(super) fn exec(&self, sql: &str, params: impl Params) -> WriteResult<usize> {
        self.conn
            .prepare_cached(sql)
            .and_then(|mut stmt| stmt.execute(params))
            .map_err(Into::into)
    }

    pub(super) fn write_one(&self, sql: &str, params: impl Params) -> WriteResult<()> {
        if self.exec(sql, params)? != 1 {
            return Err(invalid("lifecycle write was not applied"));
        }
        Ok(())
    }

    pub(super) fn many<T: Params>(&self, sql: &str, rows: Vec<T>) -> WriteResult<()> {
        let expected = rows.len();
        if self.execute_many(sql, rows)? != expected {
            return Err(invalid("incomplete lifecycle batch"));
        }
        Ok(())
    }

    pub(super) fn execute_many<T: Params>(&self, sql: &str, rows: Vec<T>) -> WriteResult<usize> {
        if rows.is_empty() {
            return Ok(0);
        }
        let mut stmt = self.conn.prepare_cached(sql)?;
        rows.into_iter().try_fold(0, |count, params| {
            stmt.execute(params).map(|n| count + n).map_err(Into::into)
        })
    }

    fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        use rusqlite::types::ValueRef;
        let mut fields = serde_json::Map::new();
        for i in 0..row.as_ref().column_count() {
            let value = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => Value::from(n),
                ValueRef::Real(n) => Value::from(n),
                _ => Value::String(row.get(i)?),
            };
            fields.insert(row.as_ref().column_name(i)?.to_owned(), value);
        }
        Ok(Value::Object(fields))
    }

    pub(super) fn one(&self, sql: &str, params: impl Params) -> WriteResult<Option<Value>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        stmt.query_row(params, Self::row)
            .optional()
            .map_err(Into::into)
    }

    pub(super) fn all(&self, sql: &str, params: impl Params) -> WriteResult<Vec<Value>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = stmt.query_map(params, Self::row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub(super) fn write_transaction<T>(
        &self,
        full_sync: bool,
        work: impl FnOnce() -> WriteResult<T>,
    ) -> WriteResult<T> {
        if !self.conn.is_autocommit() {
            return Err(invalid(
                "lifecycle mutation cannot join an existing transaction",
            ));
        }
        let mode = if full_sync {
            let mode: i64 = self
                .conn
                .query_row("PRAGMA synchronous", (), |r| r.get(0))?;
            (mode < 2).then_some(mode)
        } else {
            None
        };
        if mode.is_some() {
            self.conn.execute_batch("PRAGMA synchronous=FULL")?;
        }
        let result = (|| {
            let tx = Transaction::new_unchecked(self.conn, TransactionBehavior::Immediate)?;
            let result = work()?;
            tx.commit()?;
            Ok(result)
        })();
        if let Some(mode) = mode {
            self.conn.pragma_update(None, "synchronous", mode)?;
        }
        result
    }

    pub(super) fn require_intact(&self) -> WriteResult<()> {
        if !self
            .conn
            .prepare_cached(include_str!("intact.sql"))?
            .exists(())?
        {
            return Err(invalid("incomplete lifecycle schema or open writing gate"));
        }
        Ok(())
    }

    pub(super) fn transaction<T>(
        &self,
        lifecycle: bool,
        work: impl FnOnce() -> WriteResult<T>,
    ) -> WriteResult<T> {
        self.write_transaction(lifecycle, || {
            self.require_intact()?;
            if lifecycle {
                self.write_one("UPDATE lifecycle_state SET writing=1 WHERE id=1", ())?;
            }
            let result = work()?;
            if lifecycle {
                self.write_one(
                    "UPDATE lifecycle_state SET writing=0 WHERE id=1 AND writing=1",
                    (),
                )?;
            }
            Ok(result)
        })
    }
}
