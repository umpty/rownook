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
    let directory = tempfile::tempdir().expect("a directory for tests");
    let path = directory.path().join(name);
    std::fs::write(&path, content).expect("a file for tests");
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
                let cells = row.into_iter().map(|cell| cell.unwrap_or_else(|| "NULL".to_owned()));
                cells.collect::<Vec<String>>().join("|")
            })
            .collect()
    }

    pub(crate) fn save(&self, name: &str) -> Result<Vec<u8>> {
        let path = self.directory.path().join(name);
        self.dump.save(path.clone(), &Job::default())?;
        Ok(std::fs::read(path).expect("the saved file"))
    }

    fn saved(&self) -> String {
        String::from_utf8(self.save("saved.sql").expect("saved")).expect("UTF-8")
    }

    async fn browse(&self, schema: &str, table: &str, view: View) -> Browser {
        let table = self.session.table(schema, table).await.expect("the table");
        let mut browser = Browser::new(self.session.dialect(), Arc::new(table), view).expect("a view");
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
                let cell = browser.cell(i64::try_from(row).unwrap(), 0).unwrap().1.unwrap();
                String::from_utf8(cell.to_vec()).unwrap()
            })
            .collect()
    };
    for (column, operator, value, wanted) in [
        ("credit", Operator::Is, "12345678901234567890.123456789", &["1"][..]),
        ("credit", Operator::Is, "12345678901234567890.123456788", &[]),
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
    assert_eq!(shop.rows("SELECT id FROM orders WHERE total > 9.9").await, ["11"]);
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
        shop.run("UPDATE orders SET total = '9.91' WHERE id = 10").await;
        assert!(shop.dump.is_unsaved());
        shop.run("UPDATE orders SET total = '9.90' WHERE id = 10").await;
        assert_eq!(shop.dump.summary().unwrap().tables, []);
        assert_eq!(shop.save("again.sql").unwrap(), text.as_bytes());
        assert!(!shop.dump.is_unsaved());
    }
}

#[tokio::test]
async fn only_what_changed_differs() {
    let shop = Opened::text(SHOP).await;
    shop.change("shop", "customers", &[update(1, &[("email", "it's\n\\ \u{1f511}"), ("credit", "0.1")])])
        .await
        .unwrap();
    shop.change("shop", "orders", &[Change::Delete { row: 0 }]).await.unwrap();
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
    shop.change("shop", "log", &[Change::Delete { row: 1 }]).await.unwrap();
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
        [("shop.customers", 1, 0, 0), ("shop.orders", 0, 1, 1), ("shop.log", 0, 0, 1)]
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
    assert!(refused("INSERT INTO orders VALUES (1, 99, '1.00')").await.contains("no row in customers"));
    assert!(refused("INSERT INTO customers (id, email) VALUES (1, 'x')").await.contains("UNIQUE"));
    assert!(refused("INSERT INTO customers (email) VALUES ('ann@EXAMPLE.org')").await.contains("UNIQUE"));
    assert!(refused("UPDATE customers SET email = NULL").await.contains("email cannot be NULL"));
    assert!(refused("UPDATE customers SET id = 7 WHERE id = 1").await.contains("refer to this one"));
    shop.run("DELETE FROM customers WHERE id = 1").await;
    assert_eq!(shop.rows("SELECT id FROM orders").await, ["12"]);
    let saved = shop.saved();
    assert!(saved.contains("INSERT INTO `orders` VALUES (12,2,5.50);\n"), "{saved}");
}

#[tokio::test]
async fn a_block_without_rows_goes_and_comes_back() {
    let shop = Opened::text(SHOP).await;
    shop.run("DELETE FROM orders").await;
    let empty = shop.saved();
    assert!(empty.contains("LOCK TABLES `orders` WRITE;\nUNLOCK TABLES;\n"), "{empty}");
    shop.run("INSERT INTO orders (customer, total) VALUES (3, '1.00')").await;
    let one = shop.saved();
    assert!(one.contains("WRITE;\nINSERT INTO `orders` VALUES (1,3,1.00);\nUNLOCK"), "{one}");
    let again = Opened::text(&empty).await;
    again.run("INSERT INTO orders (customer, total) VALUES (3, '1.00')").await;
    let own = again.save("own.sql").unwrap();
    let own = String::from_utf8(own).unwrap();
    assert!(
        own.contains("ENGINE=InnoDB;\nINSERT INTO `orders` (`id`, `customer`, `total`) VALUES (1,3,1.00);\n"),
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
        let refused = shop.change("shop", "customers", &[update(0, &[(column, value)])]).await;
        assert!(matches!(refused, Err(Problem::Refused { .. })), "{column} {refused:?}");
    }
    shop.run("UPDATE orders SET total = 'much' WHERE id = 10").await;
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
        assert!(shop.session.execute(&statement).await.is_err(), "{statement}");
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
    let Opened { directory, dump, session } = shop;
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
            archive.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            archive.write_all(SHOP.as_bytes()).unwrap();
        }
        archive.finish().unwrap().into_inner()
    };
    let shop = Opened::new("shop.zip", &archive(&["../a/shop.sql", "__MACOSX/shop.sql", "readme.txt"])).await;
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
    assert!(refused.to_string().contains("was changed since"), "{refused}");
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
        (b"CREATE TABLE a (b int); INSERT INTO a VALUES (1, 2);", "2 values for 1 columns"),
        (b"CREATE TABLE a (b int); INSERT INTO a VALUES (1", "ends in the middle"),
        (b"CREATE TABLE a (b text); INSERT INTO a VALUES ('x", "ends in the middle"),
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
