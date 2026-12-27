//! Out of a database and into another one, which then has to be the same.

use crate::files::create;
use crate::tables::{fresh, values};
use crate::{login, mysqls, places};
use rownook_core::export::{self, Content, Options, Output, Report};
use rownook_core::import::{self, Nothing, Plan};
use rownook_core::job::Job;
use rownook_core::session::{Problem, Result, Session};
use rownook_core::sqlite::Sqlite;
use rownook_core::text::Format;
use rownook_core::wire::mysql::MySql;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

pub(crate) const EVERYTHING: Options = Options {
    content: Content::Everything,
    replace: true,
    routines: true,
};

/// A session of its own, because an export changes its settings.
async fn session(name: &str, schema: &str) -> Session {
    let place = places("m")
        .into_iter()
        .find(|place| place.name == name)
        .expect("the same place");
    let mut login = login(&place);
    login.database = Some(schema.to_owned());
    Session::MySql(Box::new(MySql::open(login).await.expect("a session")))
}

pub(crate) async fn export(
    session: &Session,
    schema: &str,
    options: &Options,
    path: &Path,
) -> Result<Report> {
    let names: Vec<String> = session
        .tables(schema)
        .await?
        .into_iter()
        .map(|table| table.name)
        .collect();
    let out = Output::create(path.to_owned()).await?;
    export::sql(session, schema, &names, options, out, &Job::default()).await
}

/// What the server knows of a schema, without the names of the schema itself.
pub(crate) async fn picture(session: &Session, schema: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for entry in session.tables(schema).await.expect("tables") {
        let table = session.table(schema, &entry.name).await.expect("a table");
        parts.push(table.create.replace(schema, "*"));
        for trigger in table.triggers {
            parts.push(format!(
                "{} {} {}",
                trigger.name, trigger.event, trigger.statement
            ));
        }
        let name = session.dialect().table(Some(schema), &entry.name);
        let order: Vec<String> = (1..=table.columns.len())
            .map(|place| place.to_string())
            .collect();
        let question = if matches!(session, Session::Postgres(_)) {
            format!("SELECT * FROM {name} r ORDER BY r::text")
        } else {
            format!("SELECT * FROM {name} ORDER BY {}", order.join(", "))
        };
        let rows = session.texts(&question).await.expect("rows");
        parts.push(format!("{rows:?}"));
    }
    parts
}

const EXTRAS: [&str; 9] = [
    "CREATE TABLE `odd ``name` (id INT PRIMARY KEY, g GEOMETRY, p INT, FOREIGN KEY (p) REFERENCES v2 (id)) ENGINE=InnoDB",
    "CREATE TABLE v2 (id INT AUTO_INCREMENT PRIMARY KEY, t TEXT) ENGINE=InnoDB AUTO_INCREMENT=77",
    "INSERT INTO v2 VALUES (0, 'zero'), (5, REPEAT('long; text -- \\' ', 90000))",
    "INSERT INTO `odd ``name` VALUES (1, ST_GeomFromText('POINT(1.5 -2)'), 5), (2, NULL, NULL)",
    "CREATE VIEW a_first AS SELECT * FROM z_last",
    "CREATE VIEW z_last AS SELECT id, t FROM v2",
    "CREATE TRIGGER keep BEFORE INSERT ON v2 FOR EACH ROW BEGIN IF NEW.t = ';;' THEN SET NEW.t = 'x'; END IF; END",
    "CREATE PROCEDURE twice(IN n INT) BEGIN SELECT n; SELECT n * 2; END",
    "CREATE FUNCTION half(n INT) RETURNS INT DETERMINISTIC RETURN n DIV 2",
];

async fn shop(name: &str, schema: &str) {
    let maker = session(name, "mysql").await;
    values(&maker, schema).await;
    maker
        .execute("SET foreign_key_checks = 0, sql_mode = 'NO_AUTO_VALUE_ON_ZERO'")
        .await
        .expect("settings");
    let _ = maker
        .execute("SET GLOBAL log_bin_trust_function_creators = 1")
        .await;
    // The views are made in the order that works, and named so that the file has to find it again.
    for place in [0, 1, 2, 3, 5, 4, 6, 7, 8] {
        let statement = EXTRAS[place];
        maker
            .execute(statement)
            .await
            .unwrap_or_else(|problem| panic!("{problem}: {statement}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn the_name_of_a_database_is_no_statement() {
    for (name, _) in mysqls().await {
        let schema = "rn\nDROP DATABASE x;";
        let maker = session(&name, "mysql").await;
        let place = maker.dialect().name(schema);
        fresh(&maker, &place, &["CREATE TABLE a (id INT)"]).await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("a.sql");
        export(&session(&name, schema).await, schema, &EVERYTHING, &path)
            .await
            .unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(
            !text.lines().any(|line| line.starts_with("DROP DATABASE")),
            "{name}: {text}"
        );
        maker
            .execute(&format!("DROP DATABASE {place}"))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn a_database_comes_back_equal() {
    for (name, _) in mysqls().await {
        shop(&name, "rn_out").await;
        let directory = tempfile::tempdir().unwrap();
        for file in ["shop.sql", "shop.sql.gz"] {
            let path = directory.path().join(file);
            let source = session(&name, "rn_out").await;
            let report = export(&source, "rn_out", &EVERYTHING, &path).await.unwrap();
            assert_eq!((report.tables, report.views), (3, 2), "{name}");
            assert_eq!(report.left_out, Vec::<String>::new(), "{name}");
            let maker = session(&name, "mysql").await;
            fresh(&maker, "rn_in", &[]).await;
            for _ in 0..2 {
                let target = session(&name, "rn_in").await;
                import::sql(&target, path.clone(), Arc::default())
                    .await
                    .unwrap();
            }
            let expected = picture(&session(&name, "rn_out").await, "rn_out").await;
            let found = picture(&session(&name, "rn_in").await, "rn_in").await;
            assert_eq!(found, expected, "{name} {file}");
            let routines = maker
                .texts("SELECT COUNT(*) FROM information_schema.routines WHERE routine_schema = 'rn_in'")
                .await
                .unwrap();
            assert_eq!(routines[0][0].as_deref(), Some("2"), "{name}");
        }
    }
}

fn container(name: &str) -> Option<String> {
    let image = format!(
        "{}:{}",
        &name[..name.find(char::is_numeric)?],
        &name[name.find(char::is_numeric)?..]
    );
    let found = Command::new("docker")
        .args([
            "ps",
            "--quiet",
            "--filter",
            "label=rownook-test",
            "--filter",
        ])
        .arg(format!("ancestor={image}"))
        .output()
        .ok()?;
    let id = String::from_utf8(found.stdout).ok()?.trim().to_owned();
    (!id.is_empty()).then_some(id)
}

/// The programs of the servers read our files, and we read theirs.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs servers"]
async fn works_with_the_programs_of_the_servers() {
    for (name, _) in mysqls().await {
        let Some(id) = container(&name) else {
            println!("{name}: not started by tools/servers, so its programs are not here");
            continue;
        };
        shop(&name, "rn_ours").await;
        let password = &places("m")
            .into_iter()
            .find(|place| place.name == name)
            .unwrap()
            .password;
        let is_maria = name.starts_with("maria");
        let (client, dump) = if is_maria {
            ("mariadb", "mariadb-dump")
        } else {
            ("mysql", "mysqldump")
        };
        let directory = tempfile::tempdir().unwrap();
        let ours = directory.path().join("ours.sql");
        export(
            &session(&name, "rn_ours").await,
            "rn_ours",
            &EVERYTHING,
            &ours,
        )
        .await
        .unwrap();
        let maker = session(&name, "mysql").await;
        fresh(&maker, "rn_theirs", &[]).await;
        let run = |arguments: &[&str], input: Option<&Path>| {
            let mut command = Command::new("docker");
            command
                .args(["exec", "-i", &id])
                .args(arguments)
                .arg(format!("-p{password}"));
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
        run(&[client, "-uroot", "rn_theirs"], Some(&ours));
        let expected = picture(&session(&name, "rn_ours").await, "rn_ours").await;
        assert_eq!(
            picture(&session(&name, "rn_theirs").await, "rn_theirs").await,
            expected,
            "{name}: ours"
        );

        // Its own position in a history of changes makes a file fit for no other database of the same server.
        let own: &[&str] = if is_maria {
            &[]
        } else {
            &["--set-gtid-purged=OFF"]
        };
        // Their file holds bytes that are no text at all.
        let theirs = directory.path().join("theirs.sql");
        std::fs::write(
            &theirs,
            run(
                &[&[dump, "-uroot", "--routines"], own, &["rn_ours"]].concat(),
                None,
            ),
        )
        .unwrap();
        // MySQL 8.0 writes a zero with its sign and loses the sign when it reads that. So its own program says what
        // the file means, and not the database that it came from.
        fresh(&maker, "rn_program", &[]).await;
        run(&[client, "-uroot", "rn_program"], Some(&theirs));
        let expected = picture(&session(&name, "rn_program").await, "rn_program").await;
        fresh(&maker, "rn_theirs", &[]).await;
        import::sql(&session(&name, "rn_theirs").await, theirs, Arc::default())
            .await
            .unwrap();
        let found = picture(&session(&name, "rn_theirs").await, "rn_theirs").await;
        assert_eq!(found, expected, "{name}: theirs");
    }
}

async fn file(directory: &Path, name: &str) -> Session {
    let path = directory.join(name);
    if !path.exists() {
        std::fs::rename(create(directory), &path).expect("an empty file");
    }
    Session::Sqlite(Sqlite::open(path, false).await.expect("a file"))
}

const FILE: &str = "
    CREATE TABLE p (id INTEGER PRIMARY KEY AUTOINCREMENT, t TEXT, b BLOB, r REAL, calc INTEGER AS (id * 2));
    INSERT INTO p (t, b, r) VALUES ('it''s; -- x', X'00FF', 0.1), (NULL, NULL, 9e999), ('', X'', -0.0), (char(0, 10), 'text', 3);
    DELETE FROM p WHERE id = 4;
    CREATE TABLE c (p INTEGER REFERENCES p, n, PRIMARY KEY (p, n)) WITHOUT ROWID;
    INSERT INTO c VALUES (1, 'a'), (1, 2);
    CREATE INDEX by_n ON c (n DESC);
    CREATE TRIGGER t AFTER INSERT ON c BEGIN UPDATE p SET t = 'x' WHERE id = 99; DELETE FROM c WHERE n = 99; END;
    CREATE VIEW a AS SELECT * FROM b;
    CREATE VIEW b AS SELECT id, t FROM p;
    CREATE VIRTUAL TABLE words USING fts5(word);
";

#[tokio::test]
async fn an_export_names_what_it_leaves_out() {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("make.sql");
    std::fs::write(&script, FILE).unwrap();
    let source = file(directory.path(), "source.sqlite").await;
    let made = import::sql(&source, script, Arc::default()).await.unwrap();
    assert_eq!(made.statements, 10);
    let path = directory.path().join("shop.sql");
    let report = export(&source, "main", &EVERYTHING, &path).await.unwrap();
    assert_eq!(
        (report.tables, report.views, report.rows),
        (2, 2, 5),
        "{:?}",
        report.left_out
    );
    assert_eq!(report.left_out, ["words: a virtual table"]);
}

#[tokio::test]
async fn a_file_comes_back_equal() {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("make.sql");
    let (plain, _) = FILE.split_once("CREATE VIRTUAL").unwrap();
    std::fs::write(&script, plain).unwrap();
    let source = file(directory.path(), "source.sqlite").await;
    import::sql(&source, script, Arc::default()).await.unwrap();
    let path = directory.path().join("shop.sql");
    let report = export(&source, "main", &EVERYTHING, &path).await.unwrap();
    assert_eq!((report.tables, report.views, report.rows), (2, 2, 5));
    let target = file(directory.path(), "target.sqlite").await;
    import::sql(&target, path.clone(), Arc::default())
        .await
        .unwrap();
    assert_eq!(
        picture(&target, "main").await,
        picture(&source, "main").await
    );
    for question in [
        "SELECT seq FROM sqlite_sequence",
        "SELECT quote(t), quote(b), quote(r), typeof(b) FROM p ORDER BY id",
        "SELECT name, sql FROM sqlite_schema ORDER BY name",
    ] {
        assert_eq!(
            target.texts(question).await,
            source.texts(question).await,
            "{question}"
        );
    }
    let again = import::sql(&target, path, Arc::default()).await;
    assert!(again.is_ok(), "what is there is replaced: {again:?}");
}

#[tokio::test]
async fn an_import_names_the_line_that_failed() {
    let directory = tempfile::tempdir().unwrap();
    let session = file(directory.path(), "a.sqlite").await;
    let script = directory.path().join("bad.sql");
    std::fs::write(&script, "CREATE TABLE a (x);\n\nINSERT INTO a\nVALUES (1);\n  nonsense;\nINSERT INTO a VALUES (2);\n").unwrap();
    let refused = import::sql(&session, script.clone(), Arc::default())
        .await
        .unwrap_err();
    assert!(
        refused.to_string().starts_with("Line 5: ")
            && refused.to_string().contains("2 statements before it"),
        "{refused}"
    );
    std::fs::write(&script, "BEGIN; INSERT INTO a VALUES (3);").unwrap();
    let refused = import::sql(&session, script.clone(), Arc::default())
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("not kept"), "{refused}");
    assert_eq!(
        session.texts("SELECT x FROM a").await.unwrap(),
        [[Some("1".to_owned())]]
    );
    std::fs::write(&script, [0xFF, 0xFE, b'S', 0]).unwrap();
    assert!(
        import::sql(&session, script.clone(), Arc::default())
            .await
            .is_err()
    );
    std::fs::write(&script, [0x1F, 0x8B, 8, 0, 1, 2]).unwrap();
    assert!(
        import::sql(&session, script.clone(), Arc::default())
            .await
            .is_err(),
        "half a packed file"
    );
    let job = Arc::new(Job::default());
    job.stop().await;
    std::fs::write(&script, "SELECT 1").unwrap();
    assert_eq!(
        import::sql(&session, script, job).await,
        Err(Problem::Stopped)
    );
}

fn plan(columns: &[Option<&str>], nothing: Nothing) -> Plan {
    Plan {
        separator: ',',
        header: true,
        nothing,
        columns: columns.iter().map(|name| name.map(str::to_owned)).collect(),
    }
}

async fn take(session: &Session, path: &Path, plan: &Plan) -> Result<import::Imported> {
    let table = session.table("main", "a").await?;
    import::csv(session, &table, path.to_owned(), plan, Arc::default()).await
}

#[tokio::test]
async fn a_table_comes_back_from_csv() {
    let directory = tempfile::tempdir().unwrap();
    let session = file(directory.path(), "a.sqlite").await;
    for statement in [
        "CREATE TABLE a (id INTEGER PRIMARY KEY, t TEXT, b BLOB, n NUMERIC NOT NULL DEFAULT 0)",
        "INSERT INTO a VALUES (1, 'a,\"b\"', X'00FF', 1.5), (2, NULL, NULL, 2), (3, '', X'', 3), (4, 'two' || char(13, 10) || 'lines', NULL, 4)",
    ] {
        session.execute(statement).await.unwrap();
    }
    let path = directory.path().join("a.csv");
    let out = Output::create(path.clone()).await.unwrap();
    let job = Job::default();
    let table = session.table("main", "a").await.unwrap();
    let report = export::result(
        &session,
        "SELECT * FROM a",
        Some(&table),
        Format::Csv,
        out,
        &job,
    )
    .await
    .unwrap();
    assert_eq!((report.rows, job.progress().rows), (4, 4));
    let look = import::look(path.clone(), None).await.unwrap();
    assert_eq!(
        (look.separator, &look.records[0]),
        (',', &["id", "t", "b", "n"].map(str::to_owned).to_vec())
    );
    let before = session
        .texts("SELECT id, quote(t), quote(b), quote(n) FROM a")
        .await
        .unwrap();
    let columns = [Some("id"), Some("t"), Some("b"), Some("n")];
    session.execute("DELETE FROM a").await.unwrap();
    let taken = take(&session, &path, &plan(&columns, Nothing::Empty))
        .await
        .unwrap();
    assert_eq!(taken.rows, 4);
    assert_eq!(
        session
            .texts("SELECT id, quote(t), quote(b), quote(n) FROM a")
            .await
            .unwrap(),
        before
    );

    let refused = take(&session, &path, &plan(&columns, Nothing::Empty))
        .await
        .unwrap_err();
    assert!(
        refused.to_string().starts_with("From line 2 on: "),
        "{refused}"
    );
    for (text, columns, message) in [
        (
            "id,t\n9,x,y\n",
            &[Some("id"), Some("t")][..],
            "Line 2: 3 fields in place of 2",
        ),
        (
            "id,t\n9,\"x\n",
            &[Some("id"), Some("t")],
            "Line 2: a quote that never closes",
        ),
        (
            "id,n\n9,\n",
            &[Some("id"), Some("n")],
            "Line 2: n: cannot be NULL",
        ),
        ("id,t\n9,x\n", &[None, None], "No column is chosen"),
        ("id,t\n9,x\n", &[Some("t"), Some("t")], "t is chosen twice"),
        (
            "id,t\n9,x\n",
            &[Some("nope"), None],
            "There is no column nope",
        ),
    ] {
        std::fs::write(&path, text).unwrap();
        let refused = take(&session, &path, &plan(columns, Nothing::Empty))
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), message);
    }
    std::fs::write(&path, "id,ignored,t\n9,x,NULL\n10,y,\"NULL\"\n11,z,\\N").unwrap();
    take(
        &session,
        &path,
        &plan(&[Some("id"), None, Some("t")], Nothing::Word),
    )
    .await
    .unwrap();
    let rows = session
        .texts("SELECT quote(t) FROM a WHERE id > 8 ORDER BY id")
        .await
        .unwrap();
    let rows: Vec<&str> = rows.iter().map(|row| row[0].as_deref().unwrap()).collect();
    assert_eq!(rows, ["NULL", "'NULL'", "'\\N'"]);
    assert_eq!(
        session.texts("SELECT COUNT(*) FROM a").await.unwrap()[0][0].as_deref(),
        Some("7")
    );
}

#[tokio::test]
async fn an_export_of_something_else_leaves_no_file() {
    let directory = tempfile::tempdir().unwrap();
    let session = file(directory.path(), "a.sqlite").await;
    let path: PathBuf = directory.path().join("x.json");
    for statement in ["SELECT nope", "CREATE TABLE z (a)"] {
        let out = Output::create(path.clone()).await.unwrap();
        let result = export::result(
            &session,
            statement,
            None,
            Format::Json,
            out,
            &Job::default(),
        )
        .await;
        assert!(result.is_err(), "{statement}");
    }
    let job = Job::default();
    job.stop().await;
    let out = Output::create(path.clone()).await.unwrap();
    let result = export::result(&session, "SELECT 1", None, Format::Json, out, &job).await;
    assert_eq!(result, Err(Problem::Stopped));
    assert_eq!(
        std::fs::read_dir(directory.path()).unwrap().count(),
        1,
        "only the database"
    );
}

#[tokio::test]
async fn rows_come_back_from_statements() {
    let directory = tempfile::tempdir().unwrap();
    let session = file(directory.path(), "a.sqlite").await;
    for statement in [
        "CREATE TABLE \"a \"\"; b\" (id INTEGER PRIMARY KEY, \"x\"\"y\" BLOB)",
        "INSERT INTO \"a \"\"; b\" VALUES (1, X'0027'), (2, 'it''s'), (3, NULL)",
    ] {
        session.execute(statement).await.unwrap();
    }
    let path = directory.path().join("a.sql");
    let table = session.table("main", "a \"; b").await.unwrap();
    let question = "SELECT id, quote(\"x\"\"y\") FROM \"a \"\"; b\"";
    let before = session.texts(question).await.unwrap();
    let out = Output::create(path.clone()).await.unwrap();
    let all = "SELECT * FROM \"a \"\"; b\"";
    export::result(
        &session,
        all,
        Some(&table),
        Format::Insert,
        out,
        &Job::default(),
    )
    .await
    .unwrap();
    session.execute("DELETE FROM \"a \"\"; b\"").await.unwrap();
    import::sql(&session, path, Arc::default()).await.unwrap();
    assert_eq!(session.texts(question).await.unwrap(), before);
}
