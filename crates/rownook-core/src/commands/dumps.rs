//! Files of statements that are used as if they were a database.

use super::{Core, InWorkspace, answer, welcome};
use crate::dump::Dump;
use crate::job::Job;
use crate::session::{Problem, Result};
use crate::store::Connection;
use crate::workspace::{Workspace, hold};
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
pub(super) struct OpenDump {
    file: String,
}

#[derive(Deserialize)]
pub(super) struct SaveDump {
    workspace: u32,
    file: String,
}

async fn apart<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(Problem::refused)?
}

impl Core {
    fn dump(&self, workspace: u32) -> Result<Arc<Dump>> {
        let workspace = self.workspace(workspace)?;
        let dump = workspace.dump().cloned();
        dump.ok_or_else(|| Problem::refused("That is no file of statements"))
    }

    pub(super) fn open_dump(&self, wanted: &OpenDump) -> Result<Value> {
        let path = self.file(&wanted.file)?;
        let parent = self.copies.clone();
        let id = self.number();
        let workspaces = Arc::clone(&self.workspaces);
        let job = Arc::new(Job::default());
        let known = Arc::clone(&job);
        self.start(job, async move {
            let dump = apart(move || Dump::open(path, &parent, &known)).await?;
            let name = dump
                .path
                .file_name()
                .map_or_default(|name| name.to_string_lossy().into_owned());
            let connection = Connection {
                name,
                engine: dump.engine,
                ..Connection::default()
            };
            let workspace = Arc::new(Workspace::open_dump(connection, Arc::new(dump)).await?);
            welcome(&workspaces, id, workspace).await
        })
    }

    pub(super) async fn changes(&self, at: &InWorkspace) -> Result<Value> {
        let dump = self.dump(at.workspace)?;
        answer(apart(move || dump.summary()).await?)
    }

    pub(super) fn is_unsaved(&self, at: &InWorkspace) -> Result<Value> {
        answer(self.dump(at.workspace)?.is_unsaved())
    }

    pub(super) fn save_dump(&self, wanted: &SaveDump) -> Result<Value> {
        let dump = self.dump(wanted.workspace)?;
        let path = self.file(&wanted.file)?;
        let job = Arc::new(Job::default());
        let known = Arc::clone(&job);
        self.start(job, async move {
            answer(apart(move || dump.save(path, &known)).await?)
        })
    }

    pub(super) async fn drop_table(&self, at: InWorkspace) -> Result<Value> {
        let dump = self.dump(at.workspace)?;
        apart(move || dump.drop_table(&at.schema, &at.table)).await?;
        Ok(Value::Null)
    }

    /// Lets go of everything at the end of the program, and waits until no copy of a file is left.
    pub fn close(&self) {
        const PATIENCE: Duration = Duration::from_secs(3);
        const TURN: Duration = Duration::from_millis(10);
        for (_, job) in hold(&self.jobs).drain() {
            job.cancel();
        }
        let copies: Vec<PathBuf> = hold(&self.workspaces)
            .values()
            .filter_map(|workspace| Some(workspace.dump()?.copy()))
            .collect();
        hold(&self.sheets).clear();
        hold(&self.queries).clear();
        hold(&self.workspaces).clear();
        // The threads that hold the files of a copy end a moment later, and the program would not wait for them.
        let start = Instant::now();
        while copies.iter().any(|copy| copy.exists()) && start.elapsed() < PATIENCE {
            std::thread::sleep(TURN);
        }
    }
}
