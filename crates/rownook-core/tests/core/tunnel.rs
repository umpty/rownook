//! Through the real `ssh`, to a real `sshd` that runs as the same user, with keys and settings made for the test.

use crate::{login, places};
use rownook_core::session::{Problem, Session};
use rownook_core::tunnel::Tunnel;
use rownook_core::wire::mysql::{Login, MySql};
use rownook_core::wire::target::Endpoint;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn key(path: &Path, passphrase: &str) {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", passphrase, "-f"])
        .arg(path)
        .status()
        .expect("ssh-keygen");
    assert!(status.success());
}

/// Starts `sshd` and writes a configuration for `ssh` that names it `bastion`. Nothing of the user is read.
async fn start(directory: &Path) -> Server {
    key(&directory.join("host"), "");
    key(&directory.join("mine"), "");
    key(&directory.join("locked"), "opens it");
    let read = |name: &str| std::fs::read_to_string(directory.join(name)).expect("a key");
    let known = read("mine.pub") + &read("locked.pub");
    std::fs::write(directory.join("authorized"), known).expect("a file");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a port")
        .port();
    let place = directory.display();
    let settings = format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {place}/host\nAuthorizedKeysFile {place}/authorized\nPidFile none\nStrictModes no\nUsePAM no\nPasswordAuthentication no\n"
    );
    std::fs::write(directory.join("sshd"), settings).expect("a file");
    let host = read("host.pub");
    std::fs::write(
        directory.join("known"),
        format!("[127.0.0.1]:{port} {host}"),
    )
    .expect("a file");
    let common = format!(
        "HostName 127.0.0.1\nPort {port}\nIdentitiesOnly yes\nIdentityAgent none\nUserKnownHostsFile {place}/known\nGlobalKnownHostsFile none\n"
    );
    let config = format!(
        "Host bastion\nIdentityFile {place}/mine\n{common}\nHost locked\nIdentityFile {place}/locked\n{common}\nHost nobody\nIdentityFile {place}/host\n{common}"
    );
    std::fs::write(directory.join("config"), config).expect("a file");
    let program = ["/usr/sbin/sshd", "/usr/bin/sshd"]
        .into_iter()
        .find(|path| Path::new(path).exists())
        .expect("sshd is installed");
    let server = Command::new(program)
        .args(["-D", "-e", "-f"])
        .arg(directory.join("sshd"))
        .stderr(Stdio::null())
        .spawn()
        .expect("sshd starts");
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Server(server)
}

fn through(login: &Login, directory: &Path, host: &str) -> Login {
    let mut login = login.clone();
    if let Endpoint::Host { tunnel, .. } = &mut login.endpoint {
        *tunnel = Some(Tunnel {
            host: host.to_owned(),
            config: Some(directory.join("config")),
            ..Tunnel::default()
        });
    }
    login
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn goes_through_ssh() {
    let directory = tempfile::tempdir().unwrap();
    let _server = start(directory.path()).await;
    for place in places("m") {
        let direct = login(&place);
        let session = MySql::open(through(&direct, directory.path(), "bastion"))
            .await
            .unwrap();
        assert!(session.server().tunnel && !session.server().local);
        let session = Session::MySql(Box::new(session));
        assert_eq!(
            session.texts("SELECT 1").await.unwrap()[0][0].as_deref(),
            Some("1")
        );
        let (slow, ()) = tokio::join!(session.texts("SELECT SLEEP(20)"), async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            session.stop().await;
        });
        assert!(
            slow == Err(Problem::Stopped) || slow == Ok(vec![vec![Some("1".to_owned())]]),
            "{slow:?}"
        );
        session.close().await;

        let refused = MySql::open(through(&direct, directory.path(), "nobody"))
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("Permission denied"),
            "{refused}"
        );
        let mut nowhere = through(&direct, directory.path(), "bastion");
        if let Endpoint::Host { port, .. } = &mut nowhere.endpoint {
            *port = 1;
        }
        let refused = MySql::open(nowhere).await.unwrap_err();
        assert!(refused.to_string().contains("SSH: "), "{refused}");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn hands_over_the_questions_of_ssh() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let _server = start(directory.path()).await;
    let asker = directory.path().join("ask");
    std::fs::write(
        &asker,
        "#!/bin/sh\necho \"$1\" > \"$ASKED\"\necho opens it\n",
    )
    .unwrap();
    std::fs::set_permissions(&asker, std::fs::Permissions::from_mode(0o700)).unwrap();
    let heard = directory.path().join("heard");
    let mut login = through(&login(&places("m")[0]), directory.path(), "locked");
    if let Endpoint::Host {
        tunnel: Some(tunnel),
        ..
    } = &mut login.endpoint
    {
        tunnel.asker = [
            ("SSH_ASKPASS", asker.display().to_string()),
            ("SSH_ASKPASS_REQUIRE", "force".to_owned()),
            ("ASKED", heard.display().to_string()),
        ]
        .map(|(name, value)| (name.to_owned(), value))
        .to_vec();
    }
    MySql::open(login).await.unwrap();
    assert!(
        std::fs::read_to_string(heard)
            .unwrap()
            .contains("passphrase")
    );
}
