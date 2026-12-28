//! Looking through tables and changing rows.

use super::{Core, InWorkspace, OfSheet, Running, Sheet, answer, gone};
use crate::browse::{Browser, Direction};
use crate::catalog::TableKind;
use crate::edit::Change;
use crate::session::{Engine, Problem, Result};
use crate::show;
use crate::sql::quote::Dialect;
use crate::text::{Cell, Format, Writer};
use crate::value::{Rows, Tag};
use crate::workspace::hold;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as Lock;

#[derive(Deserialize)]
pub(super) struct Turn {
    sheet: u32,
    to: Destination,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Destination {
    Start,
    End,
    Forward,
    Back,
}

#[derive(Deserialize)]
pub(super) struct Window {
    sheet: u32,
    from: i64,
    count: usize,
}

#[derive(Deserialize)]
pub(super) struct Place {
    sheet: u32,
    row: i64,
    column: usize,
}

#[derive(Deserialize)]
pub(super) struct Excerpt {
    sheet: u32,
    from: i64,
    to: i64,
    column: Option<usize>,
    format: Format,
}

#[derive(Deserialize)]
pub(super) struct Changes {
    sheet: u32,
    changes: Vec<Change>,
}

/// The rows from number `from` on, each with the block it is in.
fn locate(blocks: &[Rows], from: usize) -> impl Iterator<Item = (&Rows, usize)> {
    let mut before = 0;
    blocks.iter().flat_map(move |rows| {
        let skip = from.saturating_sub(before).min(rows.len());
        before += rows.len();
        (skip..rows.len()).map(move |row| (rows, row))
    })
}

fn extent(browser: &Browser) -> Value {
    json!({
        "first": browser.first(),
        "count": browser.len(),
        "start": browser.has_start,
        "end": browser.has_end,
    })
}

impl Core {
    pub(super) async fn tables(&self, at: InWorkspace) -> Result<Value> {
        let session = self.workspace(at.workspace)?.borrow().await?;
        answer(session.tables(&at.schema).await?)
    }

    pub(super) async fn names(&self, at: InWorkspace) -> Result<Value> {
        let session = self.workspace(at.workspace)?.borrow().await?;
        answer(session.names(&at.schema).await?)
    }

    pub(super) async fn structure(&self, at: InWorkspace) -> Result<Value> {
        let session = self.workspace(at.workspace)?.borrow().await?;
        answer(session.table(&at.schema, &at.table).await?)
    }

    pub(super) async fn browse(&self, at: InWorkspace) -> Result<Value> {
        let workspace = self.workspace(at.workspace)?;
        let session = workspace.borrow().await?;
        let table = Arc::new(session.table(&at.schema, &at.table).await?);
        let browser = Browser::new(session.dialect(), Arc::clone(&table), at.view)?;
        let locked = if workspace.connection.read_only {
            Some("read-only")
        } else if table.kind != TableKind::Table {
            Some("view")
        } else if browser.identity.is_none() {
            Some("no-key")
        } else {
            None
        };
        let id = self.number();
        let identity = browser.identity.clone();
        let sheet = Sheet::Table {
            workspace,
            browser: Box::new(Lock::new(browser)),
            running: Mutex::new(None),
        };
        hold(&self.sheets).insert(id, Arc::new(sheet));
        Ok(json!({
            "sheet": id,
            "table": *table,
            "identity": identity.unwrap_or_default(),
            "locked": locked,
        }))
    }

    pub(super) async fn turn(&self, turn: &Turn) -> Result<Value> {
        let sheet = self.sheet(turn.sheet)?;
        let Sheet::Table {
            workspace,
            browser,
            running,
        } = &*sheet
        else {
            return Err(gone());
        };
        let mut browser = browser.lock().await;
        let session = workspace.borrow().await?;
        let _running = Running::new(running, session.share());
        match turn.to {
            Destination::Start => browser.start(&session).await?,
            Destination::End => browser.end(&session).await?,
            Destination::Forward => browser.more(&session, Direction::Forward).await?,
            Destination::Back => browser.more(&session, Direction::Back).await?,
        }
        Ok(extent(&browser))
    }

    pub(super) async fn cells(&self, window: &Window) -> Result<Value> {
        const MOST_AT_ONCE: usize = 2000;
        let sheet = self.sheet(window.sheet)?;
        let count = window.count.min(MOST_AT_ONCE);
        let rows: Vec<Vec<show::Shown>> = match &*sheet {
            Sheet::Table { browser, .. } => {
                let browser = browser.lock().await;
                let columns = &browser.table.columns;
                (window.from..)
                    .take(count)
                    .take_while(|row| browser.cell(*row, 0).is_some())
                    .map(|row| {
                        columns
                            .iter()
                            .enumerate()
                            .map(|(place, column)| {
                                let (tag, cell) =
                                    browser.cell(row, place).unwrap_or((Tag::Null, None));
                                let is_cut = browser.is_cut(row, place);
                                show::show(column.kind, column.width(), tag, cell, is_cut)
                            })
                            .collect()
                    })
                    .collect()
            }
            Sheet::Result { columns, rows } => {
                let from = usize::try_from(window.from).unwrap_or(0);
                locate(rows, from)
                    .take(count)
                    .map(|(rows, row)| {
                        columns
                            .iter()
                            .enumerate()
                            .map(|(place, column)| {
                                let (tag, cell) = (rows.tag(row, place), rows.cell(row, place));
                                show::show(column.kind, column.bits(), tag, cell, false)
                            })
                            .collect()
                    })
                    .collect()
            }
        };
        answer(rows)
    }

    pub(super) async fn value(&self, place: &Place) -> Result<Value> {
        let sheet = self.sheet(place.sheet)?;
        match &*sheet {
            Sheet::Table {
                workspace, browser, ..
            } => {
                let mut browser = browser.lock().await;
                if place.column >= browser.table.columns.len() {
                    return Err(gone());
                }
                let whole = if browser.is_cut(place.row, place.column) {
                    let session = workspace.borrow().await?;
                    browser.whole(&session, place.row, place.column).await?
                } else {
                    let (_, cell) = browser.cell(place.row, place.column).ok_or_else(gone)?;
                    cell.map(<[u8]>::to_vec)
                };
                let (tag, _) = browser.cell(place.row, place.column).ok_or_else(gone)?;
                let column = &browser.table.columns[place.column];
                answer(show::whole(
                    column.kind,
                    column.width(),
                    tag,
                    whole.as_deref(),
                )?)
            }
            Sheet::Result { columns, rows } => {
                let row = usize::try_from(place.row).map_err(|_| gone())?;
                let (rows, row) = locate(rows, row).next().ok_or_else(gone)?;
                let column = columns.get(place.column).ok_or_else(gone)?;
                let (tag, cell) = (rows.tag(row, place.column), rows.cell(row, place.column));
                answer(show::whole(column.kind, column.bits(), tag, cell)?)
            }
        }
    }

    /// Whole values of some rows as text. All of it or a problem, and never a part without a word.
    pub(super) async fn text(&self, wanted: &Excerpt) -> Result<Value> {
        const LARGEST: usize = 256 << 20;
        let sheet = self.sheet(wanted.sheet)?;
        let too_large = || Problem::refused("That is too much for the clipboard");
        let is_wanted = |place: &usize| wanted.column.is_none_or(|column| column == *place);
        match &*sheet {
            Sheet::Table {
                workspace, browser, ..
            } => {
                let mut browser = browser.lock().await;
                let session = workspace.borrow().await?;
                let table = Arc::clone(&browser.table);
                let places: Vec<usize> = (0..table.columns.len()).filter(is_wanted).collect();
                let names = places
                    .iter()
                    .map(|place| table.columns[*place].name.clone());
                let dialect = workspace
                    .dump()
                    .map_or_else(|| session.dialect(), |dump| dump.dialect());
                let mut writer = Writer::new(
                    wanted.format,
                    dialect,
                    &dialect.name(&table.name),
                    names.collect(),
                );
                for row in wanted.from..=wanted.to {
                    let mut wholes = Vec::with_capacity(places.len());
                    for place in &places {
                        wholes.push(browser.whole(&session, row, *place).await?);
                    }
                    let cells: Vec<Cell<'_>> = places
                        .iter()
                        .zip(&wholes)
                        .map(|(place, whole)| Cell {
                            kind: table.columns[*place].kind,
                            width: table.columns[*place].width(),
                            tag: browser.cell(row, *place).map_or(Tag::Null, |(tag, _)| tag),
                            bytes: whole.as_deref(),
                        })
                        .collect();
                    writer.row(&cells)?;
                    if writer.len() > LARGEST {
                        return Err(too_large());
                    }
                }
                answer(writer.finish())
            }
            Sheet::Result { columns, rows } => {
                let places: Vec<usize> = (0..columns.len()).filter(is_wanted).collect();
                let names = places
                    .iter()
                    .map(|place| columns[*place].name.clone())
                    .collect();
                let dialect = Dialect::new(Engine::MySql, true);
                let mut writer = Writer::new(wanted.format, dialect, "result", names);
                let from = usize::try_from(wanted.from).map_err(|_| gone())?;
                let count = usize::try_from(wanted.to - wanted.from + 1).map_err(|_| gone())?;
                let mut written = 0;
                for (rows, row) in locate(rows, from).take(count) {
                    let cells: Vec<Cell<'_>> = places
                        .iter()
                        .map(|place| Cell {
                            kind: columns[*place].kind,
                            width: columns[*place].bits(),
                            tag: rows.tag(row, *place),
                            bytes: rows.cell(row, *place),
                        })
                        .collect();
                    writer.row(&cells)?;
                    written += 1;
                    if writer.len() > LARGEST {
                        return Err(too_large());
                    }
                }
                if written != count {
                    return Err(gone());
                }
                answer(writer.finish())
            }
        }
    }

    pub(super) async fn count(&self, of: &OfSheet) -> Result<Value> {
        let sheet = self.sheet(of.sheet)?;
        let Sheet::Table {
            workspace,
            browser,
            running,
        } = &*sheet
        else {
            return Err(gone());
        };
        let session = workspace.borrow().await?;
        let _running = Running::new(running, session.share());
        let count = browser.lock().await.count(&session).await?;
        answer(count)
    }

    pub(super) async fn plan(&self, of: &Changes) -> Result<Value> {
        let sheet = self.sheet(of.sheet)?;
        let Sheet::Table {
            workspace, browser, ..
        } = &*sheet
        else {
            return Err(gone());
        };
        let browser = browser.lock().await;
        let session = workspace.borrow().await?;
        answer(browser.plan(&session, &of.changes).await?)
    }

    pub(super) async fn apply(&self, of: &Changes) -> Result<Value> {
        let sheet = self.sheet(of.sheet)?;
        let Sheet::Table {
            workspace, browser, ..
        } = &*sheet
        else {
            return Err(gone());
        };
        if workspace.connection.read_only {
            return Err(Problem::refused("This connection is only for reading"));
        }
        let mut browser = browser.lock().await;
        let session = workspace.borrow().await?;
        let applied = browser.apply(&session, &of.changes).await?;
        if applied.reload {
            browser.start(&session).await?;
        }
        Ok(json!({ "applied": applied, "extent": extent(&browser) }))
    }
}
