CREATE TABLE people (
  id INT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
  name VARCHAR(60) CHARACTER SET utf8mb4 COLLATE utf8mb4_general_ci NOT NULL,
  latin VARCHAR(20) CHARACTER SET latin1 DEFAULT 'x',
  tiny TINYINT(1) DEFAULT 1,
  big BIGINT UNSIGNED,
  signed BIGINT,
  price DECIMAL(40,20),
  single FLOAT,
  real_ DOUBLE,
  bits BIT(10),
  day DATE,
  clock TIME(3),
  made DATETIME(6) DEFAULT CURRENT_TIMESTAMP(6),
  seen TIMESTAMP NULL DEFAULT NULL,
  year_ YEAR,
  kind ENUM('new','it''s','a,b') DEFAULT 'new',
  marks SET('x','y','z'),
  fixed BINARY(4),
  raw LONGBLOB,
  notes LONGTEXT,
  about JSON,
  spot POINT,
  UNIQUE KEY name (name),
  KEY price (price)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci COMMENT='people; -- and ''more''';
SET SESSION sql_mode = '';
INSERT INTO people VALUES
 (1, 'Ann', 'café', 1, 18446744073709551615, -9223372036854775808, 12345678901234567890.12345678901234567890, 0.1, 0.1, b'1000000001', '2024-02-29', '-838:59:59.000', '2024-01-01 00:00:00.123456', '2024-01-01 10:00:00', 2024, 'it''s', 'x,z', 'ab', X'00FF27225C0A0D1A', 'line\nline\r\n\ttab ''quote'' "double" back\\slash \Z\0 end', '{"b": [1, 2.50, null], "a": "\\u00e9"}', ST_GeomFromText('POINT(1.5 -2.25)')),
 (2, '', '', 0, 0, 0, 0, 1e38, 1.7976931348623157e308, b'0', '0000-00-00', '00:00:00', '0000-00-00 00:00:00', NULL, 0, 'a,b', '', '', '', '', 'null', NULL),
 (3, '👩‍💻 ''); DROP TABLE people; --', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
 (7, 'NULL', 'NULL', -128, 9007199254740993, 9007199254740993, 0.00000000000000000001, 3.14159, 4.9406564584124654e-324, b'101', '2023-00-00', '12:34:56.789', '1000-01-01 00:00:00', '2038-01-19 03:14:07', 1901, 'new', 'y', X'00000000', REPEAT('a', 5000), REPEAT('é', 3000), '[]', NULL);
CREATE TABLE posts (
  id INT NOT NULL AUTO_INCREMENT PRIMARY KEY,
  person INT UNSIGNED NOT NULL,
  title VARCHAR(100) NOT NULL DEFAULT '',
  size INT GENERATED ALWAYS AS (CHAR_LENGTH(title)) STORED,
  CONSTRAINT posts_person FOREIGN KEY (person) REFERENCES people (id) ON DELETE CASCADE ON UPDATE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;
INSERT INTO posts (id, person, title) VALUES (1, 1, 'first'), (2, 1, 'second'), (5, 3, 'a'), (6, 7, '');
CREATE TABLE tags (post INT NOT NULL, tag VARCHAR(30) NOT NULL, PRIMARY KEY (post, tag)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;
INSERT INTO tags VALUES (1, 'a'), (1, 'A'), (2, 'b');
CREATE TABLE loose (a INT, b TEXT) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;
INSERT INTO loose VALUES (1, 'same'), (1, 'same'), (NULL, NULL);
CREATE TABLE empty_ (id INT PRIMARY KEY) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci;
CREATE VIEW titles AS SELECT id, title FROM posts;
DELIMITER ;;
CREATE TRIGGER posts_title BEFORE INSERT ON posts FOR EACH ROW BEGIN IF NEW.title = 'no; way' THEN SET NEW.title = 'x;'; END IF; END;;
CREATE PROCEDURE add_tag(p INT) BEGIN INSERT INTO tags VALUES (p, 'c;d'); END;;
DELIMITER ;
