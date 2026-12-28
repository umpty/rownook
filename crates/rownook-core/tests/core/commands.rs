//! The whole core through its one door, the way a window uses it.

use crate::files::create;
use rownook_core::commands::{Core, Notice, Secrets};
use rownook_core::session::{Problem, Result};
use rownook_core::store::Store;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
pub(crate) struct Memory(Mutex<HashMap<String, String>>);

impl Memory {
    fn known(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Secrets for Memory {
    fn get(&self, id: &str) -> Result<Option<String>, String> {
        Ok(self.known().get(id).cloned())
    }

    fn set(&self, id: &str, password: &str) -> Result<(), String> {
        self.known().insert(id.to_owned(), password.to_owned());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        self.known().remove(id);
        Ok(())
    }
}

/// A system without a place for passwords.
struct Nowhere;

impl Secrets for Nowhere {
    fn get(&self, _: &str) -> Result<Option<String>, String> {
        Err("no store".to_owned())
    }

    fn set(&self, _: &str, _: &str) -> Result<(), String> {
        Err("no store".to_owned())
    }

    fn delete(&self, _: &str) -> Result<(), String> {
        Err("no store".to_owned())
    }
}

struct Desk {
    core: Arc<Core>,
    workspace: Value,
    directory: tempfile::TempDir,
}

impl Desk {
    async fn new(statements: &str) -> Self {
        let directory = tempfile::tempdir().expect("a directory for tests");
        let file = create(directory.path());
        let store = Store::open(directory.path().join("store")).expect("a store");
        let (core, _) = Core::new(store, Box::new(Memory::default()), Vec::new());
        let connection = json!({ "id": "a1", "name": "shop", "engine": "sqlite", "file": file });
        let opened = core
            .call("connect", json!({ "connection": connection }))
            .await
            .expect("the file opens");
        let desk = Self {
            core,
            workspace: opened["workspace"].clone(),
            directory,
        };
        let query = desk.query().await;
        for statement in statements.split(';').filter(|one| !one.trim().is_empty()) {
            let ran = desk.run(&query, statement).await;
            assert_eq!(ran["problem"], Value::Null, "{statement}");
        }
        desk
    }

    async fn call(&self, name: &str, mut input: Value) -> Result<Value> {
        input["workspace"] = self.workspace.clone();
        self.core.call(name, input).await
    }

    async fn query(&self) -> Value {
        self.call("open-query", json!({ "schema": "main" }))
            .await
            .expect("a query")
    }

    async fn run(&self, query: &Value, statement: &str) -> Value {
        self.call("run", json!({ "query": query, "statement": statement }))
            .await
            .expect("an answer")
    }

    async fn browse(&self, table: &str) -> Value {
        let input = json!({ "schema": "main", "table": table });
        let sheet = self.call("browse", input).await.expect("a table")["sheet"].clone();
        self.call("turn", json!({ "sheet": sheet, "to": "start" }))
            .await
            .expect("a page");
        sheet
    }
}

#[tokio::test]
async fn looks_changes_and_looks_again() {
    let desk = Desk::new(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, n TEXT); INSERT INTO a VALUES (1, 'one'), (2, NULL), (3, '')",
    )
    .await;
    let tables = desk
        .call("tables", json!({ "schema": "main" }))
        .await
        .unwrap();
    assert_eq!(tables[0]["name"], "a");
    let names = desk
        .call("names", json!({ "schema": "main" }))
        .await
        .unwrap();
    assert_eq!(names, json!([["a", ["id", "n"]]]));
    let sheet = desk.browse("a").await;
    let window = json!({ "sheet": sheet, "from": 0, "count": 10 });
    let cells = desk.call("cells", window.clone()).await.unwrap();
    assert_eq!(cells, json!([["1", "one"], ["2", null], ["3", ""]]));
    assert_eq!(
        desk.call("count", json!({ "sheet": sheet })).await.unwrap(),
        3
    );

    let changes = json!({ "sheet": sheet, "changes": [
        { "action": "update", "row": 1, "values": { "n": { "kind": "text", "value": "it's" } } },
        { "action": "delete", "row": 2 },
    ] });
    let plan = desk.call("plan", changes.clone()).await.unwrap();
    assert_eq!(
        plan["steps"][0]["statement"],
        "UPDATE \"main\".\"a\" SET \"n\" = 'it''s' WHERE \"id\" = 2"
    );
    assert_eq!(plan["steps"][1]["row"], "\"id\" = 3");
    let applied = desk.call("apply", changes).await.unwrap();
    assert_eq!(applied["applied"]["rows"], 2);
    assert_eq!(applied["extent"]["count"], 2);
    let cells = desk.call("cells", window).await.unwrap();
    assert_eq!(cells, json!([["1", "one"], ["2", "it's"]]));

    let text = json!({ "sheet": sheet, "from": 0, "to": 1, "format": "insert" });
    assert_eq!(
        desk.call("text", text).await.unwrap(),
        "INSERT INTO \"a\" (\"id\", \"n\") VALUES (1, 'one');\nINSERT INTO \"a\" (\"id\", \"n\") VALUES (2, 'it''s');\n"
    );
    let far = json!({ "sheet": sheet, "from": 0, "to": 9, "format": "csv" });
    assert!(
        desk.call("text", far).await.is_err(),
        "rows that are not there are no empty rows"
    );

    desk.call("close-sheet", json!({ "sheet": sheet }))
        .await
        .unwrap();
    assert!(desk.call("count", json!({ "sheet": sheet })).await.is_err());
    let structure = desk
        .call("structure", json!({ "schema": "main", "table": "a" }))
        .await
        .unwrap();
    assert_eq!(structure["columns"][1]["name"], "n");
}

#[tokio::test]
async fn runs_statements_and_remembers_them() {
    let desk = Desk::new("CREATE TABLE a (id INTEGER PRIMARY KEY)").await;
    let query = desk.query().await;
    let text = "SELECT '\u{1f511}'; DELETE FROM a; -- end";
    let found = desk
        .call("statements", json!({ "query": query, "text": text }))
        .await
        .unwrap();
    assert_eq!(
        (&found[1]["start"], &found[1]["end"]),
        (&json!(13), &json!(26)),
        "counted as a window counts"
    );
    assert_eq!(
        (&found[1]["danger"], &found[1]["target"]),
        (&json!("delete"), &json!("a"))
    );
    let ran = desk.run(&query, "INSERT INTO a VALUES (7), (8)").await;
    assert_eq!(ran["parts"][0]["outcome"]["affected"], 2);
    let reach = json!({ "query": query, "target": "a" });
    assert_eq!(desk.call("reach", reach).await.unwrap(), 2);
    let injected = json!({ "query": query, "target": "a WHERE 1" });
    assert!(desk.call("reach", injected).await.is_err());
    let injected = json!({ "query": query, "target": "a; DELETE FROM a" });
    assert!(desk.call("reach", injected).await.is_err());

    let ran = desk.run(&query, "BEGIN").await;
    assert_eq!(ran["transaction"], "open");
    let ran = desk.run(&query, "SELECT id FROM a").await;
    let sheet = &ran["parts"][0]["sheet"];
    assert_eq!(
        desk.call("cells", json!({ "sheet": sheet, "from": 1, "count": 5 }))
            .await
            .unwrap(),
        json!([["8"]])
    );
    let value = desk
        .call("value", json!({ "sheet": sheet, "row": 0, "column": 0 }))
        .await
        .unwrap();
    assert_eq!(value["text"], "7");
    let copied = json!({ "sheet": sheet, "from": 0, "to": 1, "format": "csv" });
    assert_eq!(desk.call("text", copied).await.unwrap(), "id\r\n7\r\n8\r\n");
    assert_eq!(desk.run(&query, "ROLLBACK").await["transaction"], "none");

    let ran = desk.run(&query, "SELECT nope").await;
    assert!(
        ran["problem"]["text"].as_str().unwrap().contains("nope"),
        "{ran}"
    );
    let ran = desk
        .run(&query, "CREATE USER a IDENTIFIED BY 'marker' no_such_name")
        .await;
    assert!(ran["problem"].is_object());
    desk.run(&query, "SELECT 'marker' AS password").await;
    let history = desk.call("history", json!({})).await.unwrap();
    let text = history.to_string();
    assert!(
        text.contains("SELECT nope") && !text.contains("IDENTIFIED BY 'marker'"),
        "{text}"
    );
    let entries = history.as_array().unwrap();
    let hidden = entries
        .iter()
        .find(|one| one["statement"].as_str().unwrap().contains("no_such_name"))
        .unwrap();
    assert_eq!(hidden["masked"], true);
    assert_eq!(
        hidden["problem"], "Error 1",
        "only the code of a problem is kept when a text was hidden"
    );
    let plain = entries
        .iter()
        .find(|one| one["statement"].as_str().unwrap().contains("AS password"))
        .unwrap();
    assert_eq!(plain["masked"], false, "a text that is no password stays");
    assert_eq!(plain["statement"], "SELECT 'marker' AS password");
    desk.call("close-query", json!({ "query": query, "text": "" }))
        .await
        .unwrap();
    desk.call("clear-history", json!({})).await.unwrap();
    assert_eq!(desk.call("history", json!({})).await.unwrap(), json!([]));
}

#[tokio::test]
async fn a_connection_for_reading_changes_nothing() {
    let desk = Desk::new("CREATE TABLE a (id INTEGER PRIMARY KEY); INSERT INTO a VALUES (1)").await;
    let connection = json!({ "engine": "sqlite", "read_only": true, "file": desk.directory.path().join("shop.sqlite") });
    let opened = desk
        .core
        .call("connect", json!({ "connection": connection }))
        .await
        .unwrap();
    let at = |input: Value| {
        let mut input = input;
        input["workspace"] = opened["workspace"].clone();
        input
    };
    let browsed = desk
        .core
        .call("browse", at(json!({ "schema": "main", "table": "a" })))
        .await
        .unwrap();
    assert_eq!(browsed["locked"], "read-only");
    let changes =
        json!({ "sheet": browsed["sheet"], "changes": [{ "action": "insert", "values": {} }] });
    assert!(desk.core.call("apply", changes).await.is_err());
    let query = desk.core.call("open-query", at(json!({}))).await.unwrap();
    let ran = desk
        .core
        .call(
            "run",
            json!({ "query": query, "statement": "DELETE FROM a" }),
        )
        .await
        .unwrap();
    assert!(
        ran["problem"]["text"]
            .as_str()
            .unwrap()
            .contains("readonly"),
        "{ran}"
    );
    let script = desk.directory.path().join("in.sql");
    std::fs::write(&script, "DELETE FROM a").unwrap();
    let file = desk.grant("in.sql");
    let import = at(json!({ "schema": "main", "file": file }));
    let refused = desk.core.call("import", import).await.unwrap_err();
    assert!(refused.to_string().contains("only for reading"));
    desk.core.call("disconnect", at(json!({}))).await.unwrap();
    assert!(
        desk.core
            .call("tables", at(json!({ "schema": "main" })))
            .await
            .is_err()
    );
}

fn holds(directory: &Path, word: &str) -> bool {
    std::fs::read_dir(directory)
        .expect("a directory")
        .any(|entry| {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                holds(&path, word)
            } else {
                let content = std::fs::read(path).expect("a file");
                content
                    .windows(word.len())
                    .any(|window| window == word.as_bytes())
            }
        })
}

#[tokio::test]
async fn a_password_is_in_no_file() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("store")).unwrap();
    let (core, _) = Core::new(store, Box::new(Memory::default()), Vec::new());
    let input = json!({ "connection": { "name": "shop", "engine": "mysql", "port": 1 }, "password": "marker-pw" });
    let saved = core.call("save-connection", input).await.unwrap();
    assert_eq!(saved["trouble"], Value::Null);
    let connection = saved["connection"].clone();
    let refused = core
        .call("connect", json!({ "connection": connection }))
        .await
        .unwrap_err();
    assert!(!format!("{refused:?}").contains("marker-pw"));
    assert!(!holds(directory.path(), "marker-pw"));
    assert!(
        !core
            .call("connections", json!({}))
            .await
            .unwrap()
            .to_string()
            .contains("marker-pw")
    );
    core.call("delete-connection", json!({ "id": connection["id"] }))
        .await
        .unwrap();
    assert_eq!(
        core.call("connections", json!({})).await.unwrap(),
        json!([])
    );
}

#[tokio::test]
async fn without_a_store_for_passwords_it_asks_each_time() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("store")).unwrap();
    let (core, _) = Core::new(store, Box::new(Nowhere), Vec::new());
    let input = json!({ "connection": { "name": "shop", "engine": "mysql", "port": 1 }, "password": "marker-pw" });
    let saved = core.call("save-connection", input).await.unwrap();
    assert_eq!(saved["trouble"], "no store");
    assert!(!holds(directory.path(), "marker-pw"));
    let answer = core
        .call("connect", json!({ "connection": saved["connection"] }))
        .await
        .unwrap();
    assert_eq!(
        answer,
        json!({ "needs": "password", "trouble": "no store" })
    );
}

#[tokio::test]
async fn hands_questions_over() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("store")).unwrap();
    let (core, mut notices) = Core::new(store, Box::new(Nowhere), Vec::new());
    let asking = tokio::spawn({
        let core = Arc::clone(&core);
        async move { core.ask("Password?".to_owned(), true).await }
    });
    let Some(Notice::Question { id, secret, .. }) = notices.recv().await else {
        panic!("nobody was asked");
    };
    assert!(secret);
    core.call("answer", json!({ "id": id, "answer": "x" }))
        .await
        .unwrap();
    assert_eq!(asking.await.unwrap().as_deref(), Some("x"));
}

#[tokio::test]
async fn refuses_what_it_does_not_know() {
    let desk = Desk::new("").await;
    for (name, input) in [
        ("open-file", json!({})),
        ("cells", json!({ "sheet": "x" })),
        ("cells", json!({ "sheet": 99, "from": 0, "count": 1 })),
        ("drafts", json!({ "id": "../../etc/passwd" })),
        ("browse", json!({ "schema": "main", "table": "nope" })),
    ] {
        let refused = desk.call(name, input).await;
        assert!(
            matches!(refused, Err(Problem::Refused { .. })),
            "{name}: {refused:?}"
        );
    }
    let drafts = json!({ "id": "a1", "texts": ["SELECT 1"] });
    desk.call("drafts", drafts).await.unwrap();
    assert_eq!(
        desk.call("drafts", json!({ "id": "a1" })).await.unwrap(),
        json!(["SELECT 1"])
    );
    let kept = json!({ "favourites": [{ "name": "one", "statement": "SELECT 1" }] });
    desk.call("save-favourites", kept.clone()).await.unwrap();
    assert_eq!(
        desk.call("favourites", json!({})).await.unwrap(),
        kept["favourites"]
    );
}

#[tokio::test]
async fn shows_a_long_value_when_it_is_asked_for() {
    let desk = Desk::new(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, t TEXT, b BLOB); INSERT INTO a VALUES (1, replace(hex(zeroblob(2000)), '00', 'x'), zeroblob(40)); CREATE VIEW v AS SELECT * FROM a",
    )
    .await;
    let sheet = desk.browse("a").await;
    let input = json!({ "sheet": sheet, "from": 0, "count": 1 });
    let cells = desk.call("cells", input).await.unwrap();
    assert_eq!(cells[0][1]["start"].as_str().unwrap().len(), 300);
    assert_eq!(cells[0][2]["more"], true);
    let place = |column: usize| json!({ "sheet": sheet, "row": 0, "column": column });
    let value = desk.call("value", place(1)).await.unwrap();
    assert_eq!(
        (value["text"].as_str().unwrap().len(), &value["bytes"]),
        (2000, &json!(2000))
    );
    let value = desk.call("value", place(2)).await.unwrap();
    assert_eq!(value["hex"].as_str().unwrap().len(), 80);
    assert!(desk.call("value", place(9)).await.is_err());
    for to in ["end", "forward", "back", "start"] {
        let extent = desk
            .call("turn", json!({ "sheet": sheet, "to": to }))
            .await
            .unwrap();
        assert_eq!(extent["count"], 1);
    }
    let input = json!({ "schema": "main", "table": "v" });
    assert_eq!(desk.call("browse", input).await.unwrap()["locked"], "view");
}

#[tokio::test]
async fn stops_what_runs_in_a_tab() {
    let desk = Arc::new(Desk::new("").await);
    let query = desk.query().await;
    let running = tokio::spawn({
        let (desk, query) = (Arc::clone(&desk), query.clone());
        async move {
            desk.run(&query, "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT COUNT(*) FROM c").await
        }
    });
    while !running.is_finished() {
        desk.call("stop", json!({ "query": query })).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(running.await.unwrap()["problem"]["text"], "Stopped");
}

impl Desk {
    /// What the program does when somebody chooses a file in the dialog.
    fn grant(&self, name: &str) -> Value {
        let granted = self.core.grant(self.directory.path().join(name));
        granted.expect("a word for the file")["file"].clone()
    }

    async fn finish(&self, job: Value) -> Value {
        loop {
            let state = self
                .call("job", json!({ "job": job }))
                .await
                .expect("a state");
            if state["done"] != Value::Null || state["problem"] != Value::Null {
                return state;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test]
async fn moves_rows_through_files_that_were_chosen() {
    let desk = Desk::new(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, n TEXT); INSERT INTO a VALUES (1, 'x'), (2, NULL)",
    )
    .await;
    let read = |name: &str| std::fs::read_to_string(desk.directory.path().join(name));
    let options = json!({ "content": "everything", "replace": true });
    let mut wanted =
        json!({ "schema": "main", "tables": ["a"], "options": options, "file": "/tmp/x" });
    let refused = desk.call("export", wanted.clone()).await;
    assert!(refused.is_err(), "the page cannot name a file by itself");
    wanted["file"] = desk.grant("a.sql");
    let state = desk
        .finish(desk.call("export", wanted).await.unwrap())
        .await;
    assert_eq!(
        (&state["done"]["rows"], &state["done"]["tables"]),
        (&json!(2), &json!(1)),
        "{state}"
    );

    let sheet = desk.browse("a").await;
    let file = desk.grant("a.csv");
    let csv = json!({ "sheet": sheet, "format": "csv", "file": file });
    let state = desk
        .finish(desk.call("export-result", csv).await.unwrap())
        .await;
    assert_eq!(state["problem"], Value::Null);
    assert_eq!(read("a.csv").unwrap(), "id,n\r\n1,x\r\n2,\r\n");

    let query = desk.query().await;
    desk.run(&query, "DELETE FROM a").await;
    let look = desk
        .call("look-csv", json!({ "file": file }))
        .await
        .unwrap();
    assert_eq!(look["records"][1], json!(["1", "x"]));
    let plan =
        json!({ "separator": ",", "header": true, "nothing": "empty", "columns": ["id", "n"] });
    let csv = json!({ "schema": "main", "file": file, "table": "a", "plan": plan });
    let state = desk
        .finish(desk.call("import", csv.clone()).await.unwrap())
        .await;
    assert_eq!(state["done"]["rows"], 2, "{state}");
    let state = desk.finish(desk.call("import", csv).await.unwrap()).await;
    assert!(
        state["problem"].as_str().unwrap().contains("UNIQUE"),
        "{state}"
    );
    let sql = json!({ "schema": "main", "file": desk.grant("a.sql") });
    let state = desk.finish(desk.call("import", sql).await.unwrap()).await;
    assert_eq!(state["problem"], Value::Null);
}

#[tokio::test]
async fn exports_what_a_query_sees() {
    let desk = Desk::new("CREATE TABLE a (id INTEGER PRIMARY KEY); INSERT INTO a VALUES (1)").await;
    let query = desk.query().await;
    let export = |statement: &str, name: &str| json!({ "query": query, "statement": statement, "format": "json", "file": desk.grant(name) });
    let never = export("SELECT id FROM a", "a.json");
    let state = desk
        .finish(desk.call("export-result", never.clone()).await.unwrap())
        .await;
    assert!(
        state["problem"].is_string(),
        "nothing ran here yet: {state}"
    );
    desk.run(&query, "BEGIN").await;
    desk.run(&query, "INSERT INTO a VALUES (2)").await;
    let state = desk
        .finish(desk.call("export-result", never).await.unwrap())
        .await;
    assert_eq!(
        state["done"]["rows"], 2,
        "also what is not committed: {state}"
    );
    let refused = desk
        .call("export-result", export("DELETE FROM a", "b.json"))
        .await;
    assert!(refused.is_err());

    let endless = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c";
    let job = desk
        .call("export-result", export(endless, "c.json"))
        .await
        .unwrap();
    while desk.call("job", json!({ "job": job })).await.unwrap()["rows"] == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    desk.call("stop-job", json!({ "job": job })).await.unwrap();
    let state = desk.finish(job.clone()).await;
    assert_eq!(state["problem"], "Stopped");
    assert!(!desk.directory.path().join("c.json").exists());
    assert!(!desk.directory.path().join("c.json.part").exists());
    assert!(
        desk.call("job", json!({ "job": job })).await.is_err(),
        "it is told once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn at_the_end_no_copy_of_a_file_is_left() {
    let desk = Desk::new("CREATE TABLE a (id INTEGER PRIMARY KEY)").await;
    let path = desk.directory.path().join("a.sql");
    std::fs::write(&path, "CREATE TABLE b (id int); INSERT INTO b VALUES (1);").expect("a file");
    for _ in 0..5 {
        let file = desk.grant("a.sql");
        let job = desk.call("open-dump", json!({ "file": file })).await;
        let state = desk.finish(job.expect("a job")).await;
        let at = json!({ "workspace": state["done"]["workspace"], "schema": "main", "table": "b" });
        let browsed = desk.core.call("browse", at.clone()).await.expect("a table");
        let turn = json!({ "sheet": browsed["sheet"], "to": "start" });
        desk.core.call("turn", turn).await.expect("a page");
        let query = desk.core.call("open-query", at).await.expect("a query");
        let run = json!({ "query": query, "statement": "SELECT * FROM b" });
        desk.core.call("run", run).await.expect("an answer");
    }
    let copies = desk.directory.path().join("store/copies");
    let count = || std::fs::read_dir(&copies).expect("the copies").count();
    assert_eq!(count(), 5);
    desk.core.close();
    assert_eq!(count(), 0);
}

#[tokio::test]
async fn a_tab_comes_back_letter_for_letter() {
    let desk = Desk::new("CREATE TABLE a (id INTEGER PRIMARY KEY)").await;
    let texts: Vec<String> = [
        "SELECT * FROM wp_options WHERE option_name = 'siteurl'",
        "SELECT \"userPassword\", \"Name\" FROM \"Users\" WHERE \"Id\" = 5",
        "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1 -- checks the password $$",
        "CREATE FUNCTION g() RETURNS text AS $body$ SELECT 'it''s' $body$ LANGUAGE sql",
        "UPDATE users SET name = 'Robert', password_reset = 0 WHERE id = 5",
        "ALTER USER a IDENTIFIED BY 'marker'; SELECT 'keep'",
        "CREATE SERVER s FOREIGN DATA WRAPPER x OPTIONS (password 'marker')",
        "CREATE USER MAPPING FOR a SERVER s OPTIONS (user 'a', pass 'marker')",
        "ALTER ROLE r PASSWORD $$marker$$",
        "CREATE SUBSCRIPTION s CONNECTION 'host=h password=marker' PUBLICATION p",
        "SET PASSWORD FOR a = 'marker'",
        "DROP DATABASE IF EXISTS rn_ro;\nCREATE TABLE rn_x.nk (a INT NULL UNIQUE, b INT);\nINSERT INTO rn_x.t VALUES (1, '2024-10-27 00:30:00', 7)",
        "CREATE TABLE rn_harm.lat (id INT PRIMARY KEY, s VARCHAR(10) CHARACTER SET latin1)",
        "SELECT set_config('default_transaction_read_only', 'off', false)",
        "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x",
        "SELECT '\u{1f511} \u{20ac}', \"a\\\"b\"",
    ]
    .iter()
    .map(|text| (*text).to_owned())
    .collect();
    desk.core
        .call("drafts", json!({ "id": "a1", "texts": texts }))
        .await
        .unwrap();
    let back = desk
        .core
        .call("drafts", json!({ "id": "a1" }))
        .await
        .unwrap();
    assert_eq!(back, json!(texts));
}
