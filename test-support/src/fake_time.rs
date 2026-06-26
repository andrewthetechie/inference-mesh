use std::sync::{Arc, Mutex};

use controller::auth::Clock;
use rusqlite::Connection;

/// Deterministic injectable clock for smoke tests (no wall-clock sleeps).
#[derive(Debug, Clone)]
pub struct FakeClock {
    now: Arc<Mutex<String>>,
}

impl FakeClock {
    pub fn new(now: impl Into<String>) -> Self {
        Self {
            now: Arc::new(Mutex::new(now.into())),
        }
    }

    pub fn set(&self, now: impl Into<String>) {
        *self.now.lock().expect("lock") = now.into();
    }

    pub fn get(&self) -> String {
        self.now.lock().expect("lock").clone()
    }

    pub fn advance_seconds(&self, conn: &Connection, seconds: u64) {
        let current = self.get();
        let next: String = conn
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', datetime(?1, printf('+%d seconds', ?2)))",
                rusqlite::params![current, seconds],
                |row| row.get(0),
            )
            .expect("advance clock");
        self.set(next);
    }
}

impl Clock for FakeClock {
    fn now(&self, _conn: &Connection) -> Result<String, controller::auth::AuthStoreError> {
        Ok(self.get())
    }
}

pub type SharedFakeClock = Arc<FakeClock>;
