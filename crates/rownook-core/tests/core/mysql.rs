use crate::{login, mysqls, places};
use rownook_core::session::{Limit, Problem, Protection, Session};
use rownook_core::wire::mysql::MySql;
use rownook_core::wire::tls::Mode;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn signs_in_with_every_kind_of_password() {
    for place in places("m") {
        let root = Session::MySql(Box::new(MySql::open(login(&place)).await.unwrap()));
        if place.name.starts_with("maria") {
            for library in ["auth_ed25519", "auth_parsec"] {
                let _ = root.execute(&format!("INSTALL SONAME '{library}'")).await;
            }
        }
        let plugins = root
            .texts("SELECT plugin_name FROM information_schema.plugins WHERE plugin_type = 'AUTHENTICATION' AND plugin_status = 'ACTIVE'")
            .await
            .unwrap();
        let mut tried = 0;
        for plugin in plugins.iter().filter_map(|row| row[0].as_deref()) {
            // Statements about accounts know no letters of four bytes there, and store a question mark.
            let key = if place.name == "mysql5.7" {
                '\u{20ac}'
            } else {
                '\u{1f511}'
            };
            let password = &format!("s\u{e9}cr{key}t 'x' \\");
            let create = match plugin {
                "mysql_native_password" | "ed25519" | "parsec"
                    if place.name.starts_with("maria") =>
                {
                    format!(
                        "CREATE USER tried IDENTIFIED VIA {plugin} USING PASSWORD('s\u{e9}cr{key}t ''x'' \\\\')"
                    )
                }
                "mysql_native_password" | "caching_sha2_password" | "sha256_password" => {
                    format!(
                        "CREATE USER tried IDENTIFIED WITH {plugin} BY 's\u{e9}cr{key}t ''x'' \\\\'"
                    )
                }
                _ => continue,
            };
            for mode in [Mode::Offered, Mode::Off, Mode::Off] {
                if mode == Mode::Offered {
                    root.execute("DROP USER IF EXISTS tried").await.unwrap();
                    root.execute(&create).await.unwrap();
                }
                let mut login = login(&place);
                "tried".clone_into(&mut login.user);
                password.clone_into(&mut login.password);
                login.encryption.mode = mode;
                let session = MySql::open(login.clone()).await;
                let session = session.unwrap_or_else(|problem| {
                    panic!("{} {plugin} {mode:?}: {problem}", place.name)
                });
                session.close().await;
                login.password.push('x');
                let refused = MySql::open(login).await.unwrap_err();
                assert!(matches!(refused, Problem::Server { .. }), "{refused:?}");
                tried += 1;
            }
        }
        root.execute("DROP USER IF EXISTS tried").await.unwrap();
        println!("{} {:?} {tried}", place.name, root.server());
        assert!(tried > 0);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn says_whom_it_talks_to() {
    for place in places("m") {
        let mut login = login(&place);
        login.encryption.mode = Mode::Trusted;
        let fingerprint = match MySql::open(login.clone()).await {
            Err(Problem::Certificate { fingerprint, .. }) => fingerprint,
            // Never without a word: an old server cannot encrypt, or not in a way that is still used.
            Err(Problem::NoEncryption | Problem::Encryption { .. }) => {
                login.encryption.mode = Mode::Offered;
                let session = MySql::open(login).await.unwrap();
                assert_eq!(session.server().protection, Protection::Local);
                println!("{} without encryption", place.name);
                continue;
            }
            other => panic!("{}: {other:?}", place.name),
        };
        login.encryption.pinned = Some(fingerprint);
        let session = MySql::open(login.clone()).await.unwrap();
        assert!(matches!(session.server().protection, Protection::Pinned(_)));
        login.encryption.pinned = Some("00".to_owned());
        assert!(MySql::open(login.clone()).await.is_err());
        login.encryption.mode = Mode::Off;
        let session = MySql::open(login).await.unwrap();
        assert_eq!(session.server().protection, Protection::Local);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn stops_a_statement_on_the_server() {
    for (name, session) in mysqls().await {
        let session = Arc::new(Session::MySql(Box::new(session)));
        let running = Arc::clone(&session);
        let started = Instant::now();
        let slow = tokio::spawn(async move {
            running
                .texts("SELECT /* to be stopped */ COUNT(*) FROM information_schema.columns a, information_schema.columns b, information_schema.columns c")
                .await
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        session.stop().await;
        assert_eq!(slow.await.unwrap(), Err(Problem::Stopped), "{name}");
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        let left = session
            .texts("SELECT COUNT(*) FROM information_schema.processlist WHERE info LIKE '%/* to be stopped%' AND id <> CONNECTION_ID()")
            .await
            .unwrap();
        assert_eq!(left[0][0].as_deref(), Some("0"), "{name}");
    }
}

/// A stop that comes too late never hits the statement after it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_late_stop_hits_nobody() {
    for (name, session) in mysqls().await {
        let session = Arc::new(Session::MySql(Box::new(session)));
        for round in 0..40u64 {
            let running = Arc::clone(&session);
            let quick = tokio::spawn(async move { running.texts("SELECT SLEEP(0.01)").await });
            tokio::time::sleep(Duration::from_micros(round * 500)).await;
            session.stop().await;
            let _ = quick.await.unwrap();
            let next = session.texts("SELECT 1 + SLEEP(0.005)").await;
            assert_eq!(next, Ok(vec![vec![Some("1".to_owned())]]), "{name} {round}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn stops_reading_at_the_limit() {
    const MANY: &str = "SELECT a.ordinal_position, REPEAT('x', 100) FROM information_schema.columns a, information_schema.columns b LIMIT 3000000";
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        let limit = Limit {
            rows: 5000,
            bytes: usize::MAX,
            may_stop: true,
        };
        let started = Instant::now();
        let results = session.results(MANY, limit).await.unwrap();
        println!("{name}: {:?}", started.elapsed());
        assert_eq!(results[0].len(), 5000, "{name}");
        assert!(results[0].outcome.cut, "{name}");
        assert_eq!(
            session.texts("SELECT 7").await.unwrap()[0][0].as_deref(),
            Some("7")
        );
        let exact = session
            .results("SELECT 1 UNION ALL SELECT 2", Limit { rows: 2, ..limit })
            .await
            .unwrap();
        assert!(!exact[0].outcome.cut, "{name}: nothing was left out");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn reads_values_larger_than_a_packet() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        for size in [0xFF_FFFF - 5, 0xFF_FFFF - 4, 0xFF_FFFF, 40_000_000] {
            session
                .execute("SET GLOBAL max_allowed_packet = 67108864")
                .await
                .unwrap();
            let fresh = session
                .texts(&format!("SELECT LENGTH(REPEAT('x', {size}))"))
                .await
                .unwrap();
            if fresh[0][0].is_none() {
                continue;
            }
            let results = session
                .results(
                    &format!("SELECT REPEAT('ab', {size} DIV 2), 'end'"),
                    Limit::EVERYTHING,
                )
                .await
                .unwrap();
            let cell = results[0].rows[0].cell(0, 0).unwrap();
            assert_eq!(cell.len(), size / 2 * 2, "{name}");
            assert!(cell.chunks(2).all(|pair| pair == b"ab"), "{name}");
            assert_eq!(results[0].rows[0].cell(0, 1), Some(&b"end"[..]), "{name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn reads_a_million_rows_quickly() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        let started = Instant::now();
        let results = session
            .results("SELECT a.ordinal_position, b.column_name, 12.50, NOW() FROM information_schema.columns a, information_schema.columns b LIMIT 1000000", Limit::EVERYTHING)
            .await
            .unwrap();
        let count = results[0].len();
        let size: usize = results[0]
            .rows
            .iter()
            .map(rownook_core::value::Rows::size)
            .sum();
        println!(
            "{name}: {count} rows, {size} bytes in {:?}",
            started.elapsed()
        );
    }
}

/// Somebody who no longer waits leaves half an answer behind. Nobody reads it as the answer to something else.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_forgotten_statement_closes_the_connection() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        let slow = session.texts("SELECT SLEEP(1), 'old'");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), slow)
                .await
                .is_err()
        );
        assert!(!session.is_alive(), "{name}");
        let next = session.texts("SELECT 'new'").await;
        assert!(
            matches!(next, Err(Problem::Lost { .. })),
            "{name}: {next:?}"
        );
    }
}
