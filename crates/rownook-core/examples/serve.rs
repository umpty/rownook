//! The core behind an ordinary web server, for the tests of the interface in a browser. It is not part of any release.
//!
//! `serve <directory of the interface> <directory of the store>` prints the address.

use rownook_core::commands::{Core, Secrets};
use rownook_core::session::Problem;
use rownook_core::store::Store;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Default)]
struct Memory(Mutex<HashMap<String, String>>);

impl Secrets for Memory {
    fn get(&self, id: &str) -> Result<Option<String>, String> {
        let known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(known.get(id).cloned())
    }

    fn set(&self, id: &str, password: &str) -> Result<(), String> {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.insert(id.to_owned(), password.to_owned());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        Ok(())
    }
}

type Notices =
    tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<rownook_core::commands::Notice>>;

async fn answer(core: &Core, notices: &Notices, name: &str, body: &[u8]) -> Result<Value, Problem> {
    let arguments = serde_json::from_slice(body).unwrap_or(Value::Null);
    match name {
        "notice" => Ok(json!(notices.lock().await.recv().await)),
        "copy" | "title" | "unsaved" | "close-window" | "open-window" => Ok(Value::Null),
        // The test says what a person would choose in the dialog.
        "choose-file" => Ok(arguments["path"].clone()),
        "choose-import" | "choose-export" | "choose-dump" => match arguments["path"].as_str() {
            Some(path) => core.grant(PathBuf::from(path)),
            None => Ok(Value::Null),
        },
        _ => core.call(name, arguments).await,
    }
}

fn file(root: &Path, path: &str) -> Option<(Vec<u8>, &'static str)> {
    let path = Path::new(path.trim_start_matches('/'));
    if path
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let path = if path.as_os_str().is_empty() {
        Path::new("index.html")
    } else {
        path
    };
    let kind = match path.extension()?.to_str()? {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript",
        "css" => "text/css",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    };
    std::fs::read(root.join(path))
        .ok()
        .map(|content| (content, kind))
}

async fn serve(
    stream: TcpStream,
    core: Arc<Core>,
    notices: Arc<Notices>,
    root: PathBuf,
) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let mut words = line.split_whitespace();
        let (method, path) = (
            words.next().unwrap_or_default(),
            words.next().unwrap_or_default(),
        );
        let (method, path) = (method.to_owned(), path.to_owned());
        let mut length = 0;
        loop {
            let mut header = String::new();
            stream.read_line(&mut header).await?;
            if header.trim().is_empty() {
                break;
            }
            if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await?;
        let (status, kind, content) =
            if let ("POST", Some(name)) = (method.as_str(), path.strip_prefix("/call/")) {
                let answer = match answer(&core, &notices, name, &body).await {
                    Ok(value) => json!({ "value": value }),
                    Err(problem) => {
                        json!({ "problem": { "text": problem.to_string(), "problem": problem } })
                    }
                };
                (200, "application/json", answer.to_string().into_bytes())
            } else if let Some((content, kind)) = file(&root, &path) {
                (200, kind, content)
            } else {
                (404, "text/plain", Vec::new())
            };
        let head = format!(
            "HTTP/1.1 {status} -\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n",
            content.len()
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(&content).await?;
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let (Some(root), Some(store)) = (arguments.next(), arguments.next()) else {
        return Err("serve <interface> <store>".into());
    };
    let (core, notices) = Core::new(
        Store::open(PathBuf::from(store))?,
        Box::new(Memory::default()),
        Vec::new(),
    );
    let notices = Arc::new(Notices::new(notices));
    let port = arguments
        .next()
        .and_then(|port| port.parse().ok())
        .unwrap_or(0);
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    writeln!(std::io::stdout(), "http://{}", listener.local_addr()?)?;
    loop {
        let (stream, _) = listener.accept().await?;
        let (core, notices, root) = (
            Arc::clone(&core),
            Arc::clone(&notices),
            PathBuf::from(&root),
        );
        tokio::spawn(async move {
            let _ = serve(stream, core, notices, root).await;
        });
    }
}
