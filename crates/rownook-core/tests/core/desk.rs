//! The core with a server, through its one door.

use crate::commands::Memory;
use crate::{login, places};
use rownook_core::commands::Core;
use rownook_core::session::Session;
use rownook_core::store::Store;
use rownook_core::wire::mysql::MySql;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

async fn call(core: &Core, name: &str, input: Value) -> Value {
    core.call(name, input)
        .await
        .unwrap_or_else(|problem| panic!("{name}: {problem:?}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
#[expect(clippy::too_many_lines, reason = "one day at one desk")]
async fn works_with_a_server_from_start_to_end() {
    for place in places("m") {
        // Its connections are ended below, and those of the other tests are not.
        let root = MySql::open(login(&place)).await.unwrap();
        let root = Session::MySql(Box::new(root));
        for statement in [
            "DROP USER IF EXISTS rn_desk",
            "CREATE USER rn_desk IDENTIFIED BY 'only for tests'",
            "GRANT ALL ON *.* TO rn_desk",
        ] {
            root.execute(statement).await.unwrap();
        }
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("store")).unwrap();
        let (core, _) = Core::new(store, Box::new(Memory::default()), Vec::new());
        let connection = json!({
            "id": "a1", "name": place.name, "engine": "mysql", "port": place.port, "time_zone": "+00:00",
            "user": "rn_desk",
        });
        let needs = call(&core, "connect", json!({ "connection": connection })).await;
        assert_eq!(needs["needs"], "password", "{needs}");
        let input = json!({ "connection": connection, "password": "only for tests" });
        let opened = call(&core, "connect", input).await;
        assert_eq!(opened["zone"], "+00:00");
        assert_eq!(opened["schema"], Value::Null);
        let workspace = &opened["workspace"];
        let query = call(&core, "open-query", json!({ "workspace": workspace })).await;
        let run = async |statement: &str| {
            let input = json!({ "query": query, "statement": statement });
            call(&core, "run", input).await
        };
        for statement in [
            "DROP DATABASE IF EXISTS rn_desk",
            "CREATE DATABASE rn_desk",
            "USE rn_desk",
            "CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, n INT, e ENUM('x','y'))",
            "INSERT INTO a (n) VALUES (1), (2), (3)",
        ] {
            assert_eq!(run(statement).await["problem"], Value::Null, "{statement}");
        }
        assert_eq!(run("SELECT 1").await["schema"], "rn_desk");
        let input = json!({ "query": query, "target": "a" });
        assert_eq!(
            call(&core, "reach", input).await,
            3,
            "counted in the schema of the query"
        );
        let at = json!({ "workspace": workspace, "schema": "rn_desk", "table": "a" });
        assert_eq!(call(&core, "tables", at.clone()).await[0]["name"], "a");
        assert_eq!(
            call(&core, "names", at.clone()).await,
            json!([["a", ["id", "n", "e"]]])
        );
        let browsed = call(&core, "browse", at.clone()).await;
        let sheet = &browsed["sheet"];
        call(&core, "turn", json!({ "sheet": sheet, "to": "end" })).await;
        let insert = json!({ "sheet": sheet, "changes": [
            { "action": "insert", "values": { "n": { "kind": "text", "value": "4" } } },
        ] });
        call(&core, "plan", insert.clone()).await;
        assert_eq!(call(&core, "apply", insert).await["extent"]["count"], 4);

        // Everybody else is thrown out, the way a server that starts again does.
        let threads = run("SELECT id FROM information_schema.processlist WHERE id <> CONNECTION_ID() AND user = 'rn_desk'").await;
        assert!(threads["parts"][0]["count"].as_u64() >= Some(1));
        for thread in lines(&core, &threads).await {
            run(&format!("KILL {thread}")).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let again = core.call("tables", at.clone()).await;
        if again.is_err() {
            call(&core, "tables", at.clone()).await;
        }

        // A tab that lost its connection says so, and one that lost a transaction does nothing.
        let victim = call(
            &core,
            "open-query",
            json!({ "workspace": workspace, "schema": "rn_desk" }),
        )
        .await;
        let ask = async |statement: &str| {
            core.call("run", json!({ "query": victim, "statement": statement }))
                .await
        };
        ask("START TRANSACTION").await.unwrap();
        ask("UPDATE a SET n = 9 WHERE id = 1").await.unwrap();
        let own = ask("SELECT CONNECTION_ID()").await.unwrap();
        run(&format!("KILL {}", lines(&core, &own).await[0])).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let lost = ask("UPDATE a SET n = 9 WHERE id = 2").await.unwrap();
        assert!(
            lost["problem"]["text"]
                .as_str()
                .unwrap()
                .contains("Connection lost"),
            "{lost}"
        );
        let refused = ask("UPDATE a SET n = 9 WHERE id = 2").await.unwrap_err();
        assert!(refused.to_string().contains("transaction"), "{refused}");
        let next = ask("SELECT SUM(n) FROM a").await.unwrap();
        assert_eq!(
            lines(&core, &next).await,
            ["10"],
            "{}: nothing of it was kept",
            place.name
        );

        let slow = tokio::spawn({
            let core = Arc::clone(&core);
            let input = json!({ "query": victim, "statement": "SELECT SLEEP(20) FROM a" });
            async move { core.call("run", input).await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = Instant::now();
        call(&core, "stop", json!({ "query": victim })).await;
        slow.await.unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "{}", place.name);
        for query in [&query, &victim] {
            call(&core, "close-query", json!({ "query": query, "text": "" })).await;
        }
        call(&core, "disconnect", json!({ "workspace": workspace })).await;
    }
}

/// The first column of the first result.
async fn lines(core: &Core, ran: &Value) -> Vec<String> {
    let input = json!({ "sheet": ran["parts"][0]["sheet"], "from": 0, "count": 100 });
    let cells = call(core, "cells", input).await;
    let rows = cells.as_array().expect("rows");
    rows.iter()
        .map(|row| row[0].as_str().expect("a text").to_owned())
        .collect()
}
