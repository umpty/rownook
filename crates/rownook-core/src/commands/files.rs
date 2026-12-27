//! Files that somebody chose, and work that takes long.

use super::{Core, Running, Sheet, answer, gone, token};
use crate::export::{self, Output};
use crate::import;
use crate::job::Job;
use crate::session::{Engine, Problem, Result};
use crate::sql::classify::{Effect, classify};
use crate::text::Format;
use crate::workspace::{Purpose, hold, is_answering};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Deserialize)]
pub(super) struct Export {
    workspace: u32,
    schema: String,
    tables: Vec<String>,
    options: export::Options,
    file: String,
}

#[derive(Deserialize)]
pub(super) struct ExportResult {
    /// The rows of a table with its filters and in its order.
    #[serde(default)]
    sheet: Option<u32>,
    /// Or what a statement returns, which is run again.
    #[serde(default)]
    query: Option<u32>,
    #[serde(default)]
    statement: String,
    format: Format,
    file: String,
}

#[derive(Deserialize)]
pub(super) struct Import {
    workspace: u32,
    schema: String,
    file: String,
    /// The table for the rows of a CSV file. Without it the file holds statements.
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    plan: Option<import::Plan>,
}

#[derive(Deserialize)]
pub(super) struct LookCsv {
    file: String,
    #[serde(default)]
    separator: Option<char>,
}

#[derive(Deserialize)]
pub(super) struct ByJob {
    job: u32,
}

impl Core {
    /// Lets the page use a file that somebody chose. It gets a word for it and the name to show.
    pub fn grant(&self, path: PathBuf) -> Result<Value> {
        let word = token()?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        hold(&self.files).insert(word.clone(), path);
        Ok(json!({ "file": word, "name": name }))
    }

    pub(super) fn file(&self, word: &str) -> Result<PathBuf> {
        hold(&self.files).get(word).cloned().ok_or_else(gone)
    }

    /// Starts work that goes on after the answer, and gives its number.
    pub(super) fn start(
        &self,
        job: Arc<Job>,
        work: impl Future<Output = Result<Value>> + Send + 'static,
    ) -> Result<Value> {
        let id = self.number();
        hold(&self.jobs).insert(id, Arc::clone(&job));
        tokio::spawn(async move { job.finish(work.await) });
        answer(id)
    }

    pub(super) fn job(&self, by: &ByJob) -> Result<Value> {
        let job = hold(&self.jobs).get(&by.job).cloned().ok_or_else(gone)?;
        let progress = job.progress();
        if progress.done.is_some() || progress.problem.is_some() {
            hold(&self.jobs).remove(&by.job);
        }
        answer(progress)
    }

    pub(super) async fn stop_job(&self, by: &ByJob) -> Result<Value> {
        let job = hold(&self.jobs).get(&by.job).cloned().ok_or_else(gone)?;
        job.stop().await;
        Ok(Value::Null)
    }

    pub(super) async fn export(&self, wanted: Export) -> Result<Value> {
        let workspace = self.workspace(wanted.workspace)?;
        if workspace.dump().is_some() {
            return Err(Problem::refused("Save the file instead"));
        }
        let out = Output::create(self.file(&wanted.file)?).await?;
        let session = workspace
            .session(Purpose::Queries, Some(&wanted.schema))
            .await?;
        let job = Arc::new(Job::default());
        job.uses(Arc::clone(&session));
        let known = Arc::clone(&job);
        self.start(job, async move {
            let report = export::sql(
                &session,
                &wanted.schema,
                &wanted.tables,
                &wanted.options,
                out,
                &known,
            );
            let report = report.await;
            session.close().await;
            answer(report?)
        })
    }

    pub(super) async fn export_result(&self, wanted: ExportResult) -> Result<Value> {
        let path = self.file(&wanted.file)?;
        if let Some(id) = wanted.query {
            return self.export_query(id, wanted.statement, wanted.format, path);
        }
        let sheet = self.sheet(wanted.sheet.ok_or_else(gone)?)?;
        let Sheet::Table {
            workspace, browser, ..
        } = &*sheet
        else {
            return Err(gone());
        };
        let (statement, table) = {
            let browser = browser.lock().await;
            let session = workspace.borrow().await?;
            let statement = browser.everything(session.dialect());
            (statement, Arc::clone(&browser.table))
        };
        let out = Output::create(path).await?;
        let session = workspace
            .session(Purpose::Queries, Some(&table.schema))
            .await?;
        let job = Arc::new(Job::default());
        job.uses(Arc::clone(&session));
        let known = Arc::clone(&job);
        self.start(job, async move {
            let format = wanted.format;
            let report = export::result(&session, &statement, Some(&table), format, out, &known);
            let report = report.await;
            session.close().await;
            answer(report?)
        })
    }

    /// Runs a statement again where it ran before, because variables and an open transaction are only there.
    pub(super) fn export_query(
        &self,
        id: u32,
        statement: String,
        format: Format,
        path: PathBuf,
    ) -> Result<Value> {
        let query = self.query(id)?;
        let dialect = query.workspace.dialect();
        if classify(dialect, &statement).effect != Effect::Read {
            return Err(Problem::refused(
                "Only a statement that changes nothing is run again",
            ));
        }
        let job = Arc::new(Job::default());
        let known = Arc::clone(&job);
        self.start(job, async move {
            let mut slot = query.session.lock().await;
            let session = match &*slot {
                Some((session, since)) if is_answering(session, *since).await => {
                    Arc::clone(session)
                }
                _ => return Err(Problem::lost("run the query again first")),
            };
            known.check()?;
            let out = Output::create(path).await?;
            known.uses(Arc::clone(&session));
            let report = {
                let _running = Running::new(&query.running, Arc::clone(&session));
                export::result(&session, &statement, None, format, out, &known).await
            };
            *slot = Some((session, Instant::now()));
            drop(slot);
            answer(report?)
        })
    }

    pub(super) async fn import(&self, wanted: Import) -> Result<Value> {
        let workspace = self.workspace(wanted.workspace)?;
        if workspace.connection.read_only {
            return Err(Problem::refused("This connection is only for reading"));
        }
        if workspace.dump().is_some() && wanted.plan.is_none() {
            return Err(Problem::refused("Statements are not run on a file"));
        }
        let path = self.file(&wanted.file)?;
        let purpose = if wanted.plan.is_some() {
            Purpose::Tables
        } else {
            Purpose::Queries
        };
        let session = workspace.session(purpose, Some(&wanted.schema)).await?;
        if session.dialect().engine == Engine::Postgres {
            // Otherwise a file that replaces a table could find one of the same name in another schema.
            let schema = session.dialect().name(&wanted.schema);
            session
                .execute(&format!("SET search_path = {schema}"))
                .await?;
        }
        let table = match &wanted.table {
            Some(name) => Some(session.table(&wanted.schema, name).await?),
            None => None,
        };
        let job = Arc::new(Job::default());
        job.uses(Arc::clone(&session));
        let known = Arc::clone(&job);
        self.start(job, async move {
            let done = match (&table, &wanted.plan) {
                (Some(table), Some(plan)) => import::csv(&session, table, path, plan, known).await,
                _ => import::sql(&session, path, known).await,
            };
            session.close().await;
            answer(done?)
        })
    }

    pub(super) async fn look_csv(&self, wanted: &LookCsv) -> Result<Value> {
        answer(import::look(self.file(&wanted.file)?, wanted.separator).await?)
    }
}
