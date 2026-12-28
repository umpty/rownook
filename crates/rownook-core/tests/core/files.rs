//! `SQLite`, which needs no server, so these tests run everywhere.

use rownook_core::browse::{Browser, Direction, Filter, Operator, Sort, View};
use rownook_core::edit::{Change, Input};
use rownook_core::session::{Limit, Problem, Session, Transaction};
use rownook_core::sqlite::Sqlite;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// An empty file is an empty database.
pub(crate) fn create(directory: &Path) -> std::path::PathBuf {
    let path = directory.join("shop.sqlite");
    std::fs::write(&path, b"").expect("a directory for tests");
    path
}

async fn session(directory: &Path, statements: &[&str]) -> Session {
    let session = Sqlite::open(create(directory), false)
        .await
        .expect("an empty file");
    let session = Session::Sqlite(session);
    for statement in statements {
        session
            .execute(statement)
            .await
            .unwrap_or_else(|problem| panic!("{problem}: {statement}"));
    }
    session
}

async fn open(session: &Session, table: &str, view: View) -> Browser {
    let table = Arc::new(
        session
            .table("main", table)
            .await
            .expect("the table is there"),
    );
    let mut browser = Browser::new(session.dialect(), table, view).expect("a view");
    browser.start(session).await.expect("the first page");
    browser
}

const EVERYTHING: [&str; 2] = [
    "CREATE TABLE v (id INTEGER PRIMARY KEY, i INTEGER, r REAL, t TEXT, b BLOB, n NUMERIC, a)",
    "INSERT INTO v VALUES
        (1, 9223372036854775807, 0.1, 'it''s \u{1f469}\u{200d}\u{1f4bb}', X'00FF', 1.50, 'x'),
        (2, -9223372036854775808, 1e300, '', X'', '1e5', 12),
        (3, NULL, NULL, NULL, NULL, NULL, NULL),
        (4, 'text', 9e999, 'NULL', 'not bytes', 'abc', 1.0),
        (5, 1.5, -0.0, CAST(X'FF61' AS TEXT), 12, '007', X'61'),
        (6, 7, 3, 'a' || char(0) || 'b', X'4E554C4C', 9007199254740993, '12'),
        (7, 0, 5e-324, replace(hex(zeroblob(3000)), '00', '\u{e9}'), zeroblob(5000), 0, '')",
];

#[tokio::test]
async fn every_value_comes_back_exactly() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(directory.path(), &EVERYTHING).await;
    session
        .execute("CREATE TABLE w AS SELECT * FROM v WHERE 0")
        .await
        .unwrap();
    session.execute("DROP TABLE w").await.unwrap();
    let create = EVERYTHING[0].replace("TABLE v", "TABLE w");
    session.execute(&create).await.unwrap();
    let mut browser = open(&session, "v", View::default()).await;
    let columns = browser.table.columns.len();
    for row in 0..7 {
        let mut literals = Vec::new();
        for column in 0..columns {
            let whole = browser.whole(&session, row, column).await.unwrap();
            let (tag, _) = browser.cell(row, column).unwrap();
            let kind = browser.table.columns[column].kind;
            literals.push(
                session
                    .dialect()
                    .cell(kind, 0, tag, whole.as_deref())
                    .unwrap(),
            );
        }
        let statement = format!("INSERT INTO w VALUES ({})", literals.join(", "));
        session.execute(&statement).await.unwrap();
    }
    for column in ["id", "i", "r", "t", "b", "n", "a"] {
        let same = session
            .texts(&format!("SELECT COUNT(*) FROM v JOIN w USING (id) WHERE v.{column} IS w.{column} AND typeof(v.{column}) = typeof(w.{column})"))
            .await
            .unwrap();
        assert_eq!(same[0][0].as_deref(), Some("7"), "{column}");
    }
}

#[tokio::test]
async fn pages_neither_lose_nor_repeat_rows() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(directory.path(), &EVERYTHING).await;
    session
        .execute("INSERT INTO v (i, r, t, b, n, a) WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 600) SELECT i, r, t, substr(b, 1, 5), n, a FROM v, c")
        .await
        .unwrap();
    for column in ["id", "i", "r", "t", "b", "n", "a"] {
        for descending in [false, true] {
            let order = if descending { "DESC" } else { "" };
            let whole: Vec<String> = session
                .texts(&format!(
                    "SELECT id FROM v ORDER BY {column} {order}, id {order}"
                ))
                .await
                .unwrap()
                .into_iter()
                .map(|row| row[0].clone().unwrap())
                .collect();
            let view = View {
                sort: vec![Sort {
                    column: column.to_owned(),
                    descending,
                }],
                ..View::default()
            };
            let mut browser = open(&session, "v", view).await;
            let ids = |browser: &Browser| -> Vec<String> {
                let count = i64::try_from(browser.len()).unwrap();
                (browser.first()..browser.first() + count)
                    .map(|row| {
                        let (_, cell) = browser.cell(row, 0).unwrap();
                        String::from_utf8(cell.unwrap().to_vec()).unwrap()
                    })
                    .collect()
            };
            while !browser.has_end {
                browser.more(&session, Direction::Forward).await.unwrap();
            }
            assert_eq!(ids(&browser), whole, "forward {column} {order}");
            browser.end(&session).await.unwrap();
            while !browser.has_start {
                browser.more(&session, Direction::Back).await.unwrap();
            }
            assert_eq!(ids(&browser), whole, "back {column} {order}");
        }
    }
}

fn update(row: i64, column: &str, value: &str) -> Change {
    Change::Update {
        row,
        values: BTreeMap::from([(column.to_owned(), Input::Text(value.to_owned()))]),
    }
}

#[tokio::test]
async fn a_table_without_a_key_goes_by_the_number_of_the_row() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(
        directory.path(),
        &[
            "CREATE TABLE a (x, y TEXT)",
            "INSERT INTO a VALUES (1, 'same'), (1, 'same'), (1, 'same')",
            "CREATE TABLE k (x TEXT PRIMARY KEY, y)",
            "INSERT INTO k VALUES (NULL, 1), (NULL, 2)",
        ],
    )
    .await;
    let mut browser = open(&session, "a", View::default()).await;
    assert_eq!(browser.table.columns[0].name, "rowid");
    let applied = browser
        .apply(&session, &[update(1, "x", "2")])
        .await
        .unwrap();
    assert_eq!((applied.rows, applied.reload), (1, false));
    let left = session
        .texts("SELECT x, typeof(x) FROM a ORDER BY rowid")
        .await
        .unwrap();
    let of = |row: usize| {
        (
            left[row][0].as_deref().unwrap(),
            left[row][1].as_deref().unwrap(),
        )
    };
    assert_eq!(
        (of(0), of(1), of(2)),
        (("1", "integer"), ("2", "integer"), ("1", "integer"))
    );
    assert!(
        browser
            .apply(&session, &[update(0, "rowid", "9")])
            .await
            .is_err()
    );

    let mut browser = open(&session, "k", View::default()).await;
    browser
        .apply(&session, &[Change::Delete { row: 0 }])
        .await
        .unwrap();
    let left = session.texts("SELECT y FROM k").await.unwrap();
    assert_eq!(
        left,
        [[Some("2".to_owned())]],
        "a key can be NULL here, and one row went"
    );
}

#[tokio::test]
async fn names_everything_that_goes_along() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(
        directory.path(),
        &[
            "CREATE TABLE p (id INTEGER PRIMARY KEY, n)",
            "CREATE TABLE c (id INTEGER PRIMARY KEY, p REFERENCES p ON DELETE CASCADE)",
            "CREATE TRIGGER gone AFTER DELETE ON p BEGIN SELECT 1; END",
            "INSERT INTO p VALUES (1, 1), (2, 2)",
            "INSERT INTO c (p) VALUES (1), (1), (2)",
        ],
    )
    .await;
    let mut browser = open(&session, "p", View::default()).await;
    let changes = [Change::Delete { row: 0 }];
    let plan = browser.plan(&session, &changes).await.unwrap();
    assert_eq!(
        (plan.along[0].table.as_str(), plan.along[0].rows),
        ("main.c", 2)
    );
    assert_eq!(plan.triggers, ["gone"]);
    browser.apply(&session, &changes).await.unwrap();
    assert_eq!(
        session.texts("SELECT COUNT(*) FROM c").await.unwrap()[0][0].as_deref(),
        Some("1")
    );
    assert_eq!(session.transaction(), Transaction::None);
}

#[tokio::test]
async fn all_changes_or_none() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(
        directory.path(),
        &[
            "CREATE TABLE a (id INTEGER PRIMARY KEY, n INTEGER NOT NULL UNIQUE)",
            "INSERT INTO a VALUES (1, 1), (2, 2)",
        ],
    )
    .await;
    let mut browser = open(&session, "a", View::default()).await;
    let refused = browser
        .apply(&session, &[update(0, "n", "5"), update(1, "n", "5")])
        .await;
    assert!(
        matches!(refused, Err(Problem::Server { .. })),
        "{refused:?}"
    );
    let left = session.texts("SELECT n FROM a ORDER BY id").await.unwrap();
    assert_eq!(left, [[Some("1".to_owned())], [Some("2".to_owned())]]);
    assert_eq!(session.transaction(), Transaction::None);
}

#[tokio::test]
async fn stops_a_statement() {
    const ENDLESS: &str =
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT COUNT(*) FROM c";
    let directory = tempfile::tempdir().unwrap();
    let session = Arc::new(session(directory.path(), &[]).await);
    for _ in 0..20 {
        let running = Arc::clone(&session);
        let mut endless = tokio::spawn(async move { running.texts(ENDLESS).await });
        tokio::time::sleep(Duration::from_millis(5)).await;
        let next = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.texts("SELECT 1").await }
        });
        let ended = loop {
            session.stop().await;
            // On a busy machine the first order can come before the statement.
            let ended = tokio::time::timeout(Duration::from_secs(2), &mut endless).await;
            if let Ok(ended) = ended {
                break ended;
            }
        };
        assert_eq!(ended.unwrap(), Err(Problem::Stopped));
        assert_eq!(next.await.unwrap().unwrap()[0][0].as_deref(), Some("1"));
    }
}

#[tokio::test]
async fn reads_no_more_than_the_limit() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(directory.path(), &[]).await;
    let limit = Limit {
        rows: 1500,
        ..Limit::EVERYTHING
    };
    let endless = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c";
    let results = session.results(endless, limit).await.unwrap();
    assert_eq!((results[0].len(), results[0].outcome.cut), (1500, true));
}

#[tokio::test]
async fn never_makes_a_file_or_opens_what_is_none() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("typo.sqlite");
    assert!(Sqlite::open(missing.clone(), false).await.is_err());
    assert!(!missing.exists());
    let other = directory.path().join("letter.txt");
    std::fs::write(
        &other,
        "Dear reader, this is no database at all.".repeat(100),
    )
    .unwrap();
    assert!(Sqlite::open(other, false).await.is_err());
    let path = create(directory.path());
    let read_only = Session::Sqlite(Sqlite::open(path, true).await.unwrap());
    assert!(read_only.execute("CREATE TABLE a (b)").await.is_err());
}

const FILTERED: [&str; 2] = [
    "CREATE TABLE f (id INTEGER PRIMARY KEY, n INTEGER, t TEXT, b BLOB)",
    "INSERT INTO f VALUES (1, 10, 'one', X'01'), (2, 20, 'two', X'02'), (3, NULL, NULL, NULL), (4, 40, '50%', X'616263')",
];

#[tokio::test]
async fn filters_find_what_they_say() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(directory.path(), &FILTERED).await;
    for (column, operator, value, until, wanted) in [
        ("n", Operator::Is, "20", "", "2"),
        ("n", Operator::IsNot, "20", "", "134"),
        ("n", Operator::Less, "20", "", "1"),
        ("n", Operator::AtMost, "20", "", "12"),
        ("n", Operator::Greater, "20", "", "4"),
        ("n", Operator::AtLeast, "20", "", "24"),
        ("n", Operator::Between, "15", "40", "24"),
        ("n", Operator::Null, "", "", "3"),
        ("n", Operator::NotNull, "", "", "124"),
        ("t", Operator::Contains, "%", "", "4"),
        ("t", Operator::ContainsNot, "o", "", "34"),
        ("t", Operator::Starts, "t", "", "2"),
        ("t", Operator::Ends, "e", "", "1"),
        ("t", Operator::OneOf, "one, two", "", "12"),
        ("b", Operator::Is, "0x02", "", "2"),
        ("b", Operator::Is, "abc", "", "4"),
        ("", Operator::Contains, "tw", "", "2"),
    ] {
        let filter = Filter {
            column: (!column.is_empty()).then(|| column.to_owned()),
            operator,
            value: value.to_owned(),
            until: until.to_owned(),
        };
        let view = View {
            filters: vec![filter],
            ..View::default()
        };
        let browser = open(&session, "f", view).await;
        let count = i64::try_from(browser.len()).unwrap();
        let found: String = (0..count)
            .map(|row| {
                String::from_utf8(browser.cell(row, 0).unwrap().1.unwrap().to_vec()).unwrap()
            })
            .collect();
        assert_eq!(found, wanted, "{column} {operator:?} {value}");
    }
    let table = Arc::new(session.table("main", "f").await.unwrap());
    let refused = |view: View| Browser::new(session.dialect(), Arc::clone(&table), view).is_err();
    let filter = |column: Option<&str>, operator| Filter {
        column: column.map(str::to_owned),
        operator,
        value: String::new(),
        until: String::new(),
    };
    for wrong in [
        filter(None, Operator::Is),
        filter(Some("nope"), Operator::Is),
    ] {
        let view = View {
            filters: vec![wrong],
            ..View::default()
        };
        assert!(refused(view));
    }
    let view = View {
        sort: vec![Sort {
            column: "nope".to_owned(),
            descending: false,
        }],
        ..View::default()
    };
    assert!(refused(view));
}

/// A view has no key, so its pages are counted. And of a long table the far end is let go and comes back.
#[tokio::test]
async fn goes_back_and_forth_through_what_does_not_fit() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(
        directory.path(),
        &[
            "CREATE TABLE a (id INTEGER PRIMARY KEY)",
            "INSERT INTO a WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 203500) SELECT x FROM c",
            "CREATE VIEW v AS SELECT id FROM a",
        ],
    )
    .await;
    for name in ["a", "v"] {
        let mut browser = open(&session, name, View::default()).await;
        let id = |browser: &Browser, row: i64| -> i64 {
            let (_, cell) = browser.cell(row, 0).unwrap();
            std::str::from_utf8(cell.unwrap()).unwrap().parse().unwrap()
        };
        while !browser.has_end {
            browser.more(&session, Direction::Forward).await.unwrap();
        }
        assert!(!browser.has_start && browser.len() <= 200_000, "{name}");
        assert_eq!(id(&browser, browser.first()), browser.first() + 1, "{name}");
        assert_eq!(browser.cell(0, 0), None, "{name}");
        while !browser.has_start {
            browser.more(&session, Direction::Back).await.unwrap();
        }
        assert!(!browser.has_end, "{name}");
        assert_eq!((browser.first(), id(&browser, 0)), (0, 1), "{name}");
        browser.more(&session, Direction::Back).await.unwrap();
        browser.end(&session).await.unwrap();
        let last = browser.first() + i64::try_from(browser.len()).unwrap() - 1;
        assert_eq!(id(&browser, last), 203_500, "{name}");
        browser.more(&session, Direction::Back).await.unwrap();
        assert_eq!(id(&browser, browser.first()), 203_500 - 1999, "{name}");
        assert_eq!(browser.count(&session).await.unwrap(), 203_500);
    }
}

#[tokio::test]
async fn takes_every_kind_of_input() {
    let directory = tempfile::tempdir().unwrap();
    let session = session(
        directory.path(),
        &[
            "CREATE TABLE a (id INTEGER PRIMARY KEY, n NUMERIC NOT NULL DEFAULT 7, b BLOB, t TEXT DEFAULT 'x')",
            "INSERT INTO a VALUES (1, 1, NULL, 'a'), (2, 2, X'00', 'b')",
        ],
    )
    .await;
    let mut browser = open(&session, "a", View::default()).await;
    let one = |column: &str, input| Change::Update {
        row: 0,
        values: BTreeMap::from([(column.to_owned(), input)]),
    };
    let changes = [
        one("b", Input::Hex("00ff".to_owned())),
        one("t", Input::Null),
        one("n", Input::Default),
    ];
    for change in changes {
        browser.apply(&session, &[change]).await.unwrap();
    }
    let row = session
        .texts("SELECT n, hex(b), t, typeof(n) FROM a WHERE id = 1")
        .await
        .unwrap();
    let row: Vec<Option<&str>> = row[0].iter().map(Option::as_deref).collect();
    assert_eq!(row, [Some("7"), Some("00FF"), None, Some("integer")]);
    for refused in [
        one("n", Input::Null),
        one("b", Input::Hex("0".to_owned())),
        one("nope", Input::Null),
        Change::Update {
            row: 0,
            values: BTreeMap::new(),
        },
        Change::Delete { row: 99 },
    ] {
        assert!(
            browser
                .apply(&session, std::slice::from_ref(&refused))
                .await
                .is_err(),
            "{refused:?}"
        );
    }
    assert!(browser.apply(&session, &[]).await.is_err());
    let many = vec![Change::Delete { row: 0 }; 1001];
    assert!(browser.apply(&session, &many).await.is_err());

    let applied = browser
        .apply(&session, &[update(0, "id", "5")])
        .await
        .unwrap();
    assert!(!applied.reload);
    assert_eq!(
        browser.cell(0, 0).unwrap().1,
        Some(&b"5"[..]),
        "the key itself can be changed"
    );
    let insert = Change::Insert {
        values: BTreeMap::new(),
    };
    let applied = browser.apply(&session, &[insert]).await.unwrap();
    assert_eq!((applied.rows, applied.reload), (1, true));

    session
        .execute("UPDATE a SET t = 'other' WHERE id = 2")
        .await
        .unwrap();
    let refused = browser
        .apply(&session, &[update(1, "t", "mine")])
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("changed on the server"),
        "{refused}"
    );
    session.execute("DELETE FROM a WHERE id = 2").await.unwrap();
    let refused = browser
        .apply(&session, &[update(1, "t", "mine")])
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("no longer there"), "{refused}");
}
