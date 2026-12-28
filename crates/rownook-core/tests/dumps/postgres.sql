CREATE TYPE mood AS ENUM ('good', 'it''s', 'a,b');
CREATE TABLE people (
  id SERIAL PRIMARY KEY,
  name VARCHAR(60) NOT NULL UNIQUE,
  ok BOOLEAN DEFAULT true,
  big BIGINT,
  price NUMERIC(40,20),
  free NUMERIC,
  single REAL,
  real_ DOUBLE PRECISION,
  bits BIT(10),
  day DATE,
  clock TIME(3),
  made TIMESTAMP DEFAULT now(),
  seen TIMESTAMPTZ,
  span INTERVAL,
  mood mood DEFAULT 'good',
  raw BYTEA,
  notes TEXT,
  about JSONB,
  plain JSON,
  list TEXT[],
  key UUID,
  net INET
);
SET TimeZone = 'UTC';
INSERT INTO people VALUES
 (1, 'Ann', true, 9223372036854775807, 12345678901234567890.12345678901234567890, 'NaN', 0.1, 0.1, B'1000000001', '2024-02-29', '23:59:59.999', '2024-01-01 00:00:00.123456', '2024-01-01 10:00:00+02', '1 year 2 days 03:04:05', 'it''s', '\x00ff275c0a', E'line\nline\r\n\ttab ''quote'' "double" back\\slash end \\N \\.', '{"b": [1, 2.50, null], "a": "x\ty"}', '{"b" : 1,  "a": 2}', ARRAY['a,b', NULL, 'NULL', 'c"d'], 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '10.0.0.1/8'),
 (2, '', false, -9223372036854775808, 0, 1e-30, 'Infinity', '-Infinity', B'0000000000', 'infinity', '00:00:00', '-infinity', '0044-03-15 12:00:00+00 BC', '-1 day', 'a,b', '', '', 'null', 'null', '{}', NULL, NULL),
 (3, E'\U0001f469\u200d\U0001f4bb ''); DROP TABLE people; --', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
 (7, '\N', NULL, 9007199254740993, 0.00000000000000000001, 1.50, 3.14159, 5e-324, NULL, '0001-01-01', NULL, NULL, NULL, NULL, NULL, NULL, '\.', NULL, NULL, NULL, NULL, NULL);
SELECT setval('people_id_seq', 7);
CREATE SCHEMA "Odd one";
CREATE TABLE "Odd one".posts (
  id INTEGER GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  person INTEGER NOT NULL REFERENCES people (id) ON DELETE CASCADE,
  "Title" TEXT NOT NULL DEFAULT '',
  size INTEGER GENERATED ALWAYS AS (length("Title")) STORED
);
INSERT INTO "Odd one".posts (person, "Title") VALUES (1, 'first'), (1, 'second'), (3, 'a');
CREATE TABLE tags (post INTEGER NOT NULL, tag TEXT NOT NULL, PRIMARY KEY (post, tag));
INSERT INTO tags VALUES (1, 'a'), (1, 'A'), (2, 'b');
CREATE TABLE loose (a INTEGER, b TEXT);
INSERT INTO loose VALUES (1, 'same'), (1, 'same'), (NULL, NULL);
CREATE TABLE empty_ (id INTEGER PRIMARY KEY);
CREATE VIEW titles AS SELECT id, "Title" FROM "Odd one".posts;
CREATE FUNCTION note() RETURNS trigger LANGUAGE plpgsql AS $x$ BEGIN IF NEW.b = 'no; way' THEN NEW.b := ';'; END IF; RETURN NEW; END $x$;
CREATE TRIGGER loose_note BEFORE INSERT ON loose FOR EACH ROW EXECUTE FUNCTION note();
COMMENT ON TABLE people IS 'people; -- and ''more''';
COMMENT ON COLUMN people.name IS 'the name';
