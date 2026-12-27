//! `ssh` starts this program to ask something. The question goes to the program that started `ssh`, and the answer back.

use rownook_core::commands::Core;
use std::io::{Read, Write};
use std::sync::Arc;

/// Where the running program listens. When it is set, this process is only a messenger.
pub(crate) const PLACE: &str = "ROWNOOK_ASKPASS";
/// Proves that the messenger was started by the `ssh` of this program.
const TOKEN: &str = "ROWNOOK_ASKPASS_TOKEN";
const LONGEST: u64 = 1 << 14;

/// Hands one question over and prints the answer. An error means that nobody answered.
pub(crate) fn hand_over(place: &str, question: &str) -> std::io::Result<()> {
    let token = std::env::var(TOKEN).unwrap_or_default();
    let mut stream = connect(place)?;
    stream.write_all(format!("{token}\n{}\n", question.replace('\n', "\r")).as_bytes())?;
    let mut answer = String::new();
    stream.take(LONGEST).read_to_string(&mut answer)?;
    match answer.strip_prefix('+') {
        Some(answer) => std::io::stdout().write_all(format!("{answer}\n").as_bytes()),
        None => Err(std::io::Error::other("no answer")),
    }
}

#[cfg(unix)]
fn connect(place: &str) -> std::io::Result<impl Read + Write> {
    std::os::unix::net::UnixStream::connect(place)
}

#[cfg(windows)]
fn connect(place: &str) -> std::io::Result<impl Read + Write> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(place)
}

/// Answers of this kind can be seen by everybody.
fn is_open_question(question: &str) -> bool {
    question.contains("(yes/no") || question.contains("fingerprint")
}

async fn serve(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    token: &str,
    core: &Core,
) -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let mut stream = BufReader::new(stream);
    let mut lines = [String::new(), String::new()];
    for line in &mut lines {
        (&mut stream).take(LONGEST).read_line(line).await?;
    }
    let [given, question] = lines;
    if given.trim_end() != token {
        return Ok(());
    }
    let question = question.trim_end().replace('\r', "\n");
    let is_open = is_open_question(&question);
    if let Some(answer) = core.ask(question, !is_open).await {
        stream.write_all(format!("+{answer}").as_bytes()).await?;
    }
    stream.shutdown().await
}

/// Where questions arrive, and the environment that `ssh` needs to find it.
pub(crate) struct Listener {
    token: String,
    place: String,
    #[cfg(unix)]
    _directory: Directory,
    #[cfg(unix)]
    socket: std::os::unix::net::UnixListener,
    #[cfg(windows)]
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
}

#[cfg(windows)]
fn options() -> tokio::net::windows::named_pipe::ServerOptions {
    let mut options = tokio::net::windows::named_pipe::ServerOptions::new();
    options.reject_remote_clients(true);
    options
}

/// A directory of our own that goes with the program.
#[cfg(unix)]
struct Directory(std::path::PathBuf);

#[cfg(unix)]
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Listener {
    #[cfg(unix)]
    pub(crate) fn open(token: String) -> std::io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let directory = std::env::temp_dir().join(format!("rownook-{}", &token[..12]));
        std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let directory = Directory(directory);
        let path = directory.0.join("ask");
        let socket = std::os::unix::net::UnixListener::bind(&path)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            token,
            place: path.display().to_string(),
            _directory: directory,
            socket,
        })
    }

    #[cfg(windows)]
    pub(crate) fn open(token: String) -> std::io::Result<Self> {
        let place = format!(r"\\.\pipe\rownook-{}", &token[..12]);
        let pipe = options().first_pipe_instance(true).create(&place)?;
        Ok(Self { token, place, pipe })
    }

    /// What `ssh` gets in its environment.
    pub(crate) fn environment(&self) -> std::io::Result<Vec<(String, String)>> {
        let program = std::env::current_exe()?.display().to_string();
        let pairs = [
            ("SSH_ASKPASS", program.as_str()),
            ("SSH_ASKPASS_REQUIRE", "force"),
            (PLACE, &self.place),
            (TOKEN, &self.token),
        ];
        Ok(pairs
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .to_vec())
    }

    /// Waits for questions as long as the program runs.
    #[cfg(unix)]
    pub(crate) async fn listen(self, core: Arc<Core>) -> std::io::Result<()> {
        let listener = tokio::net::UnixListener::from_std(self.socket.try_clone()?)?;
        loop {
            let (stream, _) = listener.accept().await?;
            let (core, token) = (Arc::clone(&core), self.token.clone());
            tokio::spawn(async move { serve(stream, &token, &core).await });
        }
    }

    #[cfg(windows)]
    pub(crate) async fn listen(self, core: Arc<Core>) -> std::io::Result<()> {
        let mut server = self.pipe;
        loop {
            server.connect().await?;
            let next = options().create(&self.place)?;
            let stream = std::mem::replace(&mut server, next);
            let (core, token) = (Arc::clone(&core), self.token.clone());
            tokio::spawn(async move { serve(stream, &token, &core).await });
        }
    }
}
