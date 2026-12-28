//! Work that takes long: how far it is, and whether somebody wants it to end.

use crate::session::{Problem, Result, Session};
use crate::workspace::hold;
use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
pub struct Job {
    rows: AtomicU64,
    /// Bytes that were read or written.
    bytes: AtomicU64,
    /// Bytes or rows there are in all, when that is known.
    total: AtomicU64,
    is_stopped: AtomicBool,
    session: Mutex<Option<Arc<Session>>>,
    result: Mutex<Option<Result<Value>>>,
}

#[derive(Debug, Serialize)]
pub struct Progress {
    pub rows: u64,
    pub bytes: u64,
    pub total: u64,
    /// What came of it, once it ended.
    pub done: Option<Value>,
    pub problem: Option<String>,
}

impl Job {
    pub fn add_rows(&self, count: u64) {
        self.rows.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_bytes(&self, count: u64) {
        self.bytes.fetch_add(count, Ordering::Relaxed);
    }

    pub fn expect(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    /// Counts the bytes from the start again, for the next part of the work.
    pub fn restart(&self, total: u64) {
        self.bytes.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    /// Fails once somebody wants it to end.
    pub fn check(&self) -> Result<()> {
        if self.is_stopped.load(Ordering::SeqCst) {
            Err(Problem::Stopped)
        } else {
            Ok(())
        }
    }

    pub fn uses(&self, session: Arc<Session>) {
        *hold(&self.session) = Some(session);
    }

    /// Lets the work end at its next step.
    pub fn cancel(&self) {
        self.is_stopped.store(true, Ordering::SeqCst);
    }

    pub async fn stop(&self) {
        self.cancel();
        let session = hold(&self.session).clone();
        if let Some(session) = session {
            session.stop().await;
        }
    }

    pub fn finish(&self, result: Result<Value>) {
        *hold(&self.session) = None;
        *hold(&self.result) = Some(result);
    }

    pub fn progress(&self) -> Progress {
        let result = hold(&self.result).clone();
        Progress {
            rows: self.rows.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
            problem: result
                .as_ref()
                .and_then(|result| result.as_ref().err())
                .map(ToString::to_string),
            done: result.and_then(Result::ok),
        }
    }
}
