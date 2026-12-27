//! A server that is reached through the `ssh` program of the system, with the keys and settings it already has.

use crate::session::{Problem, Result};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// What `ssh` is told. Everything else comes from its own configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tunnel {
    /// A name from the configuration of `ssh`, or an address.
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub key: Option<PathBuf>,
    /// Another configuration than the usual one.
    pub config: Option<PathBuf>,
    /// Who answers the questions of `ssh`, as variables of its environment.
    pub asker: Vec<(String, String)>,
}

const LONGEST_COMPLAINT: usize = 4096;
const PATIENCE_FOR_A_REASON: Duration = Duration::from_secs(2);

fn arguments(tunnel: &Tunnel, host: &str, port: u16) -> Result<Vec<String>> {
    // A host that starts with a dash would be an option, and an option can run any program.
    let suspicious = |text: &str| {
        text.is_empty() || text.starts_with('-') || text.chars().any(|c| c.is_control() || c == ' ')
    };
    if suspicious(&tunnel.host) || tunnel.user.as_deref().is_some_and(suspicious) {
        return Err(Problem::refused("That is no name of an SSH host or user"));
    }
    if suspicious(host) {
        return Err(Problem::refused("That is no name of a database host"));
    }
    let mut arguments: Vec<String> = [
        "-T",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "PermitLocalCommand=no",
        "-o",
        "RequestTTY=no",
    ]
    .map(str::to_owned)
    .to_vec();
    if let Some(config) = &tunnel.config {
        arguments.extend(["-F".to_owned(), config.display().to_string()]);
    }
    if let Some(port) = tunnel.port {
        arguments.extend(["-p".to_owned(), port.to_string()]);
    }
    if let Some(user) = &tunnel.user {
        arguments.extend(["-l".to_owned(), user.clone()]);
    }
    if let Some(key) = &tunnel.key {
        arguments.extend(["-i".to_owned(), key.display().to_string()]);
    }
    let bare = host.trim_matches(['[', ']']);
    let place = if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    };
    arguments.extend(["-W".to_owned(), place, "--".to_owned(), tunnel.host.clone()]);
    Ok(arguments)
}

/// Starts `ssh` with its input and output as the connection. No port is opened that others could use.
pub fn open(tunnel: &Tunnel, host: &str, port: u16) -> Result<Pipe> {
    let mut command = Command::new("ssh");
    command
        .args(arguments(tunnel, host, port)?)
        .envs(tunnel.asker.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn().map_err(|error| {
        Problem::unreachable(match error.kind() {
            std::io::ErrorKind::NotFound => "The program ssh is not installed".to_owned(),
            _ => format!("ssh did not start: {error}"),
        })
    })?;
    let (Some(input), Some(output), Some(mut errors)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(Problem::unreachable("ssh did not start"));
    };
    let complaint = Arc::new(Mutex::new(Vec::new()));
    let said = Arc::clone(&complaint);
    let listener = tokio::spawn(async move {
        let mut piece = [0; 1024];
        while let Ok(count) = errors.read(&mut piece).await {
            if count == 0 {
                break;
            }
            let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
            said.extend_from_slice(&piece[..count]);
            let extra = said.len().saturating_sub(LONGEST_COMPLAINT);
            said.drain(..extra);
        }
    });
    let ending = async move {
        let _ = tokio::time::timeout(PATIENCE_FOR_A_REASON, listener).await;
    };
    Ok(Pipe {
        _child: child,
        input,
        output,
        complaint,
        ending: Some(Box::pin(ending)),
    })
}

/// The two pipes to `ssh`. It ends when this is dropped.
pub struct Pipe {
    _child: Child,
    input: ChildStdin,
    output: ChildStdout,
    complaint: Arc<Mutex<Vec<u8>>>,
    /// Ends when `ssh` has said everything. Its output can close before that.
    ending: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Pipe {
    /// What `ssh` said last, on one line and without control characters.
    fn last_words(&self) -> String {
        let said = self
            .complaint
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let text = String::from_utf8_lossy(&said);
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("**"))
            .collect();
        let last = lines[lines.len().saturating_sub(3)..].join(" ");
        last.chars().filter(|c| !c.is_control()).collect()
    }
}

impl AsyncRead for Pipe {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let polled = Pin::new(&mut self.output).poll_read(context, buffer);
        if let Poll::Ready(Ok(())) = polled
            && buffer.filled().len() == before
            && buffer.remaining() > 0
        {
            if let Some(ending) = &mut self.ending {
                std::task::ready!(ending.as_mut().poll(context));
                self.ending = None;
            }
            let words = self.last_words();
            if !words.is_empty() {
                return Poll::Ready(Err(std::io::Error::other(format!("SSH: {words}"))));
            }
        }
        polled
    }
}

impl AsyncWrite for Pipe {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.input).poll_write(context, bytes)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.input).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.input).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tunnel(host: &str) -> Tunnel {
        Tunnel {
            host: host.to_owned(),
            ..Tunnel::default()
        }
    }

    #[test]
    fn refuses_names_that_are_options() {
        for host in ["-oProxyCommand=touch /tmp/x", "", "a b", "a\nb"] {
            assert!(arguments(&tunnel(host), "db", 3306).is_err(), "{host:?}");
        }
        let mut user = tunnel("bastion");
        user.user = Some("-oProxyCommand=x".to_owned());
        assert!(arguments(&user, "db", 3306).is_err());
        assert!(arguments(&tunnel("bastion"), "-x", 3306).is_err());
    }

    #[test]
    fn names_an_address_of_version_six_with_brackets() {
        let arguments = arguments(&tunnel("bastion"), "::1", 3306).unwrap();
        assert!(arguments.contains(&"[::1]:3306".to_owned()));
        assert_eq!(arguments.last().map(String::as_str), Some("bastion"));
        assert_eq!(arguments[arguments.len() - 2], "--");
    }
}
