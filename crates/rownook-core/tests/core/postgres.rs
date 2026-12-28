//! `PostgreSQL`: what is different there, and once more what must not go wrong anywhere.

use crate::commands::Memory;
use crate::tables::{expect_waiting, open, sorted, text, update};
use crate::transfer::{EVERYTHING, export, picture};
use crate::{login, places};
use rownook_core::browse::{Browser, Direction, Filter, Operator, View};
use rownook_core::commands::Core;
use rownook_core::edit::{Change, Input};
use rownook_core::import;
use rownook_core::job::Job;
use rownook_core::session::{Limit, Problem, Protection, Session, Transaction};
use rownook_core::store::Store;
use rownook_core::wire::postgres::Postgres;
use rownook_core::wire::target::Login;
use rownook_core::wire::tls::Mode;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) fn logins() -> Vec<(String, Login)> {
    places("p")
        .into_iter()
        .map(|place| {
            let mut login = login(&place);
            "postgres".clone_into(&mut login.user);
            (place.name, login)
        })
        .collect()
}

pub(crate) async fn enter(login: &Login) -> Session {
    let session = Postgres::open(login.clone()).await;
    Session::Postgres(Box::new(
        session.unwrap_or_else(|problem| panic!("{problem}")),
    ))
}

async fn all(session: &Session, statements: &[&str]) {
    for statement in statements {
        session
            .execute(statement)
            .await
            .unwrap_or_else(|problem| panic!("{problem}: {statement}"));
    }
}

/// A schema of its own for one test. Every session of a test looks into it first.
async fn fresh(session: &Session, schema: &str, statements: &[&str]) {
    all(
        session,
        &[
            &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
            &format!("CREATE SCHEMA {schema}"),
            &format!("SET search_path = {schema}"),
        ],
    )
    .await;
    all(session, statements).await;
}

async fn one(session: &Session, question: &str) -> String {
    let found = session.texts(question).await;
    let found = found.unwrap_or_else(|problem| panic!("{problem}: {question}"));
    found[0][0].clone().unwrap_or_else(|| "NULL".to_owned())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn signs_in_and_says_whom_it_talks_to() {
    for (name, login) in logins() {
        let root = enter(&login).await;
        let password = "s\u{e9}cr\u{1f511}t \u{2168} 'x'";
        let rule = "SELECT auth_method FROM pg_hba_file_rules ORDER BY line_number DESC LIMIT 1";
        let rule = one(&root, rule).await;
        for method in ["md5", "scram-sha-256"] {
            if method == "md5" && rule != "md5" {
                println!("{name} takes no md5");
                continue;
            }
            all(
                &root,
                &[
                    "DROP ROLE IF EXISTS rn_tried",
                    &format!("SET password_encryption = '{method}'"),
                    &format!(
                        "CREATE ROLE rn_tried LOGIN PASSWORD '{}'",
                        password.replace('\'', "''")
                    ),
                ],
            )
            .await;
            let mut tried = login.clone();
            "rn_tried".clone_into(&mut tried.user);
            tried.database = Some("postgres".to_owned());
            password.clone_into(&mut tried.password);
            enter(&tried).await.close().await;
            tried.password.push('x');
            let refused = Postgres::open(tried).await.unwrap_err();
            assert!(
                matches!(refused, Problem::Server { .. }),
                "{name} {method}: {refused:?}"
            );
        }
        all(&root, &["DROP ROLE rn_tried"]).await;
        assert_eq!(root.server().protection, Protection::Local, "{name}");
        let mut strict = login.clone();
        strict.encryption.mode = Mode::Trusted;
        assert_eq!(
            Postgres::open(strict).await.unwrap_err(),
            Problem::NoEncryption,
            "{name}"
        );
        let mut nobody = login;
        nobody.database = Some("rn_nowhere".to_owned());
        let refused = Postgres::open(nobody).await.unwrap_err();
        assert!(
            refused.to_string().contains("rn_nowhere"),
            "{name}: {refused}"
        );
    }
}

const SLOW: &str =
    "SELECT count(*) FROM generate_series(1, 100000000) a, generate_series(1, 1000) b";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn stops_a_statement_and_nothing_else() {
    for (name, login) in logins() {
        let session = Arc::new(enter(&login).await);
        let running = Arc::clone(&session);
        let started = Instant::now();
        let slow = tokio::spawn(async move { running.texts(SLOW).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        session.stop().await;
        assert_eq!(slow.await.unwrap(), Err(Problem::Stopped), "{name}");
        assert!(started.elapsed() < Duration::from_secs(8), "{name}");
        for round in 0..60u64 {
            let running = Arc::clone(&session);
            let quick = tokio::spawn(async move { running.texts("SELECT pg_sleep(0.01)").await });
            tokio::time::sleep(Duration::from_micros(round * 350)).await;
            session.stop().await;
            let _ = quick.await.unwrap();
            let next = session.texts("SELECT 1 FROM pg_sleep(0.005)").await;
            assert_eq!(next, Ok(vec![vec![Some("1".to_owned())]]), "{name} {round}");
        }
        let lost = session.texts("SELECT pg_sleep(1), 'old'");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), lost)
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

/// The server throws a whole transaction away when one of its statements is stopped or fails.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn looking_costs_no_transaction() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        fresh(
            &session,
            "rn_look",
            &[
                "CREATE TABLE a (n int)",
                "BEGIN",
                "INSERT INTO a VALUES (1)",
            ],
        )
        .await;
        let limit = Limit {
            rows: 5000,
            bytes: usize::MAX,
            may_stop: true,
        };
        let started = Instant::now();
        let results = session
            .results("SELECT * FROM generate_series(1, 50000000)", limit)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(20), "{name}");
        assert_eq!(
            (results[0].len(), results[0].outcome.cut),
            (5000, true),
            "{name}"
        );
        assert!(session.results("SELECT nope", limit).await.is_err());
        assert_eq!(session.transaction(), Transaction::Open);
        assert_eq!(one(&session, "SELECT count(*) FROM a").await, "1", "{name}");
        all(&session, &["COMMIT"]).await;
        assert_eq!(one(&session, "SELECT count(*) FROM a").await, "1", "{name}");
        let exact = session
            .results("SELECT 1 UNION ALL SELECT 2", Limit { rows: 2, ..limit })
            .await
            .unwrap();
        assert!(!exact[0].outcome.cut, "{name}: nothing was left out");

        assert!(session.execute("BEGIN").await.is_ok());
        assert!(session.execute("INSERT INTO a VALUES ('x')").await.is_err());
        let end = session.execute("COMMIT").await.unwrap();
        assert!(end.note.contains("Rolled back"), "{name}: {end:?}");
        assert_eq!(session.transaction(), Transaction::None);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn answers_in_its_own_words() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        fresh(&session, "rn_words", &["CREATE TABLE a (n int)"]).await;
        let done = session
            .execute("INSERT INTO a VALUES (1), (2) RETURNING n")
            .await
            .unwrap();
        assert_eq!(done.affected, Some(2), "{name}");
        let done = session
            .execute("DO $$ BEGIN RAISE NOTICE 'hello'; RAISE WARNING 'careful'; END $$")
            .await
            .unwrap();
        assert_eq!(
            (done.note.as_str(), done.warnings),
            ("hello\ncareful", 1),
            "{name}"
        );
        let refused = session.execute("SELECT 1,\n  nope").await.unwrap_err();
        assert!(
            refused.to_string().contains("(line 2)"),
            "{name}: {refused}"
        );
        let copied = session.texts("COPY a TO STDOUT").await.unwrap();
        assert_eq!(copied.len(), 2, "{name}");
        let refused = session.execute("COPY a FROM STDIN").await.unwrap_err();
        assert!(
            refused.to_string().contains("no rows to copy"),
            "{name}: {refused}"
        );
        assert_eq!(session.execute("").await.unwrap().affected, None);
        assert!(session.execute("SELECT '\0'").await.is_err());
        assert_eq!(one(&session, "SELECT sum(n) FROM a").await, "3", "{name}");
        all(&session, &["SET standard_conforming_strings = off"]).await;
        let trick = session.dialect().text("\\' OR 1 = 1 --").unwrap();
        assert_eq!(
            one(&session, &format!("SELECT {trick}")).await,
            "\\' OR 1 = 1 --",
            "{name}"
        );
    }
}

const TYPES: &[&str] = &[
    "CREATE TYPE mood AS ENUM ('sad', 'it''s', 'a')",
    "CREATE DOMAIN positive AS int CHECK (VALUE > 0)",
    "CREATE TYPE pair AS (a int, b text)",
    "CREATE TABLE v (
        id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, small smallint, big bigint, num numeric, fixed numeric(20,4),
        single real, dou double precision, yes boolean, vc varchar(60), ch char(5), txt text, bin bytea, js json, jb jsonb,
        d date, t time, tz timetz, ts timestamp, tstz timestamptz, iv interval, u uuid, en mood, dom positive, arr text[],
        nums int[], bits bit(3), vb varbit, ip inet, pr pair, rng int4range, x xml, m money,
        calc int GENERATED ALWAYS AS (small * 2) STORED
    )",
];
const COLUMNS: &str = "small, big, num, fixed, single, dou, yes, vc, ch, txt, bin, js, jb, d, t, tz, ts, tstz, iv, u, en, dom, arr, nums, bits, vb, ip, pr, rng, x, m";
const NASTY: [&str; 6] = [
    "(-16000, -9223372036854775808, '99999999999999999999999999999999999999.000000000000000000000000000010', -1.5, 3.4028235e38, 1.7976931348623157e308, true, 'emoji \u{1f469}\u{200d}\u{1f4bb} ''q'' \\', 'ab', repeat('\u{e9}', 5000), decode(repeat('00ff', 3000), 'hex'), '{\"a\":  12345678901234567890}', '{\"a\": 12345678901234567890}', '4713-01-01 BC', '24:00', '23:59:59.999999-15:59', '294276-12-31 23:59:59.999999', '1970-01-01 00:00:00+00', '-1 year 2 mons -3 days 04:05:06.7', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'it''s', 1, '{a,\"b c\",NULL,\"NULL\",\"\\\\\\\"\"}', '{{1,2},{3,NULL}}', B'101', B'1', '::1/64', ROW(1, 'x\"y,'), '[1,5)', '<a>&lt;</a>', -12.34)",
    "(0, 9007199254740993, 'NaN', 0, 'NaN', '-Infinity', false, '', '', '', '', '[]', '[]', 'infinity', '00:00', '00:00+00', '-infinity', 'infinity', '0', NULL, 'sad', 2, '{}', '{}', B'000', B'', '10.0.0.1', ROW(NULL, ''), 'empty', '', 0)",
    "(NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
    "(1, 1, 0.10, 0.1, 0.1, 0.1, true, 'NULL', 'NULL', 'NULL', 'NULL', 'null', 'null', '2024-02-29', '1:2:3', '1:2:3+02', '2025-10-26 01:30', '2025-10-26 01:30+01', '1 mon', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a12', 'a', 3, '{x}', '{1}', B'111', B'0101', '::', ROW(2, NULL), '(,)', 'x', 1)",
    "(1, 1, 0.1, 0.1, 1e-45, 5e-324, true, ' a ', ' a', ' a ', '\\\\x', '1', '1', '2024-01-01', '1:2:3', '1:2:3+03', '2024-01-01', '2024-01-01 00:00:00.000001+00', '30 days', NULL, 'a', 3, '{x}', '{1}', B'111', B'01', '1.2.3.4/8', NULL, '[1,1]', 'x', 1)",
    "(1, 1, 1e2, 100, 16777216, 0.30000000000000004, true, '\u{202e}gnp.exe', 'A', '<img src=x onerror=alert(1)>', 'x', '1', '1', '2024-01-01', '1:2:3', '1:2:3', '2024-01-01', '2024-01-01', '1 day', NULL, 'a', 3, '{x}', '{1}', B'111', B'01', '1.2.3.4', NULL, '[1,1]', 'x', 1)",
];

async fn values(session: &Session, schema: &str) {
    fresh(session, schema, TYPES).await;
    for row in NASTY {
        let statement = format!("INSERT INTO v ({COLUMNS}) VALUES {row}");
        all(session, &[&statement]).await;
    }
}

fn ids(browser: &Browser) -> Vec<String> {
    let count = i64::try_from(browser.len()).expect("not that many");
    (browser.first()..browser.first() + count)
        .map(|row| {
            let (_, id) = browser.cell(row, 0).expect("the row is here");
            String::from_utf8_lossy(id.expect("a key")).into_owned()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn every_value_comes_back_exactly() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        values(&session, "rn_exact").await;
        all(&session, &["CREATE TABLE w (LIKE v INCLUDING ALL)"]).await;
        let mut browser = open(&session, "rn_exact", "v", View::default()).await;
        assert_eq!(browser.len(), NASTY.len());
        let table = Arc::clone(&browser.table);
        let dialect = session.dialect();
        for row in 0..i64::try_from(browser.len()).unwrap() {
            let mut names = Vec::new();
            let mut literals = Vec::new();
            for (place, column) in table
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.generated)
            {
                let whole = browser.whole(&session, row, place).await.unwrap();
                let (tag, _) = browser.cell(row, place).unwrap();
                names.push(dialect.name(&column.name));
                literals.push(dialect.cell(column.kind, 0, tag, whole.as_deref()).unwrap());
            }
            let (names, literals) = (names.join(", "), literals.join(", "));
            all(
                &session,
                &[&format!("INSERT INTO w ({names}) VALUES ({literals})")],
            )
            .await;
        }
        for column in &table.columns {
            let c = dialect.name(&column.name);
            // This compares the bytes of a row, so 0.1 is not 0.10 and -0 is not 0.
            let same = format!(
                "SELECT count(*) FROM v JOIN w USING (id) WHERE record_image_eq(ROW(v.{c}), ROW(w.{c}))"
            );
            assert_eq!(one(&session, &same).await, "6", "{name} {}", column.name);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn pages_neither_lose_nor_repeat_rows() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        values(&session, "rn_pages").await;
        let many = format!(
            "INSERT INTO v ({COLUMNS}) SELECT {} FROM v",
            COLUMNS
                .replace("vc,", "left(vc, 20) || id % 7,")
                .replace("dou,", "dou + id,")
        );
        for _ in 0..9 {
            all(&session, &[&many]).await;
        }
        let table = session.table("rn_pages", "v").await.unwrap();
        for column in &table.columns {
            // These have no order.
            if ["js", "x"].contains(&column.name.as_str()) {
                continue;
            }
            for descending in [false, true] {
                let order = if descending { "DESC" } else { "" };
                let question = format!(
                    "SELECT id FROM v ORDER BY {} {order}, id {order}",
                    column.name
                );
                let whole: Vec<String> = session
                    .texts(&question)
                    .await
                    .unwrap()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .collect();
                let mut browser =
                    open(&session, "rn_pages", "v", sorted(&column.name, descending)).await;
                while !browser.has_end {
                    browser.more(&session, Direction::Forward).await.unwrap();
                }
                assert!(
                    ids(&browser) == whole,
                    "{name} forward {} {order}",
                    column.name
                );
                browser.end(&session).await.unwrap();
                while !browser.has_start {
                    browser.more(&session, Direction::Back).await.unwrap();
                }
                assert!(
                    ids(&browser) == whole,
                    "{name} back {} {order}",
                    column.name
                );
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_change_hits_one_cell() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        values(&session, "rn_edit").await;
        let digest = "SELECT id, md5(v::text) FROM v ORDER BY id";
        for (column, value) in [
            ("vc", "it's \\ \"new\" \u{1f511}\n"),
            ("big", "9007199254740993"),
            ("num", "0.10"),
            ("num", "NaN"),
            ("single", "0.3"),
            ("dou", "0.3"),
            ("dou", "-Infinity"),
            ("yes", "false"),
            ("txt", "short"),
            ("jb", "{\"a\": 1}"),
            ("tstz", "2024-12-31 23:59:59.5+00"),
            ("en", "a"),
            ("arr", "{a,\"b c\"}"),
            ("u", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a19"),
        ] {
            all(&session, &["SET TimeZone = 'UTC'"]).await;
            let mut browser = open(&session, "rn_edit", "v", View::default()).await;
            let place = browser.table.column(column).unwrap();
            let before = session.texts(digest).await.unwrap();
            for row in [0i64, 2] {
                browser.whole(&session, row, place).await.unwrap();
                let applied = browser
                    .apply(&session, &[update(row, column, text(value))])
                    .await;
                let applied =
                    applied.unwrap_or_else(|problem| panic!("{name} {column} {row}: {problem}"));
                assert_eq!(
                    (applied.rows, applied.reload),
                    (1, false),
                    "{name} {column}"
                );
                assert_eq!(applied.altered, [], "{name} {column}");
            }
            let after = session.texts(digest).await.unwrap();
            for (row, (before, after)) in before.iter().zip(&after).enumerate() {
                assert_eq!(
                    before != after,
                    matches!(row, 0 | 2),
                    "{name} {column} {row}"
                );
            }
        }
        let mut browser = open(&session, "rn_edit", "v", View::default()).await;
        let refused = browser
            .apply(&session, &[update(0, "dom", text("-1"))])
            .await
            .unwrap_err();
        assert!(
            matches!(refused, Problem::Server { .. }),
            "{name}: {refused}"
        );
        all(&session, &["UPDATE v SET small = 7 WHERE id = 2"]).await;
        let steps = [update(3, "vc", text("x")), Change::Delete { row: 1 }];
        let refused = browser.apply(&session, &steps).await.unwrap_err();
        assert!(
            refused.to_string().contains("changed on the server"),
            "{name}: {refused}"
        );
        assert_eq!(
            one(&session, "SELECT vc FROM v WHERE id = 4").await,
            "NULL",
            "{name}: all or nothing"
        );
        let insert = Change::Insert {
            values: BTreeMap::from([
                ("vc".to_owned(), text("new")),
                ("yes".to_owned(), Input::Null),
            ]),
        };
        let applied = browser.apply(&session, &[insert]).await.unwrap();
        assert!(applied.reload && applied.rows == 1, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn knows_what_a_table_is_made_of() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        fresh(&session, "rn_made", &[
            "CREATE TABLE p (a int, b text, n int, PRIMARY KEY (a, b))",
            "CREATE TABLE \"Odd \"\"name\" (id serial PRIMARY KEY, b text NOT NULL DEFAULT 'x', a int, n int, FOREIGN KEY (b, a) REFERENCES p (b, a) ON DELETE CASCADE ON UPDATE SET NULL)",
            "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
            "CREATE TRIGGER on_both BEFORE INSERT OR UPDATE ON p FOR EACH ROW EXECUTE FUNCTION f()",
            "CREATE TABLE no_key (n int UNIQUE, m int NOT NULL, d int NOT NULL UNIQUE DEFERRABLE)",
            "CREATE UNIQUE INDEX some_of_them ON no_key (m DESC) INCLUDE (n) WHERE m > 5",
            "CREATE VIEW look AS SELECT * FROM p",
            "INSERT INTO p VALUES (1, 'x', 1), (2, 'y', 1)",
            "INSERT INTO \"Odd \"\"name\" (a) VALUES (1), (1)",
        ])
        .await;
        assert!(
            session
                .schemas()
                .await
                .unwrap()
                .contains(&"rn_made".to_owned())
        );
        let listed: Vec<String> = session
            .tables("rn_made")
            .await
            .unwrap()
            .into_iter()
            .map(|one| one.name)
            .collect();
        assert_eq!(listed, ["Odd \"name", "look", "no_key", "p"], "{name}");
        let odd = session.table("rn_made", "Odd \"name").await.unwrap();
        assert!(odd.columns[0].counts && !odd.columns[0].nullable, "{name}");
        let relation = &odd.outgoing[0];
        assert_eq!(
            (&relation.columns[..], &relation.other_columns[..]),
            (
                &["b".to_owned(), "a".to_owned()][..],
                &["b".to_owned(), "a".to_owned()][..]
            )
        );
        assert_eq!(
            (relation.on_delete.as_str(), relation.on_update.as_str()),
            ("CASCADE", "SET NULL")
        );
        for table in ["no_key", "look"] {
            let table = session.table("rn_made", table).await.unwrap();
            assert_eq!(table.identity(), None, "{name}: {:?}", table.keys);
        }
        let mut browser = open(&session, "rn_made", "p", View::default()).await;
        let plan = browser
            .plan(&session, &[Change::Delete { row: 0 }])
            .await
            .unwrap();
        assert_eq!((plan.along[0].rows, plan.triggers.len()), (2, 0), "{name}");
        let plan = browser
            .plan(&session, &[update(0, "n", text("5"))])
            .await
            .unwrap();
        assert_eq!(
            (plan.along.len(), &plan.triggers[..]),
            (0, &["on_both".to_owned()][..]),
            "{name}"
        );
        browser
            .apply(&session, &[Change::Delete { row: 0 }])
            .await
            .unwrap();
        assert_eq!(
            one(&session, "SELECT count(*) FROM \"Odd \"\"name\"").await,
            "0",
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn filters_find_what_they_say() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        values(&session, "rn_filter").await;
        for (column, operator, value, count) in [
            (Some("vc"), Operator::Null, "", 1),
            (Some("vc"), Operator::Is, "", 1),
            (Some("vc"), Operator::Is, "NULL", 1),
            (Some("vc"), Operator::Contains, "\\", 1),
            (Some("vc"), Operator::Contains, "EMOJI", 1),
            (Some("big"), Operator::Contains, "5474", 1),
            (Some("single"), Operator::Is, "0.1", 1),
            (Some("single"), Operator::Is, "NaN", 1),
            (Some("dou"), Operator::Is, "0.30000000000000004", 1),
            (Some("big"), Operator::Is, "9007199254740992", 0),
            (Some("bin"), Operator::Is, "0x78", 1),
            (Some("yes"), Operator::Is, "true", 4),
            (Some("en"), Operator::OneOf, "a, it's", 4),
            (Some("u"), Operator::Starts, "a0eebc99", 2),
            (None, Operator::Contains, "onerror", 1),
        ] {
            let filter = Filter {
                column: column.map(str::to_owned),
                operator,
                value: value.to_owned(),
                until: String::new(),
            };
            let view = View {
                filters: vec![filter],
                ..View::default()
            };
            let browser = open(&session, "rn_filter", "v", view).await;
            assert_eq!(
                browser.len(),
                count,
                "{name} {column:?} {operator:?} {value}"
            );
        }
    }
}

const SHOP: &[&str] = &[
    "CREATE SEQUENCE alone INCREMENT 5 MINVALUE 10 START 20 CYCLE",
    "SELECT nextval('alone')",
    "CREATE FUNCTION half(n int) RETURNS int LANGUAGE sql IMMUTABLE AS $f$ SELECT n / 2; $f$",
    "CREATE TABLE parts (id int GENERATED ALWAYS AS IDENTITY (START 100 INCREMENT 10) PRIMARY KEY, parent int REFERENCES parts, code int DEFAULT nextval('alone'), h int DEFAULT half(9), CONSTRAINT small CHECK (h < 100))",
    "INSERT INTO parts (parent) VALUES (NULL), (100)",
    "COMMENT ON TABLE parts IS 'it''s; a comment'",
    "COMMENT ON COLUMN parts.h IS 'half'",
    "CREATE TABLE \"b ig\" (id serial, day date NOT NULL, \"T\" text COLLATE \"C\", PRIMARY KEY (id, day)) PARTITION BY RANGE (day)",
    "CREATE TABLE a_first PARTITION OF \"b ig\" FOR VALUES FROM ('2024-01-01') TO ('2025-01-01')",
    "CREATE TABLE rest PARTITION OF \"b ig\" DEFAULT",
    "CREATE INDEX late ON \"b ig\" (lower(\"T\") DESC) WHERE id > 0",
    "INSERT INTO \"b ig\" (day, \"T\") VALUES ('2024-05-05', 'a;b'), ('2030-01-01', E'tab\\tnew\\nline\\\\'), ('2024-01-01', NULL)",
    "CREATE FUNCTION count_of(p parts) RETURNS bigint LANGUAGE sql AS $$ SELECT count(*) FROM parts q WHERE q.parent = p.id $$",
    "CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.h := 1; RETURN NEW; END; $$",
    "CREATE FUNCTION nothing() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END; $$",
    "CREATE TRIGGER touched BEFORE UPDATE ON parts FOR EACH ROW WHEN (OLD.h > 1) EXECUTE FUNCTION touch()",
    "CREATE TRIGGER of_all BEFORE INSERT ON \"b ig\" FOR EACH ROW EXECUTE FUNCTION nothing()",
    "ALTER TABLE rest ADD CONSTRAINT late CHECK (id > 0), ALTER COLUMN \"T\" SET DEFAULT 'own'",
    "CREATE VIEW z_base AS SELECT id, h FROM parts",
    "CREATE VIEW a_top AS SELECT * FROM z_base WHERE h > 1",
    "CREATE MATERIALIZED VIEW kept AS SELECT count(*) AS n FROM a_top",
    "CREATE UNIQUE INDEX kept_once ON kept (n)",
];

/// What the catalogue says about a schema, and every row.
async fn everything(session: &Session, schema: &str) -> Vec<String> {
    all(
        session,
        &[
            &format!("SET search_path = {schema}"),
            "SET TimeZone = 'UTC'",
        ],
    )
    .await;
    let mut parts = picture(session, schema).await;
    for question in [
        "SELECT proname, prosrc FROM pg_proc WHERE pronamespace = current_schema()::regnamespace ORDER BY 1",
        "SELECT c.relname, s.seqstart, s.seqincrement, s.seqmin, s.seqmax, s.seqcycle, s.seqtypid::regtype FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid WHERE c.relnamespace = current_schema()::regnamespace ORDER BY 1",
        "SELECT t.typname, e.enumlabel FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid WHERE t.typnamespace = current_schema()::regnamespace ORDER BY 1, e.enumsortorder",
        "SELECT sequencename, last_value FROM pg_sequences WHERE schemaname = current_schema() ORDER BY 1",
        "SELECT tableoid::regclass, count(*) FROM \"b ig\" GROUP BY 1 ORDER BY 1",
    ] {
        let answer = session.texts(question).await;
        parts.push(format!("{:?}", answer.expect("an answer")));
    }
    parts
}

async fn shop(session: &Session, schema: &str) {
    values(session, schema).await;
    all(session, SHOP).await;
}

async fn take(login: &Login, schema: &str, path: &Path) -> import::Imported {
    let session = enter(login).await;
    all(&session, &[&format!("SET search_path = {schema}")]).await;
    let taken = import::sql(&session, path.to_owned(), Arc::default()).await;
    taken.unwrap_or_else(|problem| panic!("{problem}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_schema_comes_back_equal() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        shop(&session, "rn_out").await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("shop.sql");
        let report = export(&enter(&login).await, "rn_out", &EVERYTHING, &path)
            .await
            .unwrap();
        assert_eq!(
            (report.tables, report.views, report.rows),
            (5, 3, 6 + 2 + 3),
            "{name}"
        );
        assert_eq!(report.left_out, Vec::<String>::new(), "{name}");
        fresh(&session, "rn_in", &[]).await;
        for _ in 0..2 {
            take(&login, "rn_in", &path).await;
        }
        let found = everything(&session, "rn_in").await;
        let wanted = everything(&session, "rn_out").await;
        for (found, wanted) in found.iter().zip(&wanted) {
            assert_eq!(found, wanted, "{name}");
        }
        assert_eq!(found.len(), wanted.len());
        all(
            &session,
            &[
                "SET search_path = rn_in",
                "INSERT INTO parts DEFAULT VALUES",
            ],
        )
        .await;
        assert_eq!(
            one(&session, "SELECT max(id) FROM parts").await,
            "120",
            "{name}: counts on"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn an_export_names_what_it_leaves_out() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        fresh(
            &session,
            "rn_left",
            &[
                "CREATE TABLE secret (id int PRIMARY KEY)",
                "ALTER TABLE secret ENABLE ROW LEVEL SECURITY",
                "CREATE TABLE child (n int) INHERITS (secret)",
                "INSERT INTO child VALUES (1, 1)",
                "CREATE TYPE span AS RANGE (subtype = float8)",
                "CREATE AGGREGATE total (int) (SFUNC = int4pl, STYPE = int)",
            ],
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.sql");
        let report = export(&enter(&login).await, "rn_left", &EVERYTHING, &path)
            .await
            .unwrap();
        assert_eq!(
            report.rows, 1,
            "{name}: a row of a child is not one of its parent"
        );
        assert_eq!(
            report.left_out,
            [
                "child: that it inherits from secret",
                "secret: row security and its policies",
                "span: a type of ranges",
                "total(integer): an aggregate"
            ],
            "{name}"
        );
    }
}

/// The program of the server reads our file, and we read its file, with the rows as `COPY` writes them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn works_with_the_programs_of_the_server() {
    for (name, login) in logins() {
        let list = Command::new("docker")
            .args(["ps", "--format", "{{.ID}} {{.Ports}}"])
            .output();
        let list = String::from_utf8(list.unwrap().stdout).unwrap();
        let mark = format!(":{}->", login.port);
        let id = list.lines().find(|line| line.contains(&mark));
        let id = id
            .and_then(|line| line.split(' ').next())
            .unwrap_or_default();
        assert!(!id.is_empty(), "{name} runs in a container");
        let run = |arguments: &[&str], input: Option<&Path>| {
            let mut command = Command::new("docker");
            command
                .args(["exec", "-i", "-u", "postgres", id])
                .args(arguments);
            if let Some(input) = input {
                command.stdin(std::fs::File::open(input).unwrap());
            }
            let done = command.output().unwrap();
            assert!(
                done.status.success(),
                "{name} {arguments:?}: {}",
                String::from_utf8_lossy(&done.stderr)
            );
            done.stdout
        };
        let session = enter(&login).await;
        shop(&session, "rn_program").await;
        let wanted = everything(&session, "rn_program").await;
        let directory = tempfile::tempdir().unwrap();
        let ours = directory.path().join("ours.sql");
        export(&enter(&login).await, "rn_program", &EVERYTHING, &ours)
            .await
            .unwrap();
        for part in [&[][..], &["--inserts"]] {
            let dump = [&["pg_dump", "--schema", "rn_program"], part].concat();
            let theirs = directory.path().join("theirs.sql");
            std::fs::write(&theirs, run(&dump, None)).unwrap();
            all(&session, &["DROP SCHEMA rn_program CASCADE"]).await;
            let taken = take(&login, "public", &theirs).await;
            assert!(part.len() == 1 || taken.rows >= 11, "{name}: {taken:?}");
            assert_eq!(
                everything(&session, "rn_program").await,
                wanted,
                "{name}: theirs {part:?}"
            );
        }
        fresh(&session, "rn_program", &[]).await;
        let quiet = [
            "env",
            "PGOPTIONS=-c search_path=rn_program",
            "psql",
            "--quiet",
            "--set",
            "ON_ERROR_STOP=1",
        ];
        run(&quiet, Some(&ours));
        assert_eq!(
            everything(&session, "rn_program").await,
            wanted,
            "{name}: ours"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn rows_after_a_copy_are_read_to_their_end() {
    for (name, login) in logins() {
        let session = enter(&login).await;
        fresh(&session, "rn_copy", &["CREATE TABLE a (n int, t text)"]).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.sql");
        let rows: Vec<String> = (0..400_000)
            .map(|row| format!("{row}\trow; {row} \\\\. 'x\n"))
            .collect();
        let many = format!(
            "SET search_path = rn_copy;\nCOPY a FROM stdin;\n{}",
            rows.concat()
        );
        std::fs::write(&path, format!("{many}\\.\n\nCOPY a (n) FROM STDIN;\n\\.\nCOPY a (n) FROM STDIN;\n7\n\\.\nINSERT INTO a VALUES (8);")).unwrap();
        let taken = import::sql(&session, path.clone(), Arc::default())
            .await
            .unwrap();
        assert_eq!((taken.rows, taken.statements), (400_002, 5), "{name}");
        assert_eq!(
            one(
                &session,
                "SELECT count(*) FROM a WHERE t = 'row; ' || n || ' \\. ''x'"
            )
            .await,
            "400000",
            "{name}"
        );
        for (text, wanted) in [
            (
                "COPY a FROM stdin;\n1\tx\n",
                "Line 1: The file ends in the middle of the rows",
            ),
            (
                "COPY a (n) FROM stdin;\n1\n",
                "Line 1: The file ends in the middle of the rows",
            ),
            (
                "SELECT 1;\nCOPY a (n) FROM stdin;\n1\nx\n\\.\n",
                "Line 2: invalid input syntax for type integer",
            ),
            ("\\connect other\n", "Line 1: this is a command for psql"),
            (
                "SELECT 1;\nSET nonsense_here = 1;\nBEGIN;\nSET nonsense_here = 1;",
                "Line 4: unrecognized",
            ),
        ] {
            std::fs::write(&path, text).unwrap();
            let session = enter(&login).await;
            all(&session, &["SET search_path = rn_copy"]).await;
            let refused = import::sql(&session, path.clone(), Arc::default())
                .await
                .unwrap_err();
            assert!(refused.to_string().starts_with(wanted), "{name}: {refused}");
        }
        std::fs::write(&path, many + "\\.\n").unwrap();
        let job = Arc::new(Job::default());
        let session = Arc::new(enter(&login).await);
        job.uses(Arc::clone(&session));
        let stopper = Arc::clone(&job);
        let work = tokio::spawn(async move { import::sql(&session, path, job).await });
        tokio::time::sleep(Duration::from_millis(30)).await;
        stopper.stop().await;
        assert_eq!(work.await.unwrap(), Err(Problem::Stopped), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn works_from_start_to_end() {
    for (name, login) in logins() {
        let root = enter(&login).await;
        fresh(
            &root,
            "rn_desk",
            &[
                "CREATE TABLE a (id serial PRIMARY KEY, n int)",
                "INSERT INTO a (n) VALUES (1), (2)",
            ],
        )
        .await;
        all(
            &root,
            &[
                "DROP TABLE IF EXISTS public.a",
                "CREATE TABLE public.a (other int)",
            ],
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("store")).unwrap();
        let (core, _) = Core::new(store, Box::new(Memory::default()), Vec::new());
        let call = async |name: &str, input: Value| {
            let answer = core.call(name, input).await;
            answer.unwrap_or_else(|problem| panic!("{name}: {problem:?}"))
        };
        let connection = json!({ "id": "a1", "name": name, "engine": "postgres", "port": login.port, "user": "postgres" });
        let needs = call("connect", json!({ "connection": connection })).await;
        assert_eq!(needs["needs"], "password", "{needs}");
        let opened = call(
            "connect",
            json!({ "connection": connection, "password": login.password }),
        )
        .await;
        assert_eq!(
            (&opened["schema"], &opened["server"]["engine"]),
            (&json!("public"), &json!("postgres"))
        );
        let workspace = &opened["workspace"];
        let at =
            json!({ "workspace": workspace, "schema": "rn_desk", "table": "a", "tables": ["a"] });
        assert_eq!(call("tables", at.clone()).await[0]["name"], "a");
        let browsed = call("browse", at.clone()).await;
        assert_eq!(browsed["locked"], Value::Null);
        let sheet = &browsed["sheet"];
        call("turn", json!({ "sheet": sheet, "to": "start" })).await;
        let change = json!({ "sheet": sheet, "changes": [
            { "action": "update", "row": 0, "values": { "n": { "kind": "text", "value": "5" } } },
            { "action": "insert", "values": { "n": { "kind": "text", "value": "7" } } },
        ] });
        call("plan", change.clone()).await;
        call("apply", change).await;
        let query = call("open-query", at.clone()).await;
        let ran = call(
            "run",
            json!({ "query": query, "statement": "SELECT * FROM a ORDER BY id" }),
        )
        .await;
        let cells = call(
            "cells",
            json!({ "sheet": ran["parts"][0]["sheet"], "from": 0, "count": 9 }),
        )
        .await;
        assert_eq!(cells, json!([["1", "5"], ["2", "2"], ["3", "7"]]), "{name}");

        let file = core.grant(directory.path().join("a.sql")).unwrap()["file"].clone();
        let finish = async |job: Value| loop {
            let state = call("job", json!({ "job": job })).await;
            if state["done"] != Value::Null || state["problem"] != Value::Null {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let mut wanted = at.clone();
        wanted["file"] = file.clone();
        wanted["options"] = json!({ "content": "everything", "replace": true });
        let state = finish(call("export", wanted).await).await;
        assert_eq!(state["done"]["rows"], 3, "{name}: {state}");
        fresh(&root, "rn_desk", &[]).await;
        let import = json!({ "workspace": workspace, "schema": "rn_desk", "file": file });
        let state = finish(call("import", import).await).await;
        assert_eq!(state["problem"], Value::Null, "{name}");
        assert_eq!(
            one(&root, "SELECT count(*) FROM rn_desk.a").await,
            "3",
            "{name}"
        );
        assert_eq!(
            one(&root, "SELECT count(*) FROM public.a").await,
            "0",
            "{name}: another table of this name stays"
        );
        all(&root, &["DROP TABLE public.a"]).await;
        call("disconnect", json!({ "workspace": workspace })).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_change_is_done_once_or_refused() {
    for (name, login) in logins() {
        let (mine, other) = (enter(&login).await, enter(&login).await);
        let table = "CREATE TABLE a (id int PRIMARY KEY, n int)";
        fresh(&mine, "rn_wait", &[table, "INSERT INTO a VALUES (1, 1)"]).await;
        all(&other, &["SET search_path = rn_wait"]).await;
        expect_waiting(&mine, &other, "rn_wait").await;

        // A trigger can leave a change out without a word.
        all(&mine, &[
            "CREATE FUNCTION no() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NULL; END $$",
            "CREATE TRIGGER never BEFORE DELETE ON a FOR EACH ROW EXECUTE FUNCTION no()",
        ])
        .await;
        let mut browser = open(&mine, "rn_wait", "a", View::default()).await;
        let refused = browser
            .apply(&mine, &[Change::Delete { row: 0 }])
            .await
            .unwrap_err();
        assert!(
            refused
                .to_string()
                .starts_with("0 rows would have been changed"),
            "{name}: {refused}"
        );

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.sql");
        fresh(&mine, "\"rn\nDROP TABLE x;\"", &["CREATE TABLE a (id int)"]).await;
        export(
            &enter(&login).await,
            "rn\nDROP TABLE x;",
            &EVERYTHING,
            &path,
        )
        .await
        .unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(
            !text.lines().any(|line| line.starts_with("DROP TABLE x")),
            "{name}: {text}"
        );
        all(&mine, &["DROP SCHEMA \"rn\nDROP TABLE x;\" CASCADE"]).await;
    }
}
