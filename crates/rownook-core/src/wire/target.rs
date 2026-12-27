//! Where a server is, and the road to it.

use crate::session::{Problem, Result};
use crate::tunnel::{self, Tunnel};
use crate::wire::tls::Encryption;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// Bytes in both directions, over whatever road.
pub trait Road: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Road for T {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Host {
        host: String,
        port: u16,
        tunnel: Option<Tunnel>,
    },
    Socket(PathBuf),
}

impl Endpoint {
    /// The connection stays on this machine.
    pub fn is_local(&self) -> bool {
        match self {
            Self::Socket(_) => true,
            Self::Host { host, tunnel, .. } => tunnel.is_none() && is_loopback(host),
        }
    }

    pub fn has_tunnel(&self) -> bool {
        matches!(
            self,
            Self::Host {
                tunnel: Some(_),
                ..
            }
        )
    }

    /// The name a certificate of the server has to have.
    pub fn name(&self) -> String {
        match self {
            Self::Host { host, .. } => host.trim_matches(['[', ']']).to_owned(),
            Self::Socket(_) => "localhost".to_owned(),
        }
    }

    pub async fn open(&self, timeout: Duration) -> Result<Box<dyn Road>> {
        match self {
            Self::Host {
                host,
                port,
                tunnel: Some(tunnel),
            } => Ok(Box::new(tunnel::open(tunnel, host, *port)?)),
            Self::Host { host, port, .. } => {
                let bare = host.trim_matches(['[', ']']);
                let stream = tokio::time::timeout(timeout, TcpStream::connect((bare, *port)))
                    .await
                    .map_err(|_| {
                        Problem::unreachable(format!(
                            "No answer from {host}:{port} in {} seconds",
                            timeout.as_secs()
                        ))
                    })?
                    .map_err(|error| Problem::unreachable(explain(&error, host, *port)))?;
                stream.set_nodelay(true).map_err(Problem::unreachable)?;
                Ok(Box::new(stream))
            }
            Self::Socket(path) => socket(path).await,
        }
    }
}

/// Everything that is needed to sign in, and to do so once more to stop a statement.
#[derive(Clone)]
pub struct Login {
    pub endpoint: Endpoint,
    /// Part of the name of a socket of `PostgreSQL`.
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: Option<String>,
    pub encryption: Encryption,
    pub timeout: Duration,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Login")
            .field("endpoint", &self.endpoint)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// Reads whole packets out of what arrives.
impl Login {
    /// How long signing in may take. A person may have to answer a question of SSH first.
    pub(crate) fn patience(&self) -> Duration {
        const FOR_A_PERSON: Duration = Duration::from_mins(3);
        if self.endpoint.has_tunnel() {
            self.timeout.max(FOR_A_PERSON)
        } else {
            self.timeout
        }
    }
}

#[cfg(unix)]
async fn socket(path: &std::path::Path) -> Result<Box<dyn Road>> {
    let stream = tokio::net::UnixStream::connect(path)
        .await
        .map_err(|error| Problem::unreachable(format!("{}: {error}", path.display())))?;
    Ok(Box::new(stream))
}

#[cfg(windows)]
async fn socket(path: &std::path::Path) -> Result<Box<dyn Road>> {
    /// All pipes of the server are taken at this moment.
    const BUSY: i32 = 231;
    const MOST_TRIES: usize = 50;
    let mut tries = 0;
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
            Ok(pipe) => return Ok(Box::new(pipe)),
            Err(error) if error.raw_os_error() == Some(BUSY) && tries < MOST_TRIES => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => {
                return Err(Problem::unreachable(format!("{}: {error}", path.display())));
            }
        }
    }
}

fn explain(error: &std::io::Error, host: &str, port: u16) -> String {
    match error.kind() {
        std::io::ErrorKind::ConnectionRefused => format!("Nothing listens at {host}:{port}"),
        std::io::ErrorKind::TimedOut => format!("No answer from {host}:{port}"),
        _ => format!("{host}:{port}: {error}"),
    }
}

fn is_loopback(host: &str) -> bool {
    let bare = host.trim_matches(['[', ']']);
    bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(host: &str) -> Endpoint {
        Endpoint::Host {
            host: host.to_owned(),
            port: 1,
            tunnel: None,
        }
    }

    #[test]
    fn knows_what_stays_on_this_machine() {
        for host in [
            "localhost",
            "LOCALHOST",
            "127.0.0.1",
            "127.9.9.9",
            "::1",
            "[::1]",
        ] {
            assert!(direct(host).is_local(), "{host}");
        }
        for host in [
            "127.0.0.1.example.com",
            "localhost.example.com",
            "10.0.0.1",
            "0.0.0.0",
            "",
        ] {
            assert!(!direct(host).is_local(), "{host}");
        }
    }
}
