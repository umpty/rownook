//! Files of statements that are used as databases, without a server.

use rownook_core::browse::{Browser, Filter, Operator, Sort, View};
use rownook_core::dump::Dump;
use rownook_core::edit::{Change, Input};
use rownook_core::job::Job;
use rownook_core::session::{Engine, Problem, Result, Session};
use rownook_core::sqlite::Sqlite;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) struct Opened {
    pub(crate) directory: tempfile::TempDir,
    pub(crate) dump: Arc<Dump>,
    pub(crate) session: Session,
}

pub(crate) fn read(name: &str, content: &[u8]) -> Result<(tempfile::TempDir, Dump)> {
    let directory = tempfile::tempdir().map_err(Problem::refused)?;
    let path = directory.path().join(name);
    std::fs::write(&path, content).map_err(Problem::refused)?;
    let copies = directory.path().join("copies");
    let dump = Dump::open(path, &copies, &Arc::new(Job::default()))?;
    Ok((directory, dump))
}

impl Opened {
    pub(crate) async fn new(name: &str, content: &[u8]) -> Self {
        let (directory, dump) = read(name, content).expect("a dump");
        let dump = Arc::new(dump);
        let session = Sqlite::open_copy(Arc::clone(&dump), None).await;
        Self {
            directory,
            session: Session::Sqlite(session.expect("a session")),
            dump,
        }
    }

    async fn text(content: &str) -> Self {
        Self::new("shop.sql", content.as_bytes()).await
    }

    pub(crate) async fn run(&self, statement: &str) {
        let done = self.session.execute(statement).await;
        done.unwrap_or_else(|problem| panic!("{problem}: {statement}"));
    }

    pub(crate) async fn rows(&self, statement: &str) -> Vec<String> {
        let rows = self.session.texts(statement).await;
        rows.unwrap_or_else(|problem| panic!("{problem}: {statement}"))
            .into_iter()
            .map(|row| {
                let cells = row
                    .into_iter()
                    .map(|cell| cell.unwrap_or_else(|| "NULL".to_owned()));
                cells.collect::<Vec<String>>().join("|")
            })
            .collect()
    }

    pub(crate) fn save(&self, name: &str) -> Result<Vec<u8>> {
        let path = self.directory.path().join(name);
        self.dump.save(path.clone(), &Job::default())?;
        std::fs::read(path).map_err(Problem::refused)
    }

    fn saved(&self) -> String {
        String::from_utf8(self.save("saved.sql").expect("saved")).expect("UTF-8")
    }

    async fn browse(&self, schema: &str, table: &str, view: View) -> Browser {
        let table = self.session.table(schema, table).await.expect("the table");
        let mut browser =
            Browser::new(self.session.dialect(), Arc::new(table), view).expect("a view");
        browser.start(&self.session).await.expect("the first page");
        browser
    }

    async fn change(&self, schema: &str, table: &str, changes: &[Change]) -> Result<()> {
        let mut browser = self.browse(schema, table, View::default()).await;
        browser.apply(&self.session, changes).await.map(drop)
    }
}

fn values(all: &[(&str, &str)]) -> BTreeMap<String, Input> {
    all.iter()
        .map(|(name, value)| ((*name).to_owned(), Input::Text((*value).to_owned())))
        .collect()
}

fn update(row: i64, all: &[(&str, &str)]) -> Change {
    Change::Update {
        row,
        values: values(all),
    }
}

const SHOP: &str = "-- MySQL dump 10.13  Distrib 8.4.0, for Linux (x86_64)
--
-- Host: localhost    Database: shop
-- ------------------------------------------------------
/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!50503 SET NAMES utf8mb4 */;
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;

DROP TABLE IF EXISTS `customers`;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `customers` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `email` varchar(60) COLLATE utf8mb4_general_ci NOT NULL,
  `credit` decimal(30,10) DEFAULT '0.0000000000',
  `big` bigint unsigned DEFAULT NULL,
  `born` date DEFAULT '0000-00-00',
  `mood` enum('good','bad') DEFAULT 'good',
  `raw` varbinary(20) DEFAULT NULL,
  `about` json DEFAULT NULL,
  `made` datetime DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (`id`),
  UNIQUE KEY `email` (`email`)
) ENGINE=InnoDB AUTO_INCREMENT=4 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;

LOCK TABLES `customers` WRITE;
/*!40000 ALTER TABLE `customers` DISABLE KEYS */;
INSERT INTO `customers` VALUES (1,'Ann@example.org',12345678901234567890.1234567890,18446744073709551615,'0000-00-00','good',_binary 'a\\0\\'',' {\"b\": 1,  \"a\": 2}','2024-01-01 00:00:00'),(2,'o\\'neil; -- x@example.org',NULL,NULL,NULL,'bad',NULL,NULL,NULL),(3,'',0.0000000000,0,'1999-12-31',NULL,'','null','2024-02-02 02:02:02');
/*!40000 ALTER TABLE `customers` ENABLE KEYS */;
UNLOCK TABLES;

DROP TABLE IF EXISTS `orders`;
CREATE TABLE `orders` (
  `id` int NOT NULL AUTO_INCREMENT,
  `customer` int unsigned NOT NULL,
  `total` decimal(10,2) NOT NULL,
  PRIMARY KEY (`id`),
  KEY `customer` (`customer`),
  CONSTRAINT `orders_customer` FOREIGN KEY (`customer`) REFERENCES `customers` (`id`) ON DELETE CASCADE
) ENGINE=InnoDB;

LOCK TABLES `orders` WRITE;
INSERT INTO `orders` VALUES (10,1,9.90),(11,1,100.00),
(12,2,5.50);
UNLOCK TABLES;
/*!50003 DROP TRIGGER IF EXISTS `watch` */;
DELIMITER ;;
/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `watch` BEFORE INSERT ON `orders` FOR EACH ROW BEGIN SET NEW.total = 1; INSERT INTO log VALUES (1); END */;;
DELIMITER ;
/*!50001 CREATE VIEW `rich` AS SELECT 1 AS `id`*/;

DROP TABLE IF EXISTS `log`;
CREATE TABLE `log` (`at` datetime, `what` text);
INSERT INTO `log` VALUES (NULL,'a'),(NULL,'a'),('2024-01-01 00:00:00','b\\n');
/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
-- Dump completed on 2024-01-01  0:00:00
";

#[tokio::test]
async fn shows_what_is_in_a_file() {
    let shop = Opened::text(SHOP).await;
    assert_eq!(shop.dump.engine, Engine::MySql);
    assert_eq!(shop.session.schemas().await.unwrap(), ["shop"]);
    let names: Vec<String> = shop
        .session
        .tables("shop")
        .await
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, ["customers", "log", "orders"]);
    let table = shop.session.table("shop", "customers").await.unwrap();
    assert_eq!(table.identity(), Some(vec![0]));
    assert_eq!(table.incoming[0].table, "orders");
    assert_eq!(table.columns[2].type_name, "decimal(30,10)");
    assert_eq!(
        shop.rows("SELECT id, email, credit, big, born, about FROM customers ORDER BY id")
            .await,
        [
            "1|Ann@example.org|12345678901234567890.1234567890|18446744073709551615|0000-00-00| {\"b\": 1,  \"a\": 2}",
            "2|o'neil; -- x@example.org|NULL|NULL|NULL|NULL",
            "3||0.0000000000|0|1999-12-31|null",
        ]
    );
    assert_eq!(
        shop.rows("SELECT hex(raw) FROM shop.customers").await,
        ["610027", "", ""]
    );
    let remarks = shop.dump.remarks();
    assert_eq!(
        remarks,
        [
            "1 view in the file, kept and not used here",
            "1 trigger in the file, kept and not used here"
        ]
    );
}

#[tokio::test]
async fn finds_and_sorts_by_exact_values() {
    let shop = Opened::text(SHOP).await;
    let ids = |browser: &Browser| -> Vec<String> {
        (0..browser.len())
            .map(|row| {
                let cell = browser
                    .cell(i64::try_from(row).unwrap(), 0)
                    .unwrap()
                    .1
                    .unwrap();
                String::from_utf8(cell.to_vec()).unwrap()
            })
            .collect()
    };
    for (column, operator, value, wanted) in [
        (
            "credit",
            Operator::Is,
            "12345678901234567890.123456789",
            &["1"][..],
        ),
        (
            "credit",
            Operator::Is,
            "12345678901234567890.123456788",
            &[],
        ),
        ("big", Operator::Is, "18446744073709551615", &["1"]),
        ("big", Operator::Greater, "18446744073709551614", &["1"]),
        ("big", Operator::Less, "10", &["3"]),
        ("email", Operator::Is, "ANN@EXAMPLE.ORG", &["1"]),
        ("email", Operator::Contains, "-- X", &["2"]),
        ("mood", Operator::Null, "", &["3"]),
        ("id", Operator::OneOf, "1, 3", &["1", "3"]),
    ] {
        let view = View {
            filters: vec![Filter {
                column: Some(column.to_owned()),
                operator,
                value: value.to_owned(),
                until: String::new(),
            }],
            ..View::default()
        };
        let browser = shop.browse("shop", "customers", view).await;
        assert_eq!(ids(&browser), wanted, "{column} {operator:?} {value}");
    }
    let sorted = View {
        sort: vec![Sort {
            column: "total".to_owned(),
            descending: true,
        }],
        ..View::default()
    };
    let browser = shop.browse("shop", "orders", sorted).await;
    assert_eq!(ids(&browser), ["11", "10", "12"]);
    let by_mood = View {
        sort: vec![Sort {
            column: "mood".to_owned(),
            descending: false,
        }],
        ..View::default()
    };
    // Good comes before bad in the list, and nothing before both.
    let browser = shop.browse("shop", "customers", by_mood).await;
    assert_eq!(ids(&browser), ["3", "1", "2"]);
    assert_eq!(
        shop.rows("SELECT id FROM orders WHERE total > 9.9").await,
        ["11"]
    );
}

#[tokio::test]
async fn without_a_change_every_byte_stays() {
    for text in [
        SHOP.to_owned(),
        SHOP.replace('\n', "\r\n"),
        format!("\u{feff}{SHOP}"),
        SHOP.trim_end().to_owned(),
    ] {
        let shop = Opened::text(&text).await;
        assert!(!shop.dump.is_unsaved());
        assert_eq!(shop.saved(), text);
        // A change that is taken back is none.
        shop.run("UPDATE orders SET total = '9.91' WHERE id = 10")
            .await;
        assert!(shop.dump.is_unsaved());
        shop.run("UPDATE orders SET total = '9.90' WHERE id = 10")
            .await;
        assert_eq!(shop.dump.summary().unwrap().tables, []);
        assert_eq!(shop.save("again.sql").unwrap(), text.as_bytes());
        assert!(!shop.dump.is_unsaved());
    }
}

#[tokio::test]
async fn only_what_changed_differs() {
    let shop = Opened::text(SHOP).await;
    shop.change(
        "shop",
        "customers",
        &[update(
            1,
            &[("email", "it's\n\\ \u{1f511}"), ("credit", "0.1")],
        )],
    )
    .await
    .unwrap();
    shop.change("shop", "orders", &[Change::Delete { row: 0 }])
        .await
        .unwrap();
    shop.change(
        "shop",
        "orders",
        &[Change::Insert {
            values: values(&[("customer", "3"), ("total", "7.00")]),
        }],
    )
    .await
    .unwrap();
    // A row that nothing names but its place.
    shop.change("shop", "log", &[Change::Delete { row: 1 }])
        .await
        .unwrap();
    let wanted = SHOP
        .replace(
            "(2,'o\\'neil; -- x@example.org',NULL,",
            "(2,'it''s\\n\\\\ \u{1f511}',0.1,",
        )
        .replace(
            "VALUES (10,1,9.90),(11,1,100.00),\n(12,2,5.50);\n",
            "VALUES (11,1,100.00),\n(12,2,5.50);\nINSERT INTO `orders` VALUES (13,3,7.00);\n",
        )
        .replace("(NULL,'a'),(NULL,'a'),", "(NULL,'a'),");
    assert_eq!(shop.saved(), wanted);
    let summary = shop.dump.summary().unwrap();
    let counts: Vec<(&str, u64, u64, u64)> = summary
        .tables
        .iter()
        .map(|one| (one.table.as_str(), one.changed, one.added, one.removed))
        .collect();
    assert_eq!(
        counts,
        [
            ("shop.customers", 1, 0, 0),
            ("shop.orders", 0, 1, 1),
            ("shop.log", 0, 0, 1)
        ]
    );
    assert_eq!(
        summary.changes[0].statement,
        "UPDATE `customers` SET `email` = 'it''s\\n\\\\ \u{1f511}', `credit` = 0.1 WHERE `id` = 2"
    );
    let original = shop.directory.path().join("shop.sql");
    assert_eq!(std::fs::read_to_string(original).unwrap(), SHOP);
}

#[tokio::test]
async fn relations_and_keys_are_watched_over() {
    let shop = Opened::text(SHOP).await;
    let refused = |statement: &'static str| {
        let session = &shop.session;
        async move { session.execute(statement).await.unwrap_err().to_string() }
    };
    assert!(
        refused("INSERT INTO orders VALUES (1, 99, '1.00')")
            .await
            .contains("no row in customers")
    );
    assert!(
        refused("INSERT INTO customers (id, email) VALUES (1, 'x')")
            .await
            .contains("UNIQUE")
    );
    assert!(
        refused("INSERT INTO customers (email) VALUES ('ann@EXAMPLE.org')")
            .await
            .contains("UNIQUE")
    );
    assert!(
        refused("UPDATE customers SET email = NULL")
            .await
            .contains("email cannot be NULL")
    );
    assert!(
        refused("UPDATE customers SET id = 7 WHERE id = 1")
            .await
            .contains("refer to this one")
    );
    let refusal = refused("UPDATE orders SET customer = 99 WHERE id = 10").await;
    assert!(refusal.contains("no row in customers"), "{refusal}");
    shop.run("DELETE FROM customers WHERE id = 1").await;
    assert_eq!(shop.rows("SELECT id FROM orders").await, ["12"]);
    let saved = shop.saved();
    assert!(
        saved.contains("INSERT INTO `orders` VALUES (12,2,5.50);\n"),
        "{saved}"
    );
}

#[tokio::test]
async fn a_number_that_is_left_open_is_counted_on() {
    let text = "CREATE TABLE a (id int NOT NULL AUTO_INCREMENT PRIMARY KEY, b int);
INSERT INTO a VALUES (4,1),(NULL,2);
INSERT INTO a (b) VALUES (3);
";
    let shop = Opened::text(text).await;
    assert_eq!(shop.rows("SELECT id FROM a").await, ["4", "5", "6"]);
    assert_eq!(shop.saved(), text);
    shop.run("INSERT INTO a (b) VALUES (9)").await;
    assert_eq!(shop.rows("SELECT max(id) FROM a").await, ["7"]);
}

#[tokio::test]
async fn what_the_rows_leave_out_is_what_the_server_puts_there() {
    let text = "CREATE TABLE a (id int NOT NULL AUTO_INCREMENT PRIMARY KEY, b int, c varchar(9) DEFAULT 'x', d varchar(36) DEFAULT (uuid()), e datetime DEFAULT CURRENT_TIMESTAMP);
INSERT INTO a (b) VALUES (1),(2);
";
    let shop = Opened::text(text).await;
    assert_eq!(
        shop.rows("SELECT * FROM a").await,
        [
            "1|1|x|(uuid())|CURRENT_TIMESTAMP",
            "2|2|x|(uuid())|CURRENT_TIMESTAMP"
        ]
    );
    assert_eq!(shop.dump.remarks().len(), 2);
    shop.run("UPDATE a SET b = 5 WHERE id = 2").await;
    assert_eq!(shop.saved(), text.replace("(2)", "(5)"));
    let summary = shop.dump.summary().unwrap();
    assert_eq!(summary.changes[0].row, "`id` = 2");
    for change in ["c = 'y'", "id = 9", "d = 'z'"] {
        shop.run(&format!("UPDATE a SET {change} WHERE id = 2"))
            .await;
        let refused = shop.save("x.sql").unwrap_err().to_string();
        assert!(
            refused.contains("leave this column out"),
            "{change}: {refused}"
        );
        shop.run("UPDATE a SET c = 'x', id = 2, d = '(uuid())' WHERE b = 5")
            .await;
    }
    assert!(
        shop.session
            .execute("INSERT INTO a (b) VALUES (3)")
            .await
            .is_err()
    );
    shop.run("INSERT INTO a (b, d) VALUES (3, 'u')").await;
    assert!(
        shop.saved()
            .contains("INSERT INTO `a` (`id`, `b`, `c`, `d`, `e`) VALUES (3,3,'x','u','20")
    );
}

#[tokio::test]
async fn a_block_without_rows_goes_and_comes_back() {
    let shop = Opened::text(SHOP).await;
    shop.run("DELETE FROM orders").await;
    let empty = shop.saved();
    assert!(
        empty.contains("LOCK TABLES `orders` WRITE;\nUNLOCK TABLES;\n"),
        "{empty}"
    );
    shop.run("INSERT INTO orders (customer, total) VALUES (3, '1.00')")
        .await;
    let one = shop.saved();
    assert!(
        one.contains("WRITE;\nINSERT INTO `orders` VALUES (1,3,1.00);\nUNLOCK"),
        "{one}"
    );
    let again = Opened::text(&empty).await;
    again
        .run("INSERT INTO orders (customer, total) VALUES (3, '1.00')")
        .await;
    let own = again.save("own.sql").unwrap();
    let own = String::from_utf8(own).unwrap();
    assert!(
        own.contains(
            "ENGINE=InnoDB;\nINSERT INTO `orders` (`id`, `customer`, `total`) VALUES (1,3,1.00);\n"
        ),
        "{own}"
    );
}

#[tokio::test]
async fn nothing_that_no_server_takes_is_saved() {
    let shop = Opened::text(SHOP).await;
    for (column, value) in [
        ("credit", "1.23456789012"),
        ("big", "-1"),
        ("born", "2024-02-30"),
        ("mood", "ugly"),
        ("about", "{"),
        ("made", "now"),
        ("id", "4294967296"),
    ] {
        let refused = shop
            .change("shop", "customers", &[update(0, &[(column, value)])])
            .await;
        assert!(
            matches!(refused, Err(Problem::Refused { .. })),
            "{column} {refused:?}"
        );
    }
    shop.run("UPDATE orders SET total = 'much' WHERE id = 10")
        .await;
    let refused = shop.save("bad.sql").unwrap_err().to_string();
    assert_eq!(refused, "orders.total: not a number");
    let left: Vec<PathBuf> = std::fs::read_dir(shop.directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains("bad.sql"))
        .collect();
    assert_eq!(left, Vec::<PathBuf>::new());
}

#[tokio::test]
async fn nothing_reaches_beyond_the_copy() {
    let shop = Opened::text(SHOP).await;
    let outside = shop.directory.path().join("outside.db");
    for statement in [
        format!("ATTACH '{}' AS x", outside.display()),
        "PRAGMA writable_schema = 1".to_owned(),
        "SELECT * FROM pragma_table_info('customers')".to_owned(),
        "CREATE TABLE x (a)".to_owned(),
        "CREATE TEMP TABLE x (a)".to_owned(),
        "DROP TABLE orders".to_owned(),
        "CREATE VIRTUAL TABLE x USING fts5(a)".to_owned(),
        "DELETE FROM sqlite_schema".to_owned(),
        "DELETE FROM \"rownook changed\"".to_owned(),
        "UPDATE \"rownook places\" SET at = 0".to_owned(),
        "VACUUM INTO 'x.db'".to_owned(),
        "SELECT load_extension('x')".to_owned(),
        "SELECT readfile('/etc/hosts')".to_owned(),
        "SELECT \"no column\" FROM orders".to_owned(),
    ] {
        assert!(
            shop.session.execute(&statement).await.is_err(),
            "{statement}"
        );
    }
    assert!(!outside.exists());
}

#[tokio::test]
async fn nothing_in_a_file_is_carried_out() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    std::fs::write(&target, "x").unwrap();
    let place = target.display();
    let text = format!(
        "CREATE TABLE a (id int, b text);
         ATTACH DATABASE '{place}2' AS evil;
         LOAD DATA LOCAL INFILE '{place}' INTO TABLE a;
         SELECT * FROM a INTO OUTFILE '{place}2';
         \\! rm {place}
         system rm {place};
         source {place};
         INSERT INTO a SELECT 1, load_file('{place}');
         INSERT INTO a VALUES (1, (SELECT load_file('{place}'))), (2, 'b');
         DROP DATABASE shop;
         UPDATE a SET b = 'c';"
    );
    let shop = Opened::text(&text).await;
    assert!(target.exists() && !directory.path().join("target2").exists());
    assert_eq!(
        shop.rows("SELECT id, b FROM a").await,
        [format!("1|(SELECT load_file('{place}'))"), "2|b".to_owned()]
    );
    let remarks = shop.dump.remarks().join("\n");
    for wanted in [
        "a.b: 1 value that only a server can work out",
        "LOAD in the file is not carried out here",
        "UPDATE in the file is not carried out here",
        "An INSERT that names no values",
    ] {
        assert!(remarks.contains(wanted), "{remarks}");
    }
    assert_eq!(shop.saved(), text);
}

#[tokio::test]
async fn the_copy_is_private_and_gone_afterwards() {
    let shop = Opened::text(SHOP).await;
    let copies = shop.directory.path().join("copies");
    let inside = || std::fs::read_dir(&copies).unwrap().count();
    assert_eq!(inside(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let one = std::fs::read_dir(&copies).unwrap().next().unwrap().unwrap();
        assert_eq!(one.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
    // Somebody still uses it.
    rownook_core::dump::remove_leftovers(&copies);
    assert_eq!(inside(), 1);
    let Opened {
        directory,
        dump,
        session,
    } = shop;
    drop((session, dump));
    for _ in 0..200 {
        if inside() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(inside(), 0);
    // A program that was ended by force left this one.
    let left = copies.join("dump-0");
    std::fs::create_dir(&left).unwrap();
    std::fs::write(left.join("lock"), "").unwrap();
    rownook_core::dump::remove_leftovers(&copies);
    assert_eq!(inside(), 0);
    drop(directory);
}

#[tokio::test]
async fn packed_files_are_opened_and_written() {
    use std::io::{Read, Write};
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    packed.write_all(SHOP.as_bytes()).unwrap();
    let shop = Opened::new("shop.sql.gz", &packed.finish().unwrap()).await;
    assert_eq!(shop.saved(), SHOP);
    let mut again = String::new();
    flate2::read::GzDecoder::new(shop.save("again.sql.gz").unwrap().as_slice())
        .read_to_string(&mut again)
        .unwrap();
    assert_eq!(again, SHOP);
    let archive = |names: &[&str]| {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in names {
            archive
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(SHOP.as_bytes()).unwrap();
        }
        archive.finish().unwrap().into_inner()
    };
    let shop = Opened::new(
        "shop.zip",
        &archive(&["../a/shop.sql", "__MACOSX/shop.sql", "readme.txt"]),
    )
    .await;
    assert_eq!(shop.saved(), SHOP);
    assert!(shop.save("shop2.zip").is_err());
    assert!(read("two.zip", &archive(&["a.sql", "b.sql"])).is_err());
    assert!(read("none.zip", &archive(&["a.txt"])).is_err());
}

#[tokio::test]
async fn the_file_that_was_opened_stays() {
    let shop = Opened::text(SHOP).await;
    let path = shop.directory.path().join("shop.sql");
    let refused = shop.dump.save(path.clone(), &Job::default()).unwrap_err();
    assert!(refused.to_string().contains("stays as it is"), "{refused}");
    std::fs::write(&path, "-- something else").unwrap();
    let refused = shop.save("other.sql").unwrap_err();
    assert!(
        refused.to_string().contains("was changed since"),
        "{refused}"
    );
}

#[test]
fn files_that_are_no_dump_say_so() {
    for (content, wanted) in [
        (&b""[..], "defines no tables"),
        (b"hello", "defines no tables"),
        (b"SQLite format 3\0 and more", "file of SQLite"),
        (b"PGDMP\x01\x0e", "pg_restore"),
        (b"\xFF\xFEC\0R\0", "UTF-16"),
        (b"\x1f\x8b\x08broken", "cannot be unpacked"),
        (b"PK\x03\x04broken", "archive cannot be read"),
        (
            b"CREATE TABLE a (b int); INSERT INTO a VALUES (1, 2);",
            "2 values for 1 columns",
        ),
        (
            b"CREATE TABLE a (b int); INSERT INTO a VALUES (1",
            "ends in the middle",
        ),
        (
            b"CREATE TABLE a (b text); INSERT INTO a VALUES ('x",
            "ends in the middle",
        ),
    ] {
        let Err(problem) = read("x.sql", content) else {
            panic!("{wanted}");
        };
        assert!(problem.to_string().contains(wanted), "{problem}");
    }
}

#[tokio::test]
async fn stops_while_it_reads() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shop.sql");
    std::fs::write(&path, SHOP).unwrap();
    let job = Arc::new(Job::default());
    job.stop().await;
    let copies = directory.path().join("copies");
    let stopped = Dump::open(path, &copies, &job).map(drop);
    assert_eq!(stopped, Err(Problem::Stopped));
    assert_eq!(std::fs::read_dir(copies).unwrap().count(), 0);
}

const DUMPS: [(&str, &[u8]); 6] = [
    ("mysqldump", include_bytes!("../dumps/mysqldump-8.4.sql")),
    (
        "mysqldump, one by one",
        include_bytes!("../dumps/mysqldump-8.4-rows.sql"),
    ),
    (
        "mariadb-dump",
        include_bytes!("../dumps/mariadb-dump-11.8.sql"),
    ),
    ("pg_dump", include_bytes!("../dumps/pg_dump-18.sql")),
    (
        "pg_dump --inserts",
        include_bytes!("../dumps/pg_dump-18-inserts.sql"),
    ),
    ("sqlite3", include_bytes!("../dumps/sqlite.sql")),
];

/// Changes for every table of the dumps.
pub(crate) const EDITS: [&str; 9] = [
    "UPDATE people SET name = 'x''; -- \u{1f511}\\' WHERE id = 1",
    "UPDATE people SET big = '9007199254740993', price = '-0.00000000000000000001' WHERE id = 2",
    "UPDATE people SET notes = 'a' || char(10) || char(9) || '\\N' WHERE id = 3",
    "DELETE FROM people WHERE id = 7",
    "INSERT INTO people (id, name, big) VALUES (9, '\u{e9} new', 5)",
    "INSERT INTO tags (post, tag) VALUES (9, 'z')",
    "UPDATE loose SET b = NULL WHERE rowid = 2",
    "DELETE FROM loose WHERE a IS NULL",
    "INSERT INTO empty_ VALUES (1)",
];

/// Everything in all tables.
async fn content(shop: &Opened) -> Vec<String> {
    let mut all = Vec::new();
    for schema in shop.dump.schemas() {
        for entry in shop.dump.entries(&schema) {
            let dialect = shop.session.dialect();
            let name = dialect.table(Some(&schema), &entry.name);
            let names = shop.dump.names(&schema);
            let columns = names
                .into_iter()
                .find(|(name, _)| *name == entry.name)
                .map_or_default(|(_, columns)| columns);
            let columns: Vec<String> = columns
                .iter()
                .map(|column| format!("quote({})", dialect.name(column)))
                .collect();
            let rows = shop
                .rows(&format!("SELECT {} FROM {name}", columns.join(", ")))
                .await;
            all.extend(rows.into_iter().map(|row| format!("{} {row}", entry.name)));
        }
    }
    all.sort();
    all
}

#[tokio::test]
async fn real_dumps_keep_every_byte() {
    for (name, text) in DUMPS {
        let shop = Opened::new("x.sql", text).await;
        assert!(shop.save("y.sql").unwrap() == text, "{name}");
        assert_eq!(
            shop.rows("SELECT COUNT(*) FROM loose").await,
            ["3"],
            "{name}"
        );
    }
}

#[tokio::test]
async fn real_dumps_say_the_same_in_every_form() {
    let mut all = Vec::new();
    for (name, text) in DUMPS {
        all.push((name, content(&Opened::new("x.sql", text).await).await));
    }
    // One of them leaves out what the server works out by itself.
    let rows = |place: usize| -> Vec<&String> {
        let (_, all): &(&str, Vec<String>) = &all[place];
        all.iter().filter(|row| !row.starts_with("posts")).collect()
    };
    assert_eq!(rows(0), rows(1));
    assert_eq!(rows(3), rows(4));
}

#[tokio::test]
async fn real_dumps_hold_what_was_changed() {
    for (name, text) in &DUMPS[..5] {
        let shop = Opened::new("x.sql", text).await;
        for edit in EDITS {
            shop.run(edit).await;
        }
        let saved = shop
            .save("y.sql")
            .unwrap_or_else(|problem| panic!("{name}: {problem}"));
        let again = Opened::new("y.sql", &saved).await;
        assert_eq!(content(&again).await, content(&shop).await, "{name}");
        if name.starts_with("pg_dump") {
            // Otherwise the server would give the next row a number that is taken.
            let text = String::from_utf8_lossy(&saved);
            assert!(
                text.contains("setval('public.people_id_seq', 9, true)"),
                "{name}"
            );
        }
        // What was not touched is still there, line by line.
        let lines = |text: &[u8]| {
            text.split(|byte| *byte == b'\n')
                .map(<[u8]>::to_vec)
                .collect::<Vec<_>>()
        };
        let after = lines(&saved);
        let lost = lines(text)
            .into_iter()
            .filter(|line| !after.contains(line))
            .count();
        assert!(lost < 10, "{name}: {lost} lines differ");
    }
}

/// The same changes in the words of a server, where they differ.
fn for_server(edit: &str, is_mysql: bool) -> String {
    match edit {
        "UPDATE loose SET b = NULL WHERE rowid = 2" if is_mysql => {
            "UPDATE loose SET b = NULL WHERE a = 1 LIMIT 1".to_owned()
        }
        "UPDATE loose SET b = NULL WHERE rowid = 2" => {
            "UPDATE loose SET b = NULL WHERE ctid = (SELECT MIN(ctid) FROM loose WHERE a = 1)"
                .to_owned()
        }
        "UPDATE people SET notes = 'a' || char(10) || char(9) || '\\N' WHERE id = 3"
            if is_mysql =>
        {
            "UPDATE people SET notes = 'a\\n\\t\\\\N' WHERE id = 3".to_owned()
        }
        "UPDATE people SET notes = 'a' || char(10) || char(9) || '\\N' WHERE id = 3" => {
            "UPDATE people SET notes = E'a\\n\\t\\\\N' WHERE id = 3".to_owned()
        }
        edit if is_mysql => edit.replace('\\', "\\\\"),
        edit => edit.to_owned(),
    }
}

/// Loads a file into an empty database, and returns everything that is in it then.
async fn on_server(session: &Session, tables: &[(&str, &str)], prepare: &[String]) -> Vec<String> {
    for statement in prepare {
        session
            .execute(statement)
            .await
            .unwrap_or_else(|problem| panic!("{problem}: {statement}"));
    }
    let mut all = Vec::new();
    for (table, columns) in tables {
        let rows = session
            .texts(&format!("SELECT {columns} FROM {table}"))
            .await;
        let rows = rows.unwrap_or_else(|problem| panic!("{problem}: {table}"));
        all.extend(rows.into_iter().map(|row| format!("{table} {row:?}")));
    }
    all.sort();
    all
}

async fn load(session: &Session, text: &[u8]) {
    // Older servers do not know the usual order of newer ones.
    let mut text = text.to_vec();
    for name in ["utf8mb4_0900_ai_ci", "utf8mb4_uca1400_ai_ci"] {
        while let Some(at) = text
            .windows(name.len())
            .position(|part| part == name.as_bytes())
        {
            text.splice(at..at + name.len(), *b"utf8mb4_general_ci");
        }
    }
    let directory = tempfile::tempdir().expect("a directory for tests");
    let path = directory.path().join("load.sql");
    std::fs::write(&path, text).expect("a file for tests");
    let done = rownook_core::import::sql(session, path, Arc::new(Job::default())).await;
    done.expect("the server takes the file");
}

/// Changing a file and loading it gives the same as loading it and changing it there.
#[tokio::test]
#[ignore = "needs a server"]
async fn a_changed_file_is_what_a_server_makes_of_it() {
    const TABLES: [(&str, &str); 5] = [
        (
            "people",
            "id, HEX(name), latin, tiny, big, signed, price, single * 1e0, real_ * 1e0, HEX(bits), day, clock, made, seen, year_, kind, marks, HEX(fixed), HEX(raw), HEX(notes), about, HEX(spot)",
        ),
        ("posts", "id, person, title, size"),
        ("tags", "*"),
        ("loose", "*"),
        ("empty_", "*"),
    ];
    for place in &crate::places("m") {
        // Programs know their own server and the newer ones.
        let is_mariadb = place.name.starts_with("mariadb");
        let session = rownook_core::wire::mysql::MySql::open(crate::login(place)).await;
        let session = Session::MySql(Box::new(session.expect("a server")));
        for (name, text) in &DUMPS[..3] {
            if (*name == "mariadb-dump") != is_mariadb {
                continue;
            }
            let shop = Opened::new("x.sql", text).await;
            for edit in EDITS {
                shop.run(edit).await;
            }
            let saved = shop.save("y.sql").expect("saved");
            let fresh = |name: &str| {
                [
                    "SET SESSION sql_mode = ''".to_owned(),
                    format!("DROP DATABASE IF EXISTS {name}"),
                    format!(
                        "CREATE DATABASE {name} CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci"
                    ),
                    format!("USE {name}"),
                ]
            };
            on_server(&session, &[], &fresh("shop")).await;
            load(&session, text).await;
            let mut edits = vec![
                "SET SESSION sql_mode = ''".to_owned(),
                "SET foreign_key_checks = 1".to_owned(),
            ];
            edits.extend(EDITS.iter().map(|edit| for_server(edit, true)));
            // What a column gets by itself is the time of that moment.
            edits.push("UPDATE people SET made = NULL WHERE id = 9".to_owned());
            let wanted = on_server(&session, &TABLES, &edits).await;
            on_server(&session, &[], &fresh("shop")).await;
            load(&session, &saved).await;
            let found = on_server(&session, &TABLES, &edits[edits.len() - 1..]).await;
            assert_eq!(found, wanted, "{} {name}", place.name);
            on_server(&session, &[], &["DROP DATABASE shop".to_owned()]).await;
        }
    }
}

#[tokio::test]
#[ignore = "needs a server"]
async fn a_changed_file_is_what_postgres_makes_of_it() {
    const TABLES: [(&str, &str); 6] = [
        ("public.people", "to_jsonb(people), people::text"),
        ("\"Odd one\".posts", "*"),
        ("public.tags", "*"),
        ("public.loose", "*"),
        ("public.empty_", "*"),
        ("public.people_id_seq", "last_value"),
    ];
    for (name, login) in crate::postgres::logins() {
        for (kind, text) in &DUMPS[3..5] {
            let shop = Opened::new("x.sql", text).await;
            for edit in EDITS {
                shop.run(edit).await;
            }
            let saved = shop.save("y.sql").expect("saved");
            // Older servers do not know every setting of a newer program.
            let known = |text: &[u8]| -> Vec<u8> {
                text.split_inclusive(|byte| *byte == b'\n')
                    .filter(|line| !line.starts_with(b"SET transaction_timeout"))
                    .flatten()
                    .copied()
                    .collect()
            };
            let mut found = Vec::new();
            for (place, content) in [("dump_a", known(text)), ("dump_b", known(&saved))] {
                let session = crate::postgres::enter(&login).await;
                for statement in [
                    format!("DROP DATABASE IF EXISTS {place}"),
                    format!("CREATE DATABASE {place}"),
                ] {
                    session.execute(&statement).await.unwrap();
                }
                let mut login = login.clone();
                login.database = Some(place.to_owned());
                let inside = crate::postgres::enter(&login).await;
                load(&inside, &content).await;
                let mut edits = vec![
                    "RESET ALL".to_owned(),
                    "SET search_path = public".to_owned(),
                ];
                if place == "dump_a" {
                    edits.extend(EDITS.iter().map(|edit| for_server(edit, false)));
                    // A server counts on by itself, unlike with a number that is given.
                    edits.push("SELECT setval('people_id_seq', 9)".to_owned());
                }
                edits.push("UPDATE people SET made = NULL WHERE id = 9".to_owned());
                found.push(on_server(&inside, &TABLES, &edits).await);
                inside.close().await;
                drop(inside);
                session
                    .execute(&format!("DROP DATABASE {place} WITH (FORCE)"))
                    .await
                    .unwrap();
            }
            assert_eq!(found[1], found[0], "{name} {kind}");
        }
    }
}

/// phpMyAdmin names the keys at the end, and Sequel Ace writes one row per line.
#[tokio::test]
async fn other_programs_write_in_other_ways() {
    let admin = Opened::text(
        "-- phpMyAdmin SQL Dump
-- Host: localhost
SET SQL_MODE = \"NO_AUTO_VALUE_ON_ZERO\";
START TRANSACTION;
/*!40101 SET NAMES utf8mb4 */;
--
-- Database: `shop`
--
CREATE TABLE `a` (
  `id` int(11) NOT NULL,
  `b` varchar(5) DEFAULT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;

INSERT INTO `a` (`id`, `b`) VALUES
(1, 'x'),
(2, 'y');

CREATE TABLE `c` (`a` int(11) NOT NULL);
ALTER TABLE `a`
  ADD PRIMARY KEY (`id`);
ALTER TABLE `a`
  MODIFY `id` int(11) NOT NULL AUTO_INCREMENT, AUTO_INCREMENT=3;
ALTER TABLE `c`
  ADD CONSTRAINT `f` FOREIGN KEY (`a`) REFERENCES `a` (`id`);
COMMIT;
",
    )
    .await;
    let table = admin.session.table("shop", "a").await.unwrap();
    assert_eq!((table.identity(), table.incoming.len()), (Some(vec![0]), 1));
    admin.run("DELETE FROM a WHERE id = 1").await;
    admin.run("INSERT INTO a (b) VALUES ('z')").await;
    let saved = admin.saved();
    assert!(
        saved.contains("VALUES\n(2, 'y');\nINSERT INTO `a` (`id`, `b`) VALUES\n(3,'z');\n"),
        "{saved}"
    );

    let ace = Opened::text(
        "# ************************************************************
# Sequel Ace SQL dump
# Database: shop
# ************************************************************
/*!40101 SET NAMES utf8 */;
# Dump of table a
# ------------------------------------------------------------
DROP TABLE IF EXISTS `a`;
CREATE TABLE `a` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `raw` blob,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB;
LOCK TABLES `a` WRITE;
INSERT INTO `a` (`id`, `raw`)
VALUES
\t(1,X'00FF'),
\t(2,NULL);
UNLOCK TABLES;
",
    )
    .await;
    ace.run("UPDATE a SET raw = X'0a' WHERE id = 2").await;
    assert!(ace.saved().contains("\t(1,X'00FF'),\n\t(2,0x0A);\n"));
}

#[tokio::test]
async fn letters_of_another_character_set_stay() {
    let text = |set: &str, name: &[u8]| {
        let mut text = format!("SET NAMES {set};\nCREATE TABLE a (id int PRIMARY KEY, b varchar(9), c int);\nINSERT INTO a VALUES (1,'").into_bytes();
        text.extend_from_slice(name);
        text.extend_from_slice(b"',1);\n");
        text
    };
    let latin = text("latin1", b"x\xE9 \x80");
    let shop = Opened::new("a.sql", &latin).await;
    assert_eq!(shop.rows("SELECT b FROM a").await, ["x\u{e9} \u{20ac}"]);
    shop.run("UPDATE a SET c = 2").await;
    assert_eq!(
        shop.save("b.sql").unwrap(),
        latin
            .strip_suffix(b"1);\n")
            .map(|start| [start, b"2);\n"].concat())
            .unwrap()
    );
    shop.run("UPDATE a SET b = '\u{1f511}'").await;
    let refused = shop.save("c.sql").unwrap_err().to_string();
    assert!(refused.contains("latin1"), "{refused}");
    // Another one is not read, and stays when something else changes.
    let other = text("cp932", b"\x83\x5C\x5C");
    let shop = Opened::new("a.sql", &other).await;
    assert_eq!(shop.save("b.sql").unwrap(), other);
}

#[tokio::test]
async fn tables_are_added_and_dropped() {
    let shop = Opened::text(SHOP).await;
    let define = |statement: &str| shop.dump.define(statement, "shop").expect("a definition");
    define(
        "CREATE TABLE `new` (`id` int NOT NULL AUTO_INCREMENT PRIMARY KEY, `order` int, `n` varchar(9) DEFAULT 'it''s', FOREIGN KEY (`order`) REFERENCES `orders` (`id`))",
    )
    .unwrap();
    for (statement, wanted) in [
        ("CREATE TABLE orders (a int)", "already"),
        ("CREATE TABLE x AS SELECT 1", "Only a definition"),
        ("CREATE TABLE x LIKE orders", "Only a definition"),
        ("CREATE TABLE other.x (a int)", "no schema other"),
        ("DROP TABLE orders", "new refers to orders"),
        ("DROP TABLE missing", "no table"),
        ("DROP TABLE a, b", "One table at a time"),
        ("ALTER TABLE orders ADD x int", "ALTER is not possible"),
        ("CREATE INDEX i ON orders (id)", "CREATE is not possible"),
        ("TRUNCATE orders", "TRUNCATE is not possible"),
    ] {
        let refused = define(statement).unwrap_err().to_string();
        assert!(refused.contains(wanted), "{statement}: {refused}");
    }
    assert!(define("DROP TABLE IF EXISTS missing").is_ok());
    assert!(shop.dump.define("SELECT 1", "shop").is_none());
    shop.run("INSERT INTO new (\"order\") VALUES (10)").await;
    assert!(
        shop.session
            .execute("INSERT INTO new (\"order\") VALUES (99)")
            .await
            .is_err()
    );
    let saved = shop.saved();
    assert!(
        saved.ends_with("REFERENCES `orders` (`id`));\nINSERT INTO `new` (`id`, `order`, `n`) VALUES (1,10,'it''s');\n"),
        "{saved}"
    );
    define("DROP TABLE new").unwrap();
    assert_eq!(shop.saved(), SHOP);

    define("DROP TABLE orders").unwrap();
    shop.run("DELETE FROM customers WHERE id = 2").await;
    let saved = shop.saved();
    // Its trigger goes with it, and everything else stays.
    assert!(!saved.contains("orders"), "{saved}");
    assert!(saved.contains("CREATE TABLE `log`") && saved.contains("VIEW `rich`"));
    let again = Opened::text(&saved).await;
    assert_eq!(again.rows("SELECT id FROM customers").await, ["1", "3"]);
}

#[tokio::test]
async fn tables_of_postgres_are_added_and_dropped() {
    for (name, text) in &DUMPS[3..5] {
        let shop = Opened::new("x.sql", text).await;
        let define = |statement: &str| shop.dump.define(statement, "public").expect("a definition");
        define("CREATE TABLE new (id integer PRIMARY KEY, ok boolean DEFAULT true)").unwrap();
        shop.run("INSERT INTO new (id) VALUES (1)").await;
        shop.dump.drop_table("Odd one", "posts").unwrap();
        define("DROP TABLE people").unwrap();
        let saved = String::from_utf8(shop.save("y.sql").unwrap()).unwrap();
        assert!(
            saved.ends_with(
                "\nSET search_path = \"public\";\nCREATE TABLE new (id integer PRIMARY KEY, ok boolean DEFAULT true);\nINSERT INTO \"public\".\"new\" (\"id\", \"ok\") VALUES (1,true);\n"
            ),
            "{name} {saved}"
        );
        let left: Vec<&str> = saved
            .lines()
            .filter(|line| {
                !line.starts_with("--") && (line.contains("people") || line.contains("posts"))
            })
            .collect();
        // The view stays, and names what is gone. So does a sequence of its own.
        assert!(
            left.iter().all(|line| line.contains("SEQUENCE")
                || line.contains("FROM")
                || line.contains("setval")),
            "{name}: {left:#?}"
        );
    }
}

#[tokio::test]
async fn a_dump_of_sqlite_keeps_its_types() {
    let (_, text) = DUMPS[5];
    let shop = Opened::new("x.sql", text).await;
    assert_eq!(
        shop.rows("SELECT name, typeof(n), typeof(r), typeof(b), typeof(a), r FROM people")
            .await,
        [
            "Ann|real|real|blob|text|0.1",
            "it's\nb|text|real|blob|integer|1e300",
            "\u{1f469}\u{200d}\u{1f4bb}|integer|real|text|real|-Inf",
        ]
    );
    shop.run("UPDATE people SET n = 2.5, name = 'o''x' WHERE id = 1")
        .await;
    shop.run("INSERT INTO people (name) VALUES ('new')").await;
    shop.run("DELETE FROM tags WHERE person = 5").await;
    let saved = shop.save("y.sql").unwrap();
    let again = Opened::new("y.sql", &saved).await;
    assert_eq!(content(&again).await, content(&shop).await);
    let directory = tempfile::tempdir().unwrap();
    let session = Sqlite::open(crate::files::create(directory.path()), false).await;
    let session = Session::Sqlite(session.unwrap());
    let known: Vec<u8> = String::from_utf8(saved)
        .unwrap()
        .replace("-Inf", "-9e999")
        .lines()
        .filter(|line| !line.contains("sqlite_") && !line.contains("words"))
        .flat_map(|line| format!("{line}\n").into_bytes())
        .collect();
    load(&session, &known).await;
    let rows = session
        .texts("SELECT id, name, n FROM people WHERE id IN (1, 6)")
        .await
        .unwrap();
    assert_eq!(
        format!("{rows:?}"),
        r#"[[Some("1"), Some("o'x"), Some("2.5")], [Some("6"), Some("new"), Some("5")]]"#
    );
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// Whatever is broken in a file: it is refused, or it is saved as it was.
    #[test]
    fn a_broken_file_is_refused_or_stays(which in 0..DUMPS.len(), at in 0.0..1.0f64, cut in 0..40usize, put in "[-'\"`();,\\\\/*!$#\\n\0a1]{0,6}") {
        let (_, text) = DUMPS[which];
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, reason = "a place in a short text")]
        let start = (at * text.len() as f64) as usize;
        let end = (start + cut).min(text.len());
        let broken = [&text[..start], put.as_bytes(), &text[end..]].concat();
        if let Ok((directory, dump)) = read("x.sql", &broken) {
            let path = directory.path().join("y.sql");
            dump.save(path.clone(), &Job::default()).expect("saved");
            proptest::prop_assert_eq!(std::fs::read(path).expect("a file"), broken);
        }
    }
}

#[test]
fn knows_which_server_a_file_is_for() {
    for (name, text) in DUMPS {
        let (_directory, dump) = read("x.sql", text).expect("a dump");
        let wanted = match name {
            "mariadb-dump" => Engine::MariaDb,
            "sqlite3" => Engine::Sqlite,
            name if name.starts_with("pg_dump") => Engine::Postgres,
            _ => Engine::MySql,
        };
        assert_eq!(dump.engine, wanted, "{name}");
    }
    for (text, wanted) in [
        ("CREATE TABLE a (b int);", Engine::MySql),
        (
            "CREATE TABLE a (b serial, c text DEFAULT 'x'::text);",
            Engine::Postgres,
        ),
        (
            "CREATE TABLE [a] (b INTEGER PRIMARY KEY AUTOINCREMENT);",
            Engine::Sqlite,
        ),
        ("-- for postgres\nCREATE TABLE a (b int);", Engine::Postgres),
        (
            "CREATE TABLE `a` (b int); INSERT INTO `a` VALUES ('sqlite::postgres');",
            Engine::MySql,
        ),
    ] {
        let (_directory, dump) = read("x.sql", text.as_bytes()).expect("a dump");
        assert_eq!(dump.engine, wanted, "{text}");
    }
}

#[tokio::test]
async fn a_dump_of_a_whole_server_opens() {
    let one = |number: usize| {
        format!(
            "CREATE DATABASE `d{number}`;\nUSE `d{number}`;\nCREATE TABLE a (id int PRIMARY KEY);\nINSERT INTO a VALUES ({number});\n"
        )
    };
    let text: String = (0..40).map(one).collect();
    let shop = Opened::text(&text).await;
    assert_eq!(shop.session.schemas().await.unwrap().len(), 40);
    assert_eq!(shop.rows("SELECT id FROM d39.a").await, ["39"]);
    shop.run("UPDATE d7.a SET id = 100").await;
    assert_eq!(shop.saved(), text.replace("VALUES (7)", "VALUES (100)"));
}

#[tokio::test]
async fn one_table_that_cannot_be_shown_does_not_hide_the_others() {
    let columns: Vec<String> = (0..3000).map(|number| format!("c{number} int")).collect();
    let text = format!(
        "CREATE TABLE A (id int PRIMARY KEY);\nCREATE TABLE a (id int PRIMARY KEY);\nCREATE TABLE wide ({});\nCREATE TABLE `rownook changed` (id int);\nINSERT INTO A VALUES (1);\nINSERT INTO a VALUES (2);\nINSERT INTO wide (c1) VALUES (3);\n",
        columns.join(", ")
    );
    let shop = Opened::text(&text).await;
    assert_eq!(shop.rows("SELECT id FROM A").await, ["1"]);
    let remarks = shop.dump.remarks().join("\n");
    for name in ["a", "wide", "rownook changed"] {
        assert!(
            remarks.contains(&format!("{name} cannot be shown here")),
            "{remarks}"
        );
    }
    shop.run("UPDATE A SET id = 9").await;
    assert_eq!(
        shop.saved(),
        text.replace("INTO A VALUES (1)", "INTO A VALUES (9)")
    );
}
