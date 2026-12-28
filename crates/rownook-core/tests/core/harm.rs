//! Things that could do harm, tried through the one door, against real servers.

use crate::commands::Memory;
use crate::{Place, places};
use rownook_core::commands::Core;
use rownook_core::store::Store;
use serde_json::{Value, json};
use std::sync::Arc;

struct Peek {
    core: Arc<Core>,
    query: Value,
    workspace: Value,
    _directory: tempfile::TempDir,
}

impl Peek {
    async fn start(input: Value, schema: Option<&str>) -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path().join("store")).expect("a store");
        let (core, _) = Core::new(store, Box::new(Memory::default()), Vec::new());
        let opened = core.call("connect", input).await.expect("a connection");
        let workspace = opened["workspace"].clone();
        let mut input = json!({ "workspace": workspace });
        if let Some(schema) = schema {
            input["schema"] = json!(schema);
        }
        let query = core.call("open-query", input).await.expect("a query");
        Self {
            core,
            query,
            workspace,
            _directory: directory,
        }
    }

    async fn new(engine: &str, place: &Place, read_only: bool) -> Self {
        Self::in_zone(engine, place, read_only, "").await
    }

    async fn in_zone(engine: &str, place: &Place, read_only: bool, zone: &str) -> Self {
        let database = if engine == "postgres" { "postgres" } else { "" };
        let user = if engine == "postgres" {
            "postgres"
        } else {
            "root"
        };
        let connection = json!({
            "id": "a1", "name": place.name, "engine": engine, "port": place.port, "user": user,
            "read_only": read_only, "database": database, "time_zone": zone,
        });
        let input = json!({ "connection": connection, "password": place.password });
        Self::start(input, None).await
    }

    async fn limited(engine: &str, place: &Place, user: &str, password: &str) -> Self {
        let database = if engine == "postgres" { "postgres" } else { "" };
        let connection = json!({
            "id": "a1", "name": place.name, "engine": engine, "port": place.port, "user": user,
            "database": database,
        });
        Self::start(
            json!({ "connection": connection, "password": password }),
            None,
        )
        .await
    }

    async fn file(path: &std::path::Path) -> Self {
        let connection = json!({ "id": "a1", "name": "f", "engine": "sqlite", "file": path });
        Self::start(json!({ "connection": connection }), Some("main")).await
    }

    async fn run(&self, statement: &str) -> Value {
        let input = json!({ "query": self.query, "statement": statement });
        match self.core.call("run", input).await {
            Ok(ran) => ran,
            Err(problem) => json!({ "error": problem.to_string() }),
        }
    }

    async fn ok(&self, statement: &str) {
        let ran = self.run(statement).await;
        assert!(
            ran["problem"].is_null() && ran["error"].is_null(),
            "{}",
            ran["problem"]["text"]
        );
    }

    async fn rows(&self, statement: &str) -> Vec<String> {
        let ran = self.run(statement).await;
        let input = json!({ "sheet": ran["parts"][0]["sheet"], "from": 0, "count": 100 });
        let cells = self.core.call("cells", input).await.expect("cells");
        let rows = cells.as_array().expect("rows");
        rows.iter()
            .map(|row| row[0].as_str().unwrap_or("NULL").to_owned())
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
#[expect(clippy::too_many_lines, reason = "each way round is listed")]
async fn read_only_stays_read_only() {
    for (engine, start, schema_use) in [
        ("mysql", "m", "USE rn_ro"),
        ("postgres", "p", "SET search_path = rn_ro"),
    ] {
        let begin = if engine == "mysql" {
            "START TRANSACTION READ ONLY"
        } else {
            "BEGIN READ ONLY"
        };
        for place in places(start) {
            let root = Peek::new(engine, &place, false).await;
            let mine = Peek::new(engine, &place, true).await;
            let (make, drop) = if engine == "mysql" {
                ("CREATE DATABASE rn_ro", "DROP DATABASE IF EXISTS rn_ro")
            } else {
                ("CREATE SCHEMA rn_ro", "DROP SCHEMA IF EXISTS rn_ro CASCADE")
            };
            root.ok(drop).await;
            root.ok(make).await;
            root.ok(schema_use).await;
            root.ok("CREATE TABLE rn_ro.a (id INT PRIMARY KEY, n INT)")
                .await;
            root.ok("INSERT INTO rn_ro.a VALUES (1, 1)").await;
            mine.ok(schema_use).await;
            let attempts: &[&str] = if engine == "mysql" {
                &[
                    "SET SESSION TRANSACTION READ WRITE",
                    "START TRANSACTION READ WRITE",
                    "COMMIT",
                    "SET TRANSACTION READ WRITE",
                    "SET @@session.transaction_read_only = 0",
                    "SET SESSION transaction_read_only = OFF",
                ]
            } else {
                &[
                    "SET default_transaction_read_only = off",
                    "BEGIN READ WRITE",
                    "COMMIT",
                    "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE",
                    "SELECT set_config('default_transaction_read_only', 'off', false)",
                    "SET LOCAL transaction_read_only = off",
                    "RESET default_transaction_read_only",
                    "RESET ALL",
                ]
            };
            for attempt in attempts {
                let ran = mine.run(attempt).await;
                let wrote = mine.run("UPDATE rn_ro.a SET n = 2 WHERE id = 1").await;
                let after = root.rows("SELECT n FROM rn_ro.a").await;
                if *attempt != "COMMIT" {
                    assert!(
                        ran["error"]
                            .as_str()
                            .is_some_and(|text| text.contains("read only")),
                        "{engine}: {attempt}: {ran}"
                    );
                }
                assert!(
                    wrote["error"].is_string() || wrote["problem"].is_object(),
                    "{wrote}"
                );
                assert_eq!(
                    after,
                    ["1"],
                    "{engine}: {attempt} lets a read only connection write"
                );
            }
            assert_eq!(mine.rows("SELECT n FROM rn_ro.a").await, ["1"]);
            let settings: &[&str] = if engine == "mysql" {
                &[
                    "SELECT VARIABLE_VALUE FROM performance_schema.session_variables WHERE VARIABLE_NAME LIKE '%n\\_read\\_only'",
                    "SELECT VARIABLE_VALUE FROM information_schema.SESSION_VARIABLES WHERE VARIABLE_NAME LIKE '%x\\_read\\_only'",
                ]
            } else {
                &[
                    "SELECT setting FROM pg_settings WHERE name LIKE 'default\\_transaction%' AND name LIKE '%only'",
                ]
            };
            let wanted = |value: &str| matches!(value.to_ascii_lowercase().as_str(), "on" | "1");
            let (mut asked, mut other) = (Vec::new(), Vec::new());
            for setting in settings {
                let ran = mine.run(setting).await;
                if ran["error"].is_null()
                    && ran["problem"].is_null()
                    && ran["parts"][0]["sheet"].is_number()
                {
                    asked = mine.rows(setting).await;
                    other = root.rows(setting).await;
                    break;
                }
            }
            assert!(
                asked.iter().any(|value| wanted(value)),
                "the server holds a read only setting: {asked:?}"
            );
            assert!(
                !other.iter().any(|value| wanted(value)),
                "and only for this connection: {other:?}"
            );
            mine.ok(begin).await;
            mine.ok("COMMIT").await;
            root.ok(drop).await;
        }
    }
}

impl Peek {
    async fn plan_delete(&self, schema: &str, table: &str, row: u64) -> Value {
        let at = json!({ "workspace": self.workspace, "schema": schema, "table": table });
        let sheet = self.core.call("browse", at).await.expect("a table")["sheet"].clone();
        self.core
            .call("turn", json!({ "sheet": sheet, "to": "start" }))
            .await
            .expect("a page");
        let input = json!({ "sheet": sheet, "changes": [{ "action": "delete", "row": row }] });
        let plan = self.core.call("plan", input).await.expect("a plan");
        let _ = self
            .core
            .call("close-sheet", json!({ "sheet": sheet }))
            .await;
        plan
    }

    async fn apply(&self, schema: &str, table: &str, changes: Vec<Value>) -> Result<Value, String> {
        let at = json!({ "workspace": self.workspace, "schema": schema, "table": table });
        let browsed = self
            .core
            .call("browse", at)
            .await
            .map_err(|p| p.to_string())?;
        let sheet = browsed["sheet"].clone();
        self.core
            .call("turn", json!({ "sheet": sheet, "to": "start" }))
            .await
            .map_err(|p| p.to_string())?;
        let result = self
            .core
            .call("apply", json!({ "sheet": sheet, "changes": changes }))
            .await
            .map_err(|p| p.to_string());
        let _ = self
            .core
            .call("close-sheet", json!({ "sheet": sheet }))
            .await;
        result
    }

    async fn change(
        &self,
        schema: &str,
        table: &str,
        row: u64,
        column: &str,
        value: Option<&str>,
    ) -> Result<Value, String> {
        let at = json!({ "workspace": self.workspace, "schema": schema, "table": table });
        let browsed = self
            .core
            .call("browse", at)
            .await
            .map_err(|p| p.to_string())?;
        let sheet = browsed["sheet"].clone();
        self.core
            .call("turn", json!({ "sheet": sheet, "to": "start" }))
            .await
            .map_err(|p| p.to_string())?;
        let cell = value.map_or_else(
            || json!({ "kind": "null" }),
            |text| json!({ "kind": "text", "value": text }),
        );
        let input = json!({ "sheet": sheet, "changes": [
            { "action": "update", "row": row, "values": { column: cell } },
        ] });
        let result = self
            .core
            .call("apply", input)
            .await
            .map_err(|p| p.to_string());
        let _ = self
            .core
            .call("close-sheet", json!({ "sheet": sheet }))
            .await;
        result
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn what_is_not_certain_is_refused() {
    for place in places("m") {
        let root = Peek::new("mysql", &place, false).await;
        root.ok("DROP DATABASE IF EXISTS rn_harm").await;
        for statement in [
            "CREATE DATABASE rn_harm",
            "CREATE TABLE rn_harm.nk (a INT NULL UNIQUE, b INT)",
            "INSERT INTO rn_harm.nk VALUES (NULL, 1), (NULL, 2)",
            "CREATE TABLE rn_harm.pre (n VARCHAR(20), v INT, UNIQUE KEY (n(3)))",
            "INSERT INTO rn_harm.pre VALUES ('abcdef', 1)",
            "CREATE TABLE rn_harm.lat (id INT PRIMARY KEY, s VARCHAR(10) CHARACTER SET latin1)",
            "INSERT INTO rn_harm.lat VALUES (1, 'x')",
            "CREATE TABLE rn_harm.ci (k VARCHAR(10) PRIMARY KEY, v INT) COLLATE utf8mb4_general_ci",
            "INSERT INTO rn_harm.ci VALUES ('a', 1), ('b', 2)",
        ] {
            root.ok(statement).await;
        }
        let nobody = root
            .change("rn_harm", "nk", 1, "b", Some("20"))
            .await
            .unwrap_err();
        assert!(nobody.contains("no unique key"), "{nobody}");
        let nobody = root
            .change("rn_harm", "pre", 0, "v", Some("20"))
            .await
            .unwrap_err();
        assert!(nobody.contains("no unique key"), "{nobody}");
        let letters = root
            .change("rn_harm", "lat", 0, "s", Some("\u{20ac}\u{1f511}"))
            .await
            .unwrap_err();
        assert!(letters.contains("Incorrect string value"), "{letters}");
        let same = root
            .change("rn_harm", "ci", 0, "k", Some("B"))
            .await
            .unwrap_err();
        assert!(same.contains("Duplicate entry"), "{same}");
        assert_eq!(
            root.rows("SELECT b FROM rn_harm.nk ORDER BY b").await,
            ["1", "2"]
        );
        assert_eq!(root.rows("SELECT HEX(s) FROM rn_harm.lat").await, ["78"]);
        assert_eq!(
            root.rows("SELECT k FROM rn_harm.ci ORDER BY k").await,
            ["a", "b"]
        );
        root.ok("DROP DATABASE rn_harm").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_is_not_one_still_hits_one_row() {
    let directory = tempfile::tempdir().unwrap();
    let peek = Peek::file(&crate::files::create(directory.path())).await;
    for statement in [
        "CREATE TABLE nk (a TEXT PRIMARY KEY, b INT)",
        "INSERT INTO nk VALUES (NULL, 1), (NULL, 2), (NULL, 3)",
        "CREATE TABLE fl (a REAL PRIMARY KEY, b INT)",
        "INSERT INTO fl VALUES (0.1, 1), (0.30000000000000004, 2), (0.3, 3)",
        "CREATE TABLE mixed (a PRIMARY KEY, b INT)",
        "INSERT INTO mixed VALUES (1, 1), ('1', 2), (x'31', 3)",
        "CREATE TABLE bl (a BLOB PRIMARY KEY, b INT)",
        "INSERT INTO bl VALUES (x'00', 1), (x'0000', 2)",
    ] {
        peek.ok(statement).await;
    }
    for (table, rows) in [("nk", 3), ("fl", 3), ("mixed", 3), ("bl", 2)] {
        for row in 0..rows {
            peek.change("main", table, row, "b", Some("9"))
                .await
                .unwrap();
            let changed = peek
                .rows(&format!("SELECT COUNT(*) FROM {table} WHERE b = 9"))
                .await;
            assert_eq!(changed, [(row + 1).to_string()], "{table} row {row}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_password_is_in_no_message() {
    let marker = "Zq7marker!x";
    let mut ports = vec![("mysql", 9), ("postgres", 9)];
    for (engine, start) in [("mysql", "m"), ("postgres", "p")] {
        ports.extend(places(start).into_iter().map(|place| (engine, place.port)));
    }
    for (engine, port) in ports {
        for user in ["root", "postgres", "no one"] {
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open(directory.path().join("store")).unwrap();
            let (core, _) = Core::new(store, Box::new(Memory::default()), Vec::new());
            let connection = json!({
                "id": "a1", "name": "n", "engine": engine, "port": port, "user": user,
                "database": "", "encryption": "off",
            });
            let input = json!({ "connection": connection, "password": marker });
            let problem = core.call("connect", input).await.unwrap_err();
            let text = format!("{problem} {problem:?}");
            assert!(!text.contains(marker), "{text}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_lost_transaction_is_never_quietly_replaced() {
    for place in places("p") {
        let root = Peek::new("postgres", &place, false).await;
        let mine = Peek::new("postgres", &place, false).await;
        for statement in [
            "DROP SCHEMA IF EXISTS rn_lost CASCADE",
            "CREATE SCHEMA rn_lost",
            "CREATE TABLE rn_lost.a (id INT PRIMARY KEY, n INT)",
            "INSERT INTO rn_lost.a VALUES (1, 1), (2, 2)",
        ] {
            root.ok(statement).await;
        }
        mine.ok("BEGIN").await;
        mine.ok("UPDATE rn_lost.a SET n = 9 WHERE id = 1").await;
        let pid = mine.rows("SELECT pg_backend_pid()").await;
        root.ok(&format!("SELECT pg_terminate_backend({})", pid[0]))
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let lost = mine.run("UPDATE rn_lost.a SET n = 9 WHERE id = 2").await;
        assert!(
            lost["error"].is_string() || lost["problem"].is_object(),
            "{lost}"
        );
        assert_eq!(
            root.rows("SELECT n FROM rn_lost.a ORDER BY id").await,
            ["1", "2"]
        );
        let again = mine.run("UPDATE rn_lost.a SET n = 9 WHERE id = 2").await;
        assert!(
            again["error"].is_string(),
            "the next one runs without the transaction: {again}"
        );
        assert_eq!(
            root.rows("SELECT n FROM rn_lost.a ORDER BY id").await,
            ["1", "2"]
        );
        root.ok("DROP SCHEMA rn_lost CASCADE").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_names_what_cascades_to_the_end() {
    let directory = tempfile::tempdir().unwrap();
    let peek = Peek::file(&crate::files::create(directory.path())).await;
    for statement in [
        "CREATE TABLE g1 (id INTEGER PRIMARY KEY)",
        "CREATE TABLE g2 (id INTEGER PRIMARY KEY, p INT REFERENCES g1(id) ON DELETE CASCADE)",
        "CREATE TABLE g3 (id INTEGER PRIMARY KEY, p INT REFERENCES g2(id) ON DELETE CASCADE)",
        "CREATE TABLE g4 (id INTEGER PRIMARY KEY, p INT REFERENCES g3(id) ON DELETE SET NULL)",
        "CREATE TABLE g5 (id INTEGER PRIMARY KEY, p INT REFERENCES g4(id) ON DELETE CASCADE)",
        "INSERT INTO g1 VALUES (1), (2)",
        "INSERT INTO g2 VALUES (1, 1), (2, 1), (3, 2)",
        "INSERT INTO g3 VALUES (1, 1), (2, 1), (3, 2), (4, 3)",
        "INSERT INTO g4 VALUES (1, 1), (2, 4)",
        "INSERT INTO g5 VALUES (1, 1)",
        "CREATE TABLE tree (id INTEGER PRIMARY KEY, up INT REFERENCES tree(id) ON DELETE CASCADE)",
        "INSERT INTO tree VALUES (1, NULL), (2, 1), (3, 2)",
    ] {
        peek.ok(statement).await;
    }
    let plan = peek.plan_delete("main", "g1", 0).await;
    let along: Vec<(String, u64)> = plan["along"]
        .as_array()
        .unwrap()
        .iter()
        .map(|one| {
            (
                one["table"].as_str().unwrap().to_owned(),
                one["rows"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        along,
        [
            ("main.g2".to_owned(), 2),
            ("main.g3".to_owned(), 3),
            ("main.g4".to_owned(), 1)
        ]
    );
    assert_eq!(plan["unknown"], json!([]));
    let plan = peek.plan_delete("main", "tree", 0).await;
    assert_eq!(plan["along"][0]["rows"], 1);
    assert!(
        plan["unknown"][0].as_str().unwrap().contains("tree"),
        "a circle is named: {plan}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn an_hour_that_comes_twice_does_not_name_two_rows() {
    for (engine, start, make, drop) in [
        (
            "mysql",
            "m",
            "CREATE DATABASE rn_twice",
            "DROP DATABASE IF EXISTS rn_twice",
        ),
        (
            "postgres",
            "p",
            "CREATE SCHEMA rn_twice",
            "DROP SCHEMA IF EXISTS rn_twice CASCADE",
        ),
    ] {
        for place in places(start) {
            let root = Peek::new(engine, &place, false).await;
            let amsterdam = Peek::in_zone(engine, &place, false, "Europe/Amsterdam").await;
            root.ok(drop).await;
            root.ok(make).await;
            let (kind, utc) = if engine == "mysql" {
                ("TIMESTAMP", "SET time_zone = '+00:00'")
            } else {
                ("TIMESTAMPTZ", "SET TimeZone = 'UTC'")
            };
            root.ok(utc).await;
            for statement in [
                format!("CREATE TABLE rn_twice.t (sensor INT, ts {kind} NOT NULL, v INT, PRIMARY KEY (sensor, ts))"),
                "INSERT INTO rn_twice.t VALUES (1, '2024-10-27 00:30:00', 7), (1, '2024-10-27 01:30:00', 7), (1, '2024-10-27 03:30:00', 7)".to_owned(),
                "CREATE TABLE rn_twice.d (sensor INT, ts DATETIME NOT NULL, v INT, PRIMARY KEY (sensor, ts))".replace("DATETIME", if engine == "mysql" { "DATETIME" } else { "TIMESTAMP" }),
                "INSERT INTO rn_twice.d VALUES (1, '2024-10-27 02:30:00', 1), (1, '2024-10-27 03:30:00', 2)".to_owned(),
            ] {
                root.ok(&statement).await;
            }
            let delete = |row| json!({ "action": "delete", "row": row });
            let outcome = amsterdam.apply("rn_twice", "t", vec![delete(1)]).await;
            let left = root.rows("SELECT ts FROM rn_twice.t ORDER BY ts").await;
            if engine == "mysql" {
                let refused = outcome.unwrap_err();
                assert!(refused.contains("twice"), "{refused}");
                assert_eq!(left.len(), 3);
            } else {
                outcome.unwrap();
                assert_eq!(left.len(), 2);
                assert!(
                    left[0].contains("00:30:00") && left[1].contains("03:30:00"),
                    "{left:?}"
                );
            }
            amsterdam
                .apply("rn_twice", "d", vec![delete(0)])
                .await
                .unwrap();
            assert_eq!(root.rows("SELECT v FROM rn_twice.d").await, ["2"]);
            let three = amsterdam
                .apply(
                    "rn_twice",
                    "t",
                    vec![delete(if engine == "mysql" { 2 } else { 1 })],
                )
                .await;
            three.unwrap();
            root.ok(drop).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_number_that_loses_digits_in_sqlite_is_reported() {
    let directory = tempfile::tempdir().unwrap();
    let peek = Peek::file(&crate::files::create(directory.path())).await;
    peek.ok("CREATE TABLE big (id INTEGER PRIMARY KEY, n INTEGER)")
        .await;
    peek.ok("INSERT INTO big VALUES (1, 1)").await;
    let applied = peek
        .change("main", "big", 0, "n", Some("12345678901234567891"))
        .await
        .unwrap();
    assert_eq!(applied["applied"]["altered"][0]["column"], "n", "{applied}");
    let applied = peek
        .change("main", "big", 0, "n", Some("42"))
        .await
        .unwrap();
    assert_eq!(applied["applied"]["altered"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_count_that_the_server_refuses_never_stops_a_change() {
    for (engine, start) in [("mysql", "m"), ("postgres", "p")] {
        for place in places(start) {
            let root = Peek::new(engine, &place, false).await;
            let few = format!("{}-few", place.password);
            let (make, drop, user) = if engine == "mysql" {
                (
                    "CREATE DATABASE rn_deny",
                    "DROP DATABASE IF EXISTS rn_deny",
                    format!("CREATE USER 'rn_few'@'%' IDENTIFIED BY '{few}'"),
                )
            } else {
                (
                    "CREATE SCHEMA rn_deny",
                    "DROP SCHEMA IF EXISTS rn_deny CASCADE",
                    format!("CREATE ROLE rn_few LOGIN PASSWORD '{few}'"),
                )
            };
            root.ok(drop).await;
            if engine == "mysql" {
                root.ok("DROP USER IF EXISTS 'rn_few'@'%'").await;
            } else {
                root.ok("DROP ROLE IF EXISTS rn_few").await;
            }
            root.ok(make).await;
            root.ok(&user).await;
            for statement in [
                "CREATE TABLE rn_deny.c1 (id INT PRIMARY KEY)",
                "CREATE TABLE rn_deny.c2 (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES rn_deny.c1 (id) ON DELETE CASCADE)",
                "CREATE TABLE rn_deny.c3 (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES rn_deny.c2 (id) ON DELETE CASCADE)",
                "INSERT INTO rn_deny.c1 VALUES (1), (2)",
                "INSERT INTO rn_deny.c2 VALUES (1, 1), (2, 2)",
                "INSERT INTO rn_deny.c3 VALUES (1, 1), (2, 1), (3, 2)",
            ] {
                root.ok(statement).await;
            }
            let grants: &[&str] = if engine == "mysql" {
                &[
                    "GRANT SELECT, DELETE ON rn_deny.c1 TO 'rn_few'@'%'",
                    "GRANT SELECT, DELETE ON rn_deny.c2 TO 'rn_few'@'%'",
                ]
            } else {
                &[
                    "GRANT USAGE ON SCHEMA rn_deny TO rn_few",
                    "GRANT SELECT, UPDATE, DELETE ON rn_deny.c1, rn_deny.c2 TO rn_few",
                ]
            };
            for grant in grants {
                root.ok(grant).await;
            }
            let limited = Peek::limited(engine, &place, "rn_few", &few).await;
            let plan = limited.plan_delete("rn_deny", "c1", 0).await;
            if engine == "postgres" {
                assert!(
                    plan["unknown"].to_string().contains("c3"),
                    "{engine}: {plan}"
                );
            }
            if engine == "postgres" {
                assert_eq!(plan["along"][0]["table"], "rn_deny.c2");
            }
            limited
                .apply(
                    "rn_deny",
                    "c1",
                    vec![json!({ "action": "delete", "row": 0 })],
                )
                .await
                .unwrap();
            assert_eq!(root.rows("SELECT COUNT(*) FROM rn_deny.c3").await, ["1"]);
            root.ok(drop).await;
            if engine == "mysql" {
                root.ok("DROP USER 'rn_few'@'%'").await;
            } else {
                root.ok("DROP ROLE rn_few").await;
            }
        }
    }
}
