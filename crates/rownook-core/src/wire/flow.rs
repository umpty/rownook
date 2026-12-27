//! What both protocols share: a buffer in front of the road, and who may use it when.

use crate::session::{Problem, Result};
use crate::wire::target::Road;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, Notify};

pub(crate) const PATIENCE_AFTER_STOP: Duration = Duration::from_secs(5);
const PIECE: usize = 1 << 16;

pub(crate) struct Flow {
    pub(crate) road: Box<dyn Road>,
    pub(crate) buffer: Vec<u8>,
    /// Where the part that was not read yet begins.
    pub(crate) start: usize,
}

impl Flow {
    pub(crate) fn new(road: Box<dyn Road>) -> Self {
        Self {
            road,
            buffer: Vec::with_capacity(PIECE),
            start: 0,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.start == self.buffer.len()
    }

    pub(crate) async fn fill(&mut self) -> Result<()> {
        if self.start > 0 {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
        self.buffer.reserve(PIECE);
        match self.road.read_buf(&mut self.buffer).await {
            Ok(0) => Err(Problem::lost("the server closed it")),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                Err(Problem::lost("the server closed it"))
            }
            Err(error) => Err(Problem::lost(error)),
        }
    }

    pub(crate) async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.road.write_all(bytes).await.map_err(Problem::lost)?;
        self.road.flush().await.map_err(Problem::lost)
    }
}

/// Whether a statement runs on a connection, and whether somebody wants it to end.
#[derive(Debug)]
pub(crate) struct Turns {
    pub(crate) is_alive: AtomicBool,
    pub(crate) is_running: AtomicBool,
    pub(crate) is_stopping: AtomicBool,
    /// Held while somebody stops a statement. The next one waits, because a late stop would hit it.
    pub(crate) stopper: Mutex<()>,
    pub(crate) given_up: Notify,
}

impl Turns {
    pub(crate) fn new() -> Self {
        Self {
            is_alive: AtomicBool::new(true),
            is_running: AtomicBool::new(false),
            is_stopping: AtomicBool::new(false),
            stopper: Mutex::new(()),
            given_up: Notify::new(),
        }
    }

    pub(crate) fn begin(&self) -> Turn<'_> {
        Turn {
            turns: self,
            is_whole: false,
        }
    }

    /// Gives the order to stop with `kill` and waits for the end. A server that does not follow loses the connection.
    pub(crate) async fn stop(&self, kill: impl Future<Output = Result<()>>) {
        let _held = self.stopper.lock().await;
        if !self.is_running.load(Ordering::SeqCst) {
            return;
        }
        self.is_stopping.store(true, Ordering::SeqCst);
        let ended = async {
            let mut pause = Duration::from_millis(2);
            while self.is_running.load(Ordering::SeqCst) {
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_millis(100));
            }
        };
        let _ = tokio::time::timeout(PATIENCE_AFTER_STOP, kill).await;
        if tokio::time::timeout(PATIENCE_AFTER_STOP, ended)
            .await
            .is_err()
        {
            self.given_up.notify_one();
        }
    }
}

/// The time in which one statement has the line.
pub(crate) struct Turn<'a> {
    turns: &'a Turns,
    pub(crate) is_whole: bool,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.turns.is_running.store(false, Ordering::SeqCst);
        if !self.is_whole {
            self.turns.is_alive.store(false, Ordering::SeqCst);
        }
    }
}
