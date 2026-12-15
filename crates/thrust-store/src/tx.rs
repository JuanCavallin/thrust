//! Transactions: `write` is `BEGIN IMMEDIATE`, `read` a deferred snapshot. Nested calls join the
//! outermost transaction, which commits or rolls back everything.

use std::ops::Deref;

use crate::{Conn, Result, Store, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TxState {
    None,
    Read,
    Write,
}

/// A write transaction. Derefs to the connection for plain SQL.
pub struct Tx<'a> {
    store: &'a Store,
}

impl Deref for Tx<'_> {
    type Target = Conn;
    fn deref(&self) -> &Conn {
        &self.store.conn
    }
}

impl Tx<'_> {
    /// The store's clock: an ISO-8601 UTC timestamp shaped like JS `toISOString()`.
    pub fn now(&self) -> String {
        (self.store.clock)()
    }
}

/// Ends an outermost transaction that did not commit (an error, a panic or a failed COMMIT):
/// rolls it back and makes the store usable again.
struct Outer<'a> {
    store: &'a Store,
}

impl Drop for Outer<'_> {
    fn drop(&mut self) {
        if !self.store.conn.is_autocommit() {
            // The original error matters more than a failed rollback.
            let _ = self.store.conn.execute_batch("ROLLBACK");
        }
        self.store.state.set(TxState::None);
    }
}

impl Store {
    /// Runs `f` in `BEGIN IMMEDIATE` and commits if it returns `Ok`; rolls back otherwise.
    /// A nested call joins the outer transaction: no savepoint, so an inner error that the
    /// outer closure swallows does not undo the inner writes (same as the Node store).
    /// A writer that holds the lock past `busy_timeout` gives [`StoreError::Busy`].
    pub fn write<T>(&self, f: impl FnOnce(&Tx) -> Result<T>) -> Result<T> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let tx = Tx { store: self };
        match self.state.get() {
            TxState::Write => return f(&tx),
            // Upgrading a read snapshot to a writer can fail with BUSY_SNAPSHOT regardless of
            // the timeout; a caller that will write must start with `write`.
            TxState::Read => return Err(StoreError::Invalid("write inside a read".into())),
            TxState::None => {}
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let _outer = Outer { store: self };
        self.state.set(TxState::Write);
        let out = f(&tx)?;
        self.conn.execute_batch("COMMIT")?;
        Ok(out)
    }

    /// Runs `f` on one consistent snapshot. Inside `write` or `read` it joins that transaction.
    pub fn read<T>(&self, f: impl FnOnce(&Conn) -> Result<T>) -> Result<T> {
        if self.state.get() != TxState::None {
            return f(&self.conn);
        }
        self.conn.execute_batch("BEGIN")?;
        let _outer = Outer { store: self };
        self.state.set(TxState::Read);
        let out = f(&self.conn)?;
        self.conn.execute_batch("COMMIT")?;
        Ok(out)
    }
}
