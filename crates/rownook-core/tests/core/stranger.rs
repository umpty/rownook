//! A server that is not what it says, played here byte by byte. These tests run everywhere.

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rownook_core::session::{Limit, Problem, Protection, Result, Session};
use rownook_core::wire::mysql::{Login, MySql};
use rownook_core::wire::postgres::Postgres;
use rownook_core::wire::target::Endpoint;
use rownook_core::wire::tls::{Encryption, Mode};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

const OK: &[u8] = &[0, 0, 0, 2, 0, 0, 0];

fn packet(sequence: u8, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len())
        .expect("a short packet")
        .to_le_bytes();
    [&length[..3], &[sequence], payload].concat()
}

/// What `MySQL` says first. `tls` offers encryption.
fn greeting(tls: bool) -> Vec<u8> {
    let capabilities: u32 = 0x00FF_F7FF | if tls { 1 << 11 } else { 0 };
    let bits = capabilities.to_le_bytes();
    let mut payload = b"\x0a8.4.0\0\x07\0\0\0abcdefgh\0".to_vec();
    payload.extend_from_slice(&bits[..2]);
    payload.extend_from_slice(&[45, 2, 0]);
    payload.extend_from_slice(&bits[2..]);
    payload.push(21);
    payload.extend_from_slice(&[0; 10]);
    payload.extend_from_slice(b"ijklmnopqrst\0mysql_native_password\0");
    packet(0, &payload)
}

async fn hear(stream: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let mut head = [0; 4];
    if stream.read_exact(&mut head).await.is_err() {
        return Vec::new();
    }
    let length = u32::from_le_bytes([head[0], head[1], head[2], 0]);
    let mut payload = vec![0; usize::try_from(length).expect("a length")];
    let _ = stream.read_exact(&mut payload).await;
    payload
}

fn login(port: u16) -> Login {
    Login {
        endpoint: Endpoint::Host {
            host: "127.0.0.1".to_owned(),
            port,
            tunnel: None,
        },
        port,
        user: "someone".to_owned(),
        password: "marker".to_owned(),
        database: None,
        encryption: Encryption {
            mode: Mode::Off,
            authorities: None,
            pinned: None,
        },
        timeout: Duration::from_secs(5),
    }
}

/// Signs somebody in, answers the first statement of the program, and the next one with `answer`.
async fn play(mut stream: impl AsyncRead + AsyncWrite + Unpin, answer: Vec<u8>) -> Vec<u8> {
    hear(&mut stream).await;
    stream
        .write_all(&packet(2, OK))
        .await
        .expect("somebody listens");
    hear(&mut stream).await;
    stream
        .write_all(&packet(1, OK))
        .await
        .expect("somebody listens");
    hear(&mut stream).await;
    let _ = stream.write_all(&answer).await;
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(300), stream.read_to_end(&mut rest)).await;
    rest
}

/// What the program makes of an answer, and what it said after that.
async fn answered(answer: Vec<u8>) -> (Result<usize>, Vec<u8>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("somebody comes");
        stream
            .write_all(&greeting(false))
            .await
            .expect("somebody listens");
        play(stream, answer).await
    });
    let session = Session::MySql(Box::new(MySql::open(login(port)).await.expect("a session")));
    let results = session.results("SELECT 1", Limit::EVERYTHING).await;
    let count = results.map(|results| {
        results
            .iter()
            .map(rownook_core::session::ResultSet::len)
            .sum()
    });
    (count, server.await.expect("no panic"))
}

fn column() -> Vec<u8> {
    let mut payload = b"\x03def\0\0\0\x01a\0\x0c".to_vec();
    payload.extend_from_slice(&[45, 0, 40, 0, 0, 0, 253, 0, 0, 0, 0, 0]);
    payload
}

#[tokio::test]
async fn gives_no_file_to_a_server_that_asks_for_one() {
    let mut answer = packet(1, b"\xfb/etc/passwd");
    answer.extend_from_slice(&packet(3, OK));
    let (result, said) = answered(answer).await;
    assert!(
        matches!(&result, Err(Problem::Refused { message }) if message.contains("file")),
        "{result:?}"
    );
    assert_eq!(said, packet(2, b""), "an empty file and nothing else");
}

#[tokio::test]
async fn survives_answers_that_make_no_sense() {
    let start = [
        packet(1, &[1]),
        packet(2, &column()),
        packet(3, &[0xFE, 0, 0, 2, 0]),
    ]
    .concat();
    let after = |rest: &[u8]| [&start[..], rest].concat();
    for (name, answer) in [
        ("nothing", Vec::new()),
        ("an empty packet", packet(1, b"")),
        ("half a packet", packet(1, &[1])[..3].to_vec()),
        ("no columns", packet(1, &[0xFC, 0, 0])),
        ("too many columns", packet(1, &[0xFD, 0xFF, 0xFF, 0xFF])),
        (
            "a column cut off",
            [packet(1, &[1]), packet(2, b"\x03de")].concat(),
        ),
        (
            "no end after the columns",
            [packet(1, &[1]), packet(2, &column()), packet(3, OK)].concat(),
        ),
        (
            "a cell longer than its packet",
            after(&packet(4, &[0xFD, 0xFF, 0xFF, 0xFF, 1])),
        ),
        (
            "a cell longer than everything",
            after(&packet(4, b"\xfe\xff\xff\xff\xff\xff\xff\xff\xff")),
        ),
        ("a row without its cell", after(&packet(4, b""))),
        ("a refusal that is cut off", packet(1, &[0xFF])),
    ] {
        let (result, _) = answered(answer).await;
        assert!(result.is_err(), "{name}: {result:?}");
    }
    let (result, _) = answered(after(
        &[packet(4, b"\x01x"), packet(5, &[0xFE, 0, 0, 2, 0])].concat(),
    ))
    .await;
    assert_eq!(result, Ok(1), "the honest answer");
}

#[tokio::test]
async fn refuses_a_greeting_that_is_none() {
    for greeting in [
        &b"HTTP/1.1 400 Bad Request\r\n\r\n"[..],
        b"\x05\0\0\0\x0a8.4",
        b"\x01\0\0\0\x09",
        b"SSH-2.0-x\r\n",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(greeting).await.unwrap();
        });
        let mut login = login(port);
        login.timeout = Duration::from_millis(500);
        assert!(MySql::open(login).await.is_err());
        server.await.unwrap();
    }
    let blocked = packet(0, b"\xff\x6a\x04Host is not allowed");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&blocked).await.unwrap();
    });
    let refused = MySql::open(login(port)).await.unwrap_err();
    assert_eq!(refused.to_string(), "Host is not allowed");
}

/// The encryption of a server with a certificate for `name`, and the authority of its own that signed it.
fn secured(name: &str) -> (TlsAcceptor, Vec<u8>) {
    let mut authority = CertificateParams::new(Vec::new()).expect("parameters");
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().expect("a key");
    let authority = CertifiedIssuer::self_signed(authority, key).expect("an authority");
    let key = KeyPair::generate().expect("a key");
    let certificate = CertificateParams::new(vec![name.to_owned()])
        .and_then(|params| params.signed_by(&key, &authority))
        .expect("a certificate");
    let secret = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![certificate.der().clone()], secret)
        .expect("a configuration");
    let acceptor = TlsAcceptor::from(Arc::new(config));
    (acceptor, authority.pem().into_bytes())
}

/// A server with a certificate for `name`. Returns the port and the authority.
async fn encrypted(name: &str, extra: &'static [u8]) -> (u16, Vec<u8>) {
    let (acceptor, authority) = secured(name);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.write_all(&[&greeting(true), extra].concat()).await;
            hear(&mut stream).await;
            if let Ok(mut stream) = acceptor.accept(stream).await {
                hear(&mut stream).await;
                let _ = stream.write_all(&packet(3, OK)).await;
                hear(&mut stream).await;
                let _ = stream.write_all(&packet(1, OK)).await;
                hear(&mut stream).await;
            }
        }
    });
    (port, authority)
}

/// A server that encrypts, whose certificate nobody signed, and that asks for the password in plain text.
async fn nosy(hello: Vec<u8>, question: Vec<u8>) -> (u16, tokio::task::JoinHandle<Vec<u8>>) {
    let (acceptor, _) = secured("other.example.com");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let heard = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("somebody comes");
        let mut heard = vec![0; 4096];
        // MySQL speaks first, PostgreSQL waits for the wish to encrypt.
        if hello == b"S" {
            let _ = stream.read(&mut heard[..8]).await;
        }
        stream.write_all(&hello).await.expect("somebody listens");
        if hello != b"S" {
            hear(&mut stream).await;
        }
        let mut stream = acceptor.accept(stream).await.expect("it is encrypted");
        let _ = stream.read(&mut heard).await;
        stream.write_all(&question).await.expect("somebody listens");
        let length = stream.read(&mut heard).await.unwrap_or(0);
        heard.truncate(length);
        heard
    });
    (port, heard)
}

#[tokio::test]
async fn gives_no_plain_password_to_a_server_nobody_vouches_for() {
    let (port, heard) = nosy(greeting(true), packet(3, b"\xfemysql_clear_password\0")).await;
    let mut wanted = login(port);
    wanted.encryption.mode = Mode::Offered;
    let refused = MySql::open(wanted).await.unwrap_err();
    assert!(refused.to_string().contains("plain text"), "{refused}");
    assert_eq!(heard.await.unwrap(), b"");

    let (port, heard) = nosy(b"S".to_vec(), message(b'R', &[0, 0, 0, 3])).await;
    let mut wanted = login(port);
    wanted.encryption.mode = Mode::Offered;
    let refused = Postgres::open(wanted).await.unwrap_err();
    assert!(refused.to_string().contains("plain text"), "{refused}");
    assert_eq!(heard.await.unwrap(), b"");
}

#[tokio::test]
async fn believes_only_a_certificate_with_the_right_name() {
    let (port, authority) = encrypted("127.0.0.1", b"").await;
    let mut wanted = login(port);
    wanted.encryption.mode = Mode::Trusted;
    let refused = MySql::open(wanted.clone()).await.unwrap_err();
    assert!(
        matches!(refused, Problem::Certificate { .. }),
        "{refused:?}"
    );
    wanted.encryption.authorities = Some(authority);
    let session = MySql::open(wanted.clone()).await.unwrap();
    assert!(matches!(
        session.server().protection,
        Protection::Verified(_)
    ));

    let (port, authority) = encrypted("other.example.com", b"").await;
    let mut wrong = login(port);
    wrong.encryption.mode = Mode::Trusted;
    wrong.encryption.authorities = Some(authority);
    let refused = MySql::open(wrong.clone()).await.unwrap_err();
    assert!(
        matches!(refused, Problem::Certificate { .. }),
        "{refused:?}"
    );
    for file in [
        &b""[..],
        b"no certificate",
        b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    ] {
        wrong.encryption.authorities = Some(file.to_vec());
        assert!(matches!(
            MySql::open(wrong.clone()).await,
            Err(Problem::Refused { .. })
        ));
    }
}

#[tokio::test]
async fn refuses_text_before_the_encryption() {
    let (port, authority) = encrypted("127.0.0.1", b"\x07\0\0\x01\0\0\0\x02\0\0\0").await;
    let mut login = login(port);
    login.encryption.mode = Mode::Trusted;
    login.encryption.authorities = Some(authority);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let refused = MySql::open(login).await.unwrap_err();
    assert!(matches!(refused, Problem::Garbled { .. }), "{refused:?}");
}

#[tokio::test]
async fn no_encryption_is_never_a_surprise() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&greeting(false)).await.unwrap();
        hear(&mut stream).await
    });
    let mut login = login(port);
    login.encryption.mode = Mode::Trusted;
    assert_eq!(MySql::open(login).await.unwrap_err(), Problem::NoEncryption);
    assert_eq!(
        server.await.unwrap(),
        b"",
        "not even the name of the user was sent"
    );
}

#[tokio::test]
async fn a_password_in_plain_text_needs_a_known_server() {
    for (mode, is_told) in [(Mode::Offered, false), (Mode::Trusted, true)] {
        let mut authority = None;
        let port = if is_told {
            // Trusting it is what the other test does. Here only the answer counts.
            let (port, pem) = encrypted("127.0.0.1", b"").await;
            authority = Some(pem);
            port
        } else {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                stream.write_all(&greeting(false)).await.unwrap();
                hear(&mut stream).await;
                let _ = stream.write_all(&packet(2, b"\xfedialog\0")).await;
                hear(&mut stream).await;
            });
            port
        };
        let mut login = login(port);
        login.encryption.mode = mode;
        login.encryption.authorities = authority;
        let result = MySql::open(login).await;
        assert_eq!(result.is_ok(), is_told, "{result:?}");
    }
}

/// An address of this machine that is not a loopback address, so that a server there is nobody the program knows.
fn own_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback()).then_some(address)
}

#[tokio::test]
async fn gives_no_sealed_password_to_a_server_nobody_vouches_for() {
    let Some(address) = own_address() else {
        return;
    };
    let listener = TcpListener::bind((address, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&greeting(false)).await.unwrap();
        hear(&mut stream).await;
        let switch = [&b"\xfecaching_sha2_password\0"[..], b"ijklmnopqrst\0"].concat();
        stream.write_all(&packet(2, &switch)).await.unwrap();
        hear(&mut stream).await;
        stream.write_all(&packet(4, &[1, 4])).await.unwrap();
        hear(&mut stream).await;
        let key = [&[1][..], include_bytes!("test-public-key.pem")].concat();
        stream.write_all(&packet(6, &key)).await.unwrap();
        hear(&mut stream).await
    });
    let mut wanted = login(0);
    wanted.endpoint = Endpoint::Host {
        host: address.to_string(),
        port,
        tunnel: None,
    };
    wanted.port = port;
    let result = MySql::open(wanted).await;
    let heard = server.await.unwrap();
    assert_eq!(
        heard, b"",
        "the password was sent sealed to a stranger: {result:?}"
    );
    let refused = result.unwrap_err().to_string();
    assert!(
        refused.contains("Turn encryption on, or connect by SSH"),
        "{refused}"
    );
}

fn message(letter: u8, body: &[u8]) -> Vec<u8> {
    let length = u32::try_from(body.len() + 4).expect("a short message");
    [&[letter], &length.to_be_bytes()[..], body].concat()
}

/// A server that speaks like `PostgreSQL`: `start` answers the first message, and `answer` the first statement.
async fn postgres(start: Vec<u8>, answer: Vec<u8>) -> (Result<usize>, Vec<u8>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("an address").port();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("somebody comes");
        let mut heard = vec![0; 4096];
        let _ = stream.read(&mut heard).await;
        let _ = stream.write_all(&start).await;
        let length = stream.read(&mut heard).await.unwrap_or(0);
        heard.truncate(length);
        let _ = stream.write_all(&answer).await;
        let _ = stream.shutdown().await;
        heard
    });
    let mut login = login(port);
    login.timeout = Duration::from_secs(2);
    let count = async {
        let session = Session::Postgres(Box::new(Postgres::open(login).await?));
        let results = session.results("SELECT 1", Limit::EVERYTHING).await?;
        Ok(results
            .iter()
            .map(rownook_core::session::ResultSet::len)
            .sum())
    };
    let count = count.await;
    (count, server.await.expect("no panic"))
}

fn welcome() -> Vec<u8> {
    [
        message(b'R', &[0; 4]),
        message(b'S', b"server_version\x0018.1\0"),
        message(b'K', &[0, 0, 0, 1, 0, 0, 0, 2]),
        message(b'Z', b"I"),
    ]
    .concat()
}

#[tokio::test]
async fn survives_a_postgres_that_makes_no_sense() {
    let columns = message(
        b'T',
        b"\0\x01a\0\0\0\0\0\0\0\0\0\0\x19\xff\xff\xff\xff\xff\xff\0\0",
    );
    let bytes = message(
        b'T',
        b"\0\x01a\0\0\0\0\0\0\0\0\0\0\x11\xff\xff\xff\xff\xff\xff\0\0",
    );
    let end = [message(b'C', b"SELECT 1\0"), message(b'Z', b"I")].concat();
    let after = |head: &[u8], rest: &[u8]| [head, rest, &end].concat();
    for (name, answer) in [
        ("nothing", Vec::new()),
        ("a length too small", vec![b'D', 0, 0, 0, 3]),
        ("a length too large", vec![b'D', 0xFF, 0xFF, 0xFF, 0xFF]),
        ("half a message", vec![b'D', 0, 0, 0, 9, 1]),
        (
            "a row without columns",
            after(b"", &message(b'D', &[0, 1, 0, 0, 0, 0])),
        ),
        (
            "a row with too many cells",
            after(&columns, &message(b'D', &[0, 2, 0, 0, 0, 0])),
        ),
        (
            "a cell longer than its row",
            after(&columns, &message(b'D', &[0, 1, 0, 0, 0, 9, 1])),
        ),
        (
            "bytes that are none",
            after(&bytes, &message(b'D', b"\0\x01\0\0\0\x03\\xg")),
        ),
        ("a column cut off", after(b"", &message(b'T', b"\0\x01a"))),
        (
            "another encoding",
            after(b"", &message(b'S', b"client_encoding\0LATIN1\0")),
        ),
        ("an unknown message", after(b"", &message(b'?', b""))),
    ] {
        let (result, _) = postgres(welcome(), answer).await;
        assert!(result.is_err(), "{name}: {result:?}");
    }
    let (result, _) = postgres(
        welcome(),
        after(&columns, &message(b'D', &[0, 1, 0, 0, 0, 1, b'x'])),
    )
    .await;
    assert_eq!(result, Ok(1), "the honest answer");
}

#[tokio::test]
async fn gives_no_password_to_a_postgres_that_proves_nothing() {
    let challenge = message(b'R', b"\0\0\0\x0br=another,s=AAAA,i=4096");
    let offer = message(b'R', b"\0\0\0\x0aSCRAM-SHA-256\0\0");
    let old = message(b'S', b"server_version\x009.6.1\0");
    for (name, start, answer) in [
        ("the answer to another question", offer.clone(), challenge),
        ("no proof at all", offer, welcome()),
        (
            "a way nobody knows",
            message(b'R', &[0, 0, 0, 7]),
            Vec::new(),
        ),
        (
            "only a longer way",
            message(b'R', b"\0\0\0\x0aSCRAM-SHA-512\0\0"),
            Vec::new(),
        ),
        (
            "an old version",
            [message(b'R', &[0; 4]), old, message(b'Z', b"I")].concat(),
            Vec::new(),
        ),
        (
            "no database",
            b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec(),
            Vec::new(),
        ),
    ] {
        let (result, said) = postgres(start, answer).await;
        assert!(result.is_err(), "{name}: {result:?}");
        assert!(!said.windows(6).any(|part| part == b"marker"), "{name}");
    }
}
