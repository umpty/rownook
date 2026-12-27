use crate::mysqls;
use rownook_core::browse::{Browser, Direction, Filter, Operator, Sort, View};
use rownook_core::edit::{Change, Input, Verb};
use rownook_core::session::{Limit, Problem, Session};
use std::collections::BTreeMap;
use std::sync::Arc;

/// A database of its own for one test, with everything that programs like this one get wrong.
pub(crate) async fn fresh(session: &Session, schema: &str, statements: &[&str]) {
    session
        .execute(&format!("DROP DATABASE IF EXISTS {schema}"))
        .await
        .expect("the server answers");
    session
        .execute(&format!("CREATE DATABASE {schema}"))
        .await
        .expect("the server answers");
    session
        .execute(&format!("USE {schema}"))
        .await
        .expect("the server answers");
    for statement in statements {
        session
            .execute(statement)
            .await
            .unwrap_or_else(|problem| panic!("{problem}: {statement}"));
    }
}

pub(crate) async fn open(session: &Session, schema: &str, table: &str, view: View) -> Browser {
    let table = Arc::new(
        session
            .table(schema, table)
            .await
            .expect("the table is there"),
    );
    let mut browser = Browser::new(session.dialect(), table, view).expect("the view makes sense");
    browser.start(session).await.expect("the first page");
    browser
}

pub(crate) fn sorted(column: &str, descending: bool) -> View {
    View {
        sort: vec![Sort {
            column: column.to_owned(),
            descending,
        }],
        ..View::default()
    }
}

const VALUES: &str = "CREATE TABLE v (
    id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
    big BIGINT NULL, ubig BIGINT UNSIGNED NULL, dec_ DECIMAL(65,30) NULL, flo FLOAT NULL, dou DOUBLE NULL,
    bits BIT(10) NULL, tiny TINYINT(1) NULL, vc VARCHAR(40) NULL, long_ LONGTEXT NULL, bin BINARY(16) NULL,
    blo LONGBLOB NULL, js JSON NULL, d DATE NULL, t TIME(6) NULL, dt DATETIME(6) NULL, ts TIMESTAMP(6) NULL,
    y YEAR NULL, en ENUM('b','a','it''s') NULL, st SET('x','y') NULL, latin VARCHAR(20) CHARACTER SET latin1 NULL,
    calc INT AS (tiny + 1) VIRTUAL
) DEFAULT CHARSET utf8mb4";

const NASTY: [&str; 8] = [
    "(-9223372036854775808, 18446744073709551615, -99999999999999999999999999999999999.999999999999999999999999999999, 3.4028234e38, 1.7976931348623157e308, b'1111111111', 1, 'emoji \u{1f469}\u{200d}\u{1f4bb} \\'q\\' \\\\ \\n', REPEAT('\u{e9}', 5000), 0x000102030405060708090A0B0C0D0E0F, REPEAT(0x00FF, 5000), '{\"a\": 12345678901234567890}', '0000-00-00', '-838:59:59.000000', '0000-00-00 00:00:00', '1970-01-01 00:00:01', 1901, 'it''s', 'x,y', '\u{e9}')",
    "(9223372036854775807, 0, 0.000000000000000000000000000001, 0.1, 0.1, b'0', 0, '', '', 0x00000000000000000000000000000000, '', '[]', '9999-12-31', '00:00:00.000001', '9999-12-31 23:59:59.999999', '2038-01-19 03:14:07.999999', 2155, 'b', '', '')",
    "(NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
    "(0, 9007199254740993, -0.0, -0e0, -0e0, b'101', -128, 'NULL', 'NULL', NULL, 0x4E554C4C, 'null', '2024-00-00', '838:59:59', '2024-02-29 12:00:00', '2025-10-26 01:30:00', 0, 'a', 'y', ' ')",
    "(1, 1, 1, 1.17549435e-38, 5e-324, b'1', 1, ' a ', ' a ', 0xFF, 0xFF, '\"x\"', '2024-01-01', '1:2:3', '2024-01-01', '2024-01-01', 2024, 'a', 'x', 'a')",
    "(1, 1, 1, 16777216, 0.30000000000000004, b'1', 1, 'A', 'A', 0xFF, 0xFF, '{}', '2024-01-01', '1:2:3', '2024-01-01', '2024-01-01', 2024, 'a', 'x', 'A')",
    "(1, 1, 1, 8388609.5, 123456789.123456789, b'1', 1, '\\0\\Z\\r', 'x', 0xFF, 0xFF, '{}', '2024-01-01', '1:2:3', '2024-01-01', '2024-01-01', 2024, 'a', 'x', 'a')",
    "(-1, 1, 12.5, 1e-10, 1e22, b'1', 1, '\u{202e}gnp.exe', '<img src=x onerror=alert(1)>', 0xFF, 0xFF, '{}', '2024-01-01', '1:2:3', '2024-01-01', '2024-01-01', 2024, 'a', 'x', 'a')",
];

pub(crate) async fn values(session: &Session, schema: &str) {
    fresh(session, schema, &["SET sql_mode = ''", VALUES]).await;
    for row in NASTY {
        session
            .execute(&format!("INSERT INTO v (big, ubig, dec_, flo, dou, bits, tiny, vc, long_, bin, blo, js, d, t, dt, ts, y, en, st, latin) VALUES {row}"))
            .await
            .unwrap_or_else(|problem| panic!("{problem}: {row}"));
    }
}

/// Every cell of every row is written into a second table. The server finds no difference.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn every_value_comes_back_exactly() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        values(&session, "rn_exact").await;
        session.execute("CREATE TABLE w LIKE v").await.unwrap();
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
                let width = usize::try_from(column.length.unwrap_or(0)).unwrap();
                names.push(dialect.name(&column.name));
                literals.push(
                    dialect
                        .cell(column.kind, width, tag, whole.as_deref())
                        .unwrap(),
                );
            }
            session
                .execute(&format!(
                    "INSERT INTO w ({}) VALUES ({})",
                    names.join(", "),
                    literals.join(", ")
                ))
                .await
                .unwrap();
        }
        for column in &table.columns {
            let c = dialect.name(&column.name);
            let same = session
                .texts(&format!("SELECT COUNT(*) FROM v JOIN w USING (id) WHERE CAST(v.{c} AS BINARY) <=> CAST(w.{c} AS BINARY) AND v.{c} <=> w.{c}"))
                .await
                .unwrap();
            assert_eq!(same[0][0].as_deref(), Some("8"), "{name} {}", column.name);
        }
    }
}

/// Going through a table page by page gives the same rows as reading it at once, in every order and both ways.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn pages_neither_lose_nor_repeat_rows() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        values(&session, "rn_pages").await;
        for _ in 0..9 {
            session
                .execute("INSERT INTO v (big, ubig, dec_, flo, dou, bits, tiny, vc, long_, bin, blo, js, d, t, dt, ts, y, en, st, latin) SELECT big, ubig, dec_, flo * 0.7, dou * 0.7, bits, tiny, CONCAT(LEFT(vc, 20), id MOD 7), NULL, bin, NULL, NULL, d, t, dt, ts, y, en, st, latin FROM v")
                .await
                .unwrap();
        }
        let table = session.table("rn_pages", "v").await.unwrap();
        for column in &table.columns {
            for descending in [false, true] {
                let order = if descending { "DESC" } else { "" };
                let whole = session
                    .texts(&format!(
                        "SELECT id FROM v ORDER BY {} {order}, id {order}",
                        column.name
                    ))
                    .await
                    .unwrap();
                let whole: Vec<String> = whole
                    .into_iter()
                    .map(|row| row[0].clone().unwrap())
                    .collect();
                let mut browser =
                    open(&session, "rn_pages", "v", sorted(&column.name, descending)).await;
                while !browser.has_end {
                    browser.more(&session, Direction::Forward).await.unwrap();
                }
                let ids = |browser: &Browser| -> Vec<String> {
                    let count = i64::try_from(browser.len()).unwrap();
                    (browser.first()..browser.first() + count)
                        .map(|row| {
                            String::from_utf8(browser.cell(row, 0).unwrap().1.unwrap().to_vec())
                                .unwrap()
                        })
                        .collect()
                };
                assert_eq!(
                    ids(&browser),
                    whole,
                    "{name} forward {} {order}",
                    column.name
                );
                browser.end(&session).await.unwrap();
                while !browser.has_start {
                    browser.more(&session, Direction::Back).await.unwrap();
                }
                assert_eq!(ids(&browser), whole, "{name} back {} {order}", column.name);
            }
        }
    }
}

pub(crate) fn text(value: &str) -> Input {
    Input::Text(value.to_owned())
}

pub(crate) fn update(row: i64, column: &str, input: Input) -> Change {
    Change::Update {
        row,
        values: BTreeMap::from([(column.to_owned(), input)]),
    }
}

/// Somebody else changes the row and has not finished. The change waits, and then sees what became of the row.
pub(crate) async fn expect_waiting(mine: &Session, other: &Session, schema: &str) {
    let mut browser = open(mine, schema, "a", View::default()).await;
    other
        .execute("START TRANSACTION")
        .await
        .expect("the server answers");
    other
        .execute("UPDATE a SET n = 9 WHERE id = 1")
        .await
        .expect("the server answers");
    let steps = [update(0, "n", text("5"))];
    let (applied, ()) = tokio::join!(browser.apply(mine, &steps), async {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        other.execute("COMMIT").await.expect("the server answers");
    });
    let refused = applied.expect_err("the row was changed");
    assert!(
        refused.to_string().contains("changed on the server"),
        "{refused}"
    );
    let left = other
        .texts("SELECT n FROM a")
        .await
        .expect("the server answers");
    assert_eq!(left, [[Some("9".to_owned())]]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn waits_for_somebody_who_changes_the_same_row() {
    let others = mysqls().await;
    for ((_, mine), (_, other)) in mysqls().await.into_iter().zip(others) {
        let mine = Session::MySql(Box::new(mine));
        let other = Session::MySql(Box::new(other));
        let table = "CREATE TABLE a (id INT PRIMARY KEY, n INT) ENGINE=InnoDB";
        fresh(&mine, "rn_wait", &[table, "INSERT INTO a VALUES (1, 1)"]).await;
        other.execute("USE rn_wait").await.unwrap();
        expect_waiting(&mine, &other, "rn_wait").await;
    }
}

/// Each cell of each row is changed to what another row holds, and nothing else moves.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_change_hits_one_cell() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        values(&session, "rn_edit").await;
        let digest = "SELECT id, SHA2(CONCAT_WS('|', big, ubig, dec_, flo + 0e0, dou, bits + 0, tiny, vc, long_, HEX(bin), HEX(blo), js, d, t, dt, ts, y, en + 0, st, latin), 256) FROM v ORDER BY id";
        for (column, value) in [
            ("vc", "it's \\ \"new\" \u{1f511}\n"),
            ("big", "9007199254740993"),
            ("dec_", "0.1"),
            ("flo", "0.3"),
            ("dou", "0.3"),
            ("bits", "0000000111"),
            ("long_", "short"),
            ("js", "{\"a\": 1}"),
            ("dt", "2024-12-31 23:59:59.5"),
            ("en", "b"),
        ] {
            let before = session.texts(digest).await.unwrap();
            let mut browser = open(&session, "rn_edit", "v", View::default()).await;
            let place = browser.table.column(column).unwrap();
            for row in [0i64, 2] {
                browser.whole(&session, row, place).await.unwrap();
                let applied = browser
                    .apply(&session, &[update(row, column, text(value))])
                    .await
                    .unwrap_or_else(|problem| panic!("{name} {column} {row}: {problem}"));
                assert_eq!(applied.rows, 1);
                assert_eq!(applied.altered, [], "{name} {column}");
                assert!(!applied.reload);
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
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn refuses_what_was_changed_by_somebody_else() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        fresh(
            &session,
            "rn_conflict",
            &[
                "CREATE TABLE a (id INT PRIMARY KEY, n INT, b LONGTEXT) ENGINE=InnoDB",
                "INSERT INTO a VALUES (1, 1, REPEAT('x', 3000)), (2, 2, 'y'), (3, 3, 'z')",
            ],
        )
        .await;
        let mut browser = open(&session, "rn_conflict", "a", View::default()).await;
        session
            .execute("UPDATE a SET n = 10 WHERE id = 1")
            .await
            .unwrap();
        session.execute("DELETE FROM a WHERE id = 2").await.unwrap();
        let steps = [update(2, "n", text("30")), update(0, "n", text("5"))];
        let refused = browser.apply(&session, &steps).await.unwrap_err();
        assert!(
            refused.to_string().contains("changed on the server"),
            "{name}: {refused}"
        );
        let refused = browser
            .apply(&session, &[Change::Delete { row: 1 }])
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("no longer there"),
            "{name}: {refused}"
        );
        let refused = browser
            .apply(&session, &[Change::Delete { row: 0 }])
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("changed on the server"),
            "{name}: {refused}"
        );
        let left = session.texts("SELECT n FROM a ORDER BY id").await.unwrap();
        assert_eq!(
            left,
            [[Some("10".to_owned())], [Some("3".to_owned())]],
            "{name}: all or nothing"
        );

        let mut browser = open(&session, "rn_conflict", "a", View::default()).await;
        let refused = browser
            .apply(&session, &[update(0, "b", text("cut"))])
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("only the start"),
            "{name}: {refused}"
        );
        browser.whole(&session, 0, 2).await.unwrap();
        session
            .execute("UPDATE a SET b = CONCAT(b, 'end') WHERE id = 1")
            .await
            .unwrap();
        let refused = browser
            .apply(&session, &[update(0, "b", text("cut"))])
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("changed on the server"),
            "{name}: {refused}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_table_without_a_key_is_only_read() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        fresh(
            &session,
            "rn_nokey",
            &[
                "CREATE TABLE a (n INT, UNIQUE (n))",
                "INSERT INTO a VALUES (1), (NULL), (NULL)",
                "CREATE TABLE b (n INT PRIMARY KEY)",
                "INSERT INTO b VALUES (1)",
                "CREATE VIEW c AS SELECT * FROM b",
            ],
        )
        .await;
        for table in ["a", "c"] {
            let mut browser = open(&session, "rn_nokey", table, View::default()).await;
            assert_eq!(browser.identity, None, "{name} {table}");
            assert!(
                browser
                    .apply(&session, &[update(0, "n", text("5"))])
                    .await
                    .is_err()
            );
            assert!(
                browser
                    .apply(&session, &[Change::Delete { row: 0 }])
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            session
                .texts("SELECT COUNT(*) FROM a WHERE n IS NULL OR n = 1")
                .await
                .unwrap()[0][0]
                .as_deref(),
            Some("3")
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn names_everything_that_goes_along() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        fresh(&session, "rn_along", &[
            "CREATE TABLE p (id INT PRIMARY KEY, n INT) ENGINE=InnoDB",
            "CREATE TABLE c (id INT AUTO_INCREMENT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES p (id) ON DELETE CASCADE ON UPDATE CASCADE) ENGINE=InnoDB",
            "CREATE TRIGGER gone AFTER DELETE ON p FOR EACH ROW SET @gone = 1",
            "INSERT INTO p VALUES (1, 1), (2, 2)",
            "INSERT INTO c (p) VALUES (1), (1), (1), (2)",
        ])
        .await;
        let mut browser = open(&session, "rn_along", "p", View::default()).await;
        let plan = browser
            .plan(&session, &[Change::Delete { row: 0 }])
            .await
            .unwrap();
        assert_eq!(plan.steps[0].verb, Verb::Delete);
        assert_eq!(plan.steps[0].row, "`id` = 1");
        assert_eq!(
            (plan.along[0].table.as_str(), plan.along[0].rows),
            ("rn_along.c", 3),
            "{name}"
        );
        assert_eq!(plan.triggers, ["gone"]);
        assert!(plan.atomic);
        assert_eq!(
            session.texts("SELECT COUNT(*) FROM c").await.unwrap()[0][0].as_deref(),
            Some("4")
        );
        let plan = browser
            .plan(&session, &[update(0, "n", text("7"))])
            .await
            .unwrap();
        assert!(plan.along.is_empty() && plan.triggers.is_empty());
        let applied = browser
            .apply(
                &session,
                &[update(1, "id", text("9")), Change::Delete { row: 0 }],
            )
            .await
            .unwrap();
        assert_eq!(applied.rows, 2);
        assert_eq!(browser.len(), 1);
        assert_eq!(browser.cell(0, 0).unwrap().1, Some(&b"9"[..]));
        assert_eq!(
            session.texts("SELECT p FROM c").await.unwrap(),
            [[Some("9".to_owned())]]
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn says_when_a_value_was_kept_differently() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        fresh(
            &session,
            "rn_kept",
            &[
                "SET sql_mode = CONCAT(@@sql_mode, ',STRICT_ALL_TABLES')",
                "CREATE TABLE a (id INT PRIMARY KEY, n DECIMAL(6,2), c VARCHAR(3)) ENGINE=InnoDB",
                "INSERT INTO a VALUES (1, 1, 'x')",
            ],
        )
        .await;
        let mut browser = open(&session, "rn_kept", "a", View::default()).await;
        let applied = browser
            .apply(&session, &[update(0, "n", text("1.239"))])
            .await
            .unwrap();
        assert_eq!(applied.altered[0].stored.as_deref(), Some("1.24"), "{name}");
        let refused = browser
            .apply(&session, &[update(0, "c", text("too long"))])
            .await
            .unwrap_err();
        assert!(matches!(refused, Problem::Server { .. }), "{refused:?}");
        let insert = Change::Insert {
            values: BTreeMap::from([("id".to_owned(), text("5")), ("c".to_owned(), Input::Null)]),
        };
        let applied = browser.apply(&session, &[insert]).await.unwrap();
        assert!(applied.reload && applied.rows == 1);
        browser.start(&session).await.unwrap();
        assert_eq!(browser.len(), 2);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn filters_find_what_they_say() {
    for (name, session) in mysqls().await {
        let session = Session::MySql(Box::new(session));
        values(&session, "rn_filter").await;
        for (column, operator, value, count) in [
            (Some("vc"), Operator::Null, "", 1),
            (Some("vc"), Operator::Is, "", 1),
            (Some("vc"), Operator::Is, "NULL", 1),
            (Some("vc"), Operator::Contains, "\\", 1),
            (Some("vc"), Operator::Contains, "'q'", 1),
            (Some("flo"), Operator::Is, "0.1", 1),
            (Some("dou"), Operator::Is, "0.30000000000000004", 1),
            (Some("ubig"), Operator::Is, "9007199254740993", 1),
            (Some("ubig"), Operator::Is, "9007199254740992", 0),
            (
                Some("bin"),
                Operator::Is,
                "0x000102030405060708090a0b0c0d0e0f",
                1,
            ),
            (
                Some("bin"),
                Operator::Is,
                "00010203-0405-0607-0809-0a0b0c0d0e0f",
                1,
            ),
            (Some("big"), Operator::IsNot, "1", 5),
            (Some("bits"), Operator::Is, "101", 1),
            (Some("en"), Operator::OneOf, "a, it's", 6),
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
            assert_eq!(browser.count(&session).await.unwrap(), count as u64);
        }
        let limit = Limit::EVERYTHING;
        session
            .results("DROP DATABASE rn_filter", limit)
            .await
            .unwrap();
    }
}
