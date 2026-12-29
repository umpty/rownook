#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! The windows around the core.

mod askpass;
mod keychain;

use rownook_core::commands::{Core, Notice};
use rownook_core::session::Problem;
use rownook_core::store::Store;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::{
    AppHandle, DragDropEvent, Manager, RunEvent, State, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use tokio::sync::Mutex as Lock;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

type Receiver = Arc<Lock<UnboundedReceiver<Value>>>;

/// What the windows share.
#[derive(Default)]
struct Windows {
    /// The windows that would lose something when they close.
    unsaved: Mutex<HashSet<String>>,
    /// When each window was asked, as long as its page has not said that it is asking.
    asked: Mutex<HashMap<String, Instant>>,
    next: AtomicU32,
    /// What each window still has to be told.
    mail: Mutex<HashMap<String, (UnboundedSender<Value>, Receiver)>>,
    clipboard: Mutex<Option<arboard::Clipboard>>,
    /// What each window works with, to close it when the window is gone without a word.
    used: Mutex<HashMap<String, HashSet<u64>>>,
}

/// How long a page may take to start asking before the program goes in spite of it.
const PATIENCE: Duration = Duration::from_secs(10);

impl Windows {
    fn set_unsaved(&self, label: &str, is_unsaved: bool) {
        let mut all = self.unsaved.lock().unwrap_or_else(PoisonError::into_inner);
        if is_unsaved {
            all.insert(label.to_owned());
        } else {
            all.remove(label);
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(label);
        }
    }

    /// Whether the window has to be asked before it closes. It stays so until the window says that it may go, or
    /// until its page has not answered the question for ten seconds, because a page that hangs must not hold the
    /// program for ever.
    fn must_ask(&self, label: &str, now: Instant) -> bool {
        if !self
            .unsaved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(label)
        {
            return false;
        }
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(since) = asked.get(label) {
            return now.saturating_duration_since(*since) < PATIENCE;
        }
        asked.insert(label.to_owned(), now);
        true
    }

    fn has_to_ask(&self, label: &str) -> bool {
        self.must_ask(label, Instant::now())
    }

    /// The page has begun to ask.
    fn answered(&self, label: &str) {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(label);
    }

    fn with_unsaved(&self) -> Vec<String> {
        let all: Vec<String> = self
            .unsaved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect();
        all.into_iter()
            .filter(|label| self.has_to_ask(label))
            .collect()
    }

    fn uses(&self, label: &str, workspace: u64) {
        let mut all = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        all.entry(label.to_owned()).or_default().insert(workspace);
    }

    /// Forgets a window, and tells what it worked with.
    fn forget(&self, label: &str) -> HashSet<u64> {
        let mut mail = self.mail.lock().unwrap_or_else(PoisonError::into_inner);
        mail.remove(label);
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        used.remove(label).unwrap_or_default()
    }

    fn mail(&self, label: &str) -> (UnboundedSender<Value>, Receiver) {
        let mut all = self.mail.lock().unwrap_or_else(PoisonError::into_inner);
        let (sender, receiver) = all.entry(label.to_owned()).or_insert_with(|| {
            let (sender, receiver) = unbounded_channel();
            (sender, Arc::new(Lock::new(receiver)))
        });
        (sender.clone(), Arc::clone(receiver))
    }
}

fn failure(problem: &Problem) -> Value {
    json!({ "text": problem.to_string(), "problem": problem })
}

/// The only thing a window can reach.
#[tauri::command]
async fn call(
    window: WebviewWindow,
    core: State<'_, Arc<Core>>,
    windows: State<'_, Windows>,
    name: String,
    input: Value,
) -> Result<Value, Value> {
    let refuse = |problem: &dyn std::fmt::Display| Err(failure(&Problem::refused(problem)));
    match name.as_str() {
        "notice" => {
            let (_, receiver) = windows.mail(window.label());
            let next = receiver.lock().await.recv().await;
            Ok(next.unwrap_or_default())
        }
        "choose-file" => match ask_file(&window, Ask::Open(&[])).await {
            Ok(file) => Ok(json!(file.map(|file| file.display().to_string()))),
            Err(problem) => Err(failure(&problem)),
        },
        "choose-import" | "choose-export" | "choose-dump" => {
            let suggested = input["name"].as_str().unwrap_or_default();
            let ask = match name.as_str() {
                "choose-export" => Ask::Save(suggested.to_owned()),
                "choose-dump" => Ask::Open(&["sql", "gz", "zip"]),
                _ => Ask::Open(&["sql", "gz", "csv", "tsv", "txt"]),
            };
            let chosen = match ask_file(&window, ask).await {
                Ok(Some(path)) => core.grant(path),
                Ok(None) => Ok(Value::Null),
                Err(problem) => Err(problem),
            };
            chosen.map_err(|problem| failure(&problem))
        }
        "copy" => match copy(&windows, input["text"].as_str().unwrap_or_default()) {
            Ok(()) => Ok(Value::Null),
            Err(error) => refuse(&error),
        },
        "title" => match window.set_title(input["title"].as_str().unwrap_or("rownook")) {
            Ok(()) => Ok(Value::Null),
            Err(error) => refuse(&error),
        },
        "unsaved" => {
            windows.set_unsaved(window.label(), input["unsaved"] == true);
            Ok(Value::Null)
        }
        "asking" => {
            windows.answered(window.label());
            Ok(Value::Null)
        }
        "close-window" => {
            windows.set_unsaved(window.label(), false);
            match window.close() {
                Ok(()) => Ok(Value::Null),
                Err(error) => refuse(&error),
            }
        }
        "new-window" => match open_window(window.app_handle()) {
            Ok(_) => Ok(Value::Null),
            Err(error) => refuse(&error),
        },
        "open-window" => match open_window(window.app_handle()) {
            Ok(label) => {
                let notice =
                    json!({ "event": "file", "file": input["file"], "name": input["name"] });
                let _ = windows.mail(&label).0.send(notice);
                Ok(Value::Null)
            }
            Err(error) => refuse(&error),
        },
        _ => {
            if let Some(workspace) = input["workspace"].as_u64() {
                windows.uses(window.label(), workspace);
            }
            core.call(&name, input)
                .await
                .map_err(|problem| failure(&problem))
        }
    }
}

enum Ask {
    /// A file that is there, with one of these endings when there are any.
    Open(&'static [&'static str]),
    /// A place for a new one, with the name it gets when nobody changes it.
    Save(String),
}

async fn ask_file(window: &WebviewWindow, ask: Ask) -> Result<Option<PathBuf>, Problem> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let parent = window.clone();
    // The dialog of macOS can only be made on the main thread.
    let opened = window.run_on_main_thread(move || {
        let dialog = rfd::AsyncFileDialog::new().set_parent(&parent);
        let answer: Pin<Box<dyn Future<Output = Option<rfd::FileHandle>> + Send>> = match ask {
            Ask::Open([]) => Box::pin(dialog.pick_file()),
            Ask::Open(endings) => Box::pin(
                dialog
                    .add_filter("SQL, CSV", endings)
                    .add_filter("*", &["*"])
                    .pick_file(),
            ),
            Ask::Save(name) => Box::pin(dialog.set_file_name(name).save_file()),
        };
        let _ = sender.send(answer);
    });
    match (opened, receiver.await) {
        (Ok(()), Ok(answer)) => Ok(answer.await.map(|file| file.path().to_owned())),
        _ => Err(Problem::refused("The dialog did not open")),
    }
}

fn copy(windows: &Windows, text: &str) -> Result<(), arboard::Error> {
    let mut held = windows
        .clipboard
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut clipboard = match held.take() {
        Some(clipboard) => clipboard,
        None => arboard::Clipboard::new()?,
    };
    clipboard.set_text(text)?;
    // On Linux the text is gone with the one who offers it.
    *held = Some(clipboard);
    Ok(())
}

/// Only the interface itself is ever shown.
fn is_own(url: &Url) -> bool {
    matches!(
        (url.scheme(), url.host_str()),
        ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
    )
}

/// Opens a window and returns its label.
fn open_window(app: &AppHandle) -> tauri::Result<String> {
    let number = app.state::<Windows>().next.fetch_add(1, Ordering::Relaxed);
    let label = format!("window-{number}");
    WebviewWindowBuilder::new(app, &label, WebviewUrl::default())
        .title("rownook")
        .inner_size(1280.0, 800.0)
        .min_inner_size(720.0, 480.0)
        .on_navigation(is_own)
        .build()?;
    Ok(label)
}

/// Files that somebody drags over a window and lets go there.
fn drop_files(window: &tauri::Window, event: &DragDropEvent) {
    let core = window.state::<Arc<Core>>();
    let (sender, _) = window.state::<Windows>().mail(window.label());
    let is_dump = |path: &PathBuf| {
        let name = path.to_string_lossy().to_lowercase();
        [".sql", ".sql.gz", ".zip"]
            .iter()
            .any(|end| name.ends_with(end))
    };
    let notice = match event {
        DragDropEvent::Enter { paths, .. } => {
            json!({ "event": "drag", "over": paths.iter().any(is_dump) })
        }
        DragDropEvent::Leave => json!({ "event": "drag", "over": false }),
        DragDropEvent::Drop { paths, .. } => {
            let granted = paths
                .iter()
                .find(|path| is_dump(path))
                .and_then(|path| core.grant(path.clone()).ok());
            match granted {
                Some(file) => {
                    json!({ "event": "file", "file": file["file"], "name": file["name"] })
                }
                None => json!({ "event": "drag", "over": false }),
            }
        }
        _ => return,
    };
    let _ = sender.send(notice);
}

/// Tells the window that is used now, or any other when there is none.
fn tell(app: &AppHandle, notice: Value) {
    let windows = app.webview_windows();
    let chosen = windows
        .values()
        .find(|window| window.is_focused().unwrap_or(false))
        .or_else(|| windows.values().next());
    if let Some(window) = chosen {
        let (sender, _) = app.state::<Windows>().mail(window.label());
        let _ = sender.send(notice);
    }
}

#[cfg(target_os = "macos")]
fn menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{MenuBuilder, MenuItemBuilder, SubmenuBuilder};
    let item = |id: &str, name: &str, keys: &str| {
        MenuItemBuilder::with_id(id, name)
            .accelerator(keys)
            .build(app)
    };
    let program = SubmenuBuilder::new(app, "rownook")
        .about(None)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .item(&item("quit", "Quit rownook", "Cmd+Q")?)
        .build()?;
    let file = SubmenuBuilder::new(app, "File")
        .item(&item("new-window", "New Window", "Cmd+N")?)
        .item(&item("new-query", "New Query", "Cmd+T")?)
        .separator()
        .item(&item("open-file", "Open .sql File\u{2026}", "Cmd+O")?)
        .separator()
        .item(&item("close-tab", "Close Tab", "Cmd+W")?)
        .item(&item("reopen-tab", "Reopen Tab", "Cmd+Shift+T")?)
        .item(&item("close-window", "Close Window", "Cmd+Shift+W")?)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let window = SubmenuBuilder::new(app, "Window")
        .minimize()
        .maximize()
        .fullscreen()
        .build()?;
    MenuBuilder::new(app)
        .items(&[&program, &file, &edit, &window])
        .build()
}

fn choose(app: &AppHandle, item: &str) {
    let focused = app
        .webview_windows()
        .into_values()
        .find(|window| window.is_focused().unwrap_or(false));
    match (item, focused) {
        ("new-window", _) => {
            let _ = open_window(app);
        }
        ("quit", _) => {
            for window in app.webview_windows().into_values() {
                let _ = window.close();
            }
        }
        ("close-window", Some(window)) => {
            let _ = window.close();
        }
        (item, Some(window)) => {
            let (sender, _) = app.state::<Windows>().mail(window.label());
            let _ = sender.send(json!({ "event": "menu", "item": item }));
        }
        _ => {}
    }
}

/// Asks every window with changes that are not saved. `true` when the program has to stay for the answers.
fn ask_before_leaving(app: &AppHandle) -> bool {
    let windows = app.state::<Windows>();
    let asking = windows.with_unsaved();
    for label in &asking {
        let (sender, _) = windows.mail(label);
        let _ = sender.send(json!({ "event": "menu", "item": "close" }));
    }
    !asking.is_empty()
}

static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

fn run() -> Result<(), Box<dyn Error>> {
    // macOS gives a program 256 open files, and each database of a SQL file takes some.
    #[cfg(unix)]
    rlimit::increase_nofile_limit(4096)?;
    // Pipes and sockets belong to the runtime from the start.
    let _guard = tauri::async_runtime::handle().inner().enter();
    let listener = askpass::Listener::open(rownook_core::commands::token()?)?;
    let asker = listener.environment()?;
    let builder = tauri::Builder::default()
        .manage(Windows::default())
        .invoke_handler(tauri::generate_handler![call])
        .on_window_event(|window, event| {
            let windows = window.state::<Windows>();
            if let WindowEvent::DragDrop(event) = event {
                drop_files(window, event);
            }
            if matches!(event, WindowEvent::Destroyed) {
                windows.set_unsaved(window.label(), false);
                let core = Arc::clone(&window.state::<Arc<Core>>());
                for workspace in windows.forget(window.label()) {
                    let core = Arc::clone(&core);
                    tauri::async_runtime::spawn(async move {
                        // Most of them were closed before.
                        let _ = core
                            .call("disconnect", json!({ "workspace": workspace }))
                            .await;
                    });
                }
            }
            if let WindowEvent::CloseRequested { api, .. } = event
                && windows.has_to_ask(window.label())
            {
                api.prevent_close();
                let (sender, _) = windows.mail(window.label());
                let _ = sender.send(json!({ "event": "menu", "item": "close" }));
            }
        })
        .on_menu_event(|app, event| choose(app, event.id().as_ref()))
        .setup(move |app| {
            let store = Store::open(app.path().app_data_dir()?)?;
            let (core, mut notices) = Core::new(store, Box::new(keychain::Keychain), asker);
            app.manage(Arc::clone(&core));
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while let Some(notice) = notices.recv().await {
                    let notice: Notice = notice;
                    tell(&handle, json!(notice));
                }
            });
            tauri::async_runtime::spawn(listener.listen(core));
            let _ = APP.set(app.handle().clone());
            if !rownook_terminate::install(|| APP.get().is_some_and(ask_before_leaving)) {
                let _ = writeln!(
                    std::io::stderr(),
                    "rownook: the system cannot be made to ask before it ends the program"
                );
            }
            open_window(app.handle())?;
            Ok(())
        });
    #[cfg(target_os = "macos")]
    let builder = builder.menu(menu);
    builder
        .build(tauri::generate_context!())?
        .run(|app, event| match event {
            RunEvent::ExitRequested {
                api, code: None, ..
            } => {
                if ask_before_leaving(app) {
                    api.prevent_exit();
                }
            }
            RunEvent::Exit => app.state::<Arc<Core>>().close(),
            _ => {}
        });
    Ok(())
}

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    if let Ok(place) = std::env::var(askpass::PLACE) {
        let question = arguments.next().unwrap_or_default();
        return match askpass::hand_over(&place, &question) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    if arguments.next().as_deref() == Some("--version") {
        let _ = writeln!(std::io::stdout(), "rownook {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "rownook: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_with_changes_is_asked_every_time() {
        let windows = Windows::default();
        windows.set_unsaved("main", true);
        assert!(windows.has_to_ask("main"));
        windows.answered("main");
        assert!(windows.has_to_ask("main"), "Cancel keeps the question");
        windows.answered("main");
        assert_eq!(windows.with_unsaved(), ["main"]);
        windows.set_unsaved("main", false);
        assert!(!windows.has_to_ask("main"));
        assert_eq!(windows.with_unsaved(), Vec::<String>::new());
    }

    #[test]
    fn a_page_that_does_not_answer_does_not_hold_the_program() {
        let windows = Windows::default();
        let start = Instant::now();
        windows.set_unsaved("main", true);
        assert!(windows.must_ask("main", start));
        assert!(windows.must_ask("main", start + Duration::from_secs(9)));
        assert!(!windows.must_ask("main", start + Duration::from_secs(10)));
        windows.answered("main");
        assert!(windows.must_ask("main", start + Duration::from_secs(30)));
    }
}
