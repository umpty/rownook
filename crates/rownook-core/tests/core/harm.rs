//! Things that could do harm, tried through the one door, against real servers.

use crate::commands::Memory;
use crate::places;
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
    async fn start(connection: Value, password: &str, schema: Option<&str>) -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path().join("store")).expect("a store");
        let (core, _) = Core::new(store, Box::new(Memory::default()), Vec::new());
        let input = json!({ "connection": connection, "password": password });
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

    async fn new(engine: &str, name: &str, port: u16, read_only: bool) -> Self {
        let database = if engine == "postgres" { "postgres" } else { "" };
        let user = if engine == "postgres" {
            "postgres"
        } else {
            "root"
        };
        let connection = json!({
            "id": "a1", "name": name, "engine": engine, "port": port, "user": user,
            "read_only": read_only, "database": database,
        });
        Self::start(connection, "only-for-tests", None).await
    }

    async fn file(path: &std::path::Path) -> Self {
        let connection = json!({ "id": "a1", "name": "f", "engine": "sqlite", "file": path });
        Self::start(connection, "", Some("main")).await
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
            "{statement}: {ran}"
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
            let root = Peek::new(engine, &place.name, place.port, false).await;
            let mine = Peek::new(engine, &place.name, place.port, true).await;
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
            mine.ok(begin).await;
            mine.ok("COMMIT").await;
            root.ok(drop).await;
        }
    }
}

impl Peek {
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
        let root = Peek::new("mysql", &place.name, place.port, false).await;
        root.ok("DROP DATABASE IF EXISTS rn_harm").await;
        for statement in [
            "CREATE DATABASE rn_harm",
            "CREATE TABLE rn_harm.nk (a INT NULL UNIQUE, b INT)",
            "INSERT INTO rn_harm.nk VALUES (NULL, 1), (NULL, 2)",
            "CREATE TABLE rn_harm.pre (n VARCHAR(20), v INT, UNIQUE KEY (n(3)))",
            "INSERT INTO rn_harm.pre VALUES ('abcdef', 1)",
            "CREATE TABLE rn_harm.lat (id INT PRIMARY KEY, s VARCHAR(10) CHARACTER SET latin1)",
            "INSERT INTO rn_harm.lat VALUES (1, 'x')",
            "CREATE TABLE rn_harm.ci (k VARCHAR(10) PRIMARY KEY, v INT) COLLATE utf8mb4_0900_ai_ci",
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
        let root = Peek::new("postgres", &place.name, place.port, false).await;
        let mine = Peek::new("postgres", &place.name, place.port, false).await;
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
