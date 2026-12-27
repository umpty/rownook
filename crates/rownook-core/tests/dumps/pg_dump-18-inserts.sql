--
-- PostgreSQL database dump
--

\restrict D37FMfzwh4yjdNMFh9wQOSbyo9fzzzZsZkdydqGT67PhDuFWxTj4l5PQfHNoLl2

-- Dumped from database version 18.7 (Debian 18.7-1.pgdg13+5)
-- Dumped by pg_dump version 18.7 (Debian 18.7-1.pgdg13+5)

SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET transaction_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;

--
-- Name: Odd one; Type: SCHEMA; Schema: -; Owner: postgres
--

CREATE SCHEMA "Odd one";


ALTER SCHEMA "Odd one" OWNER TO postgres;

--
-- Name: mood; Type: TYPE; Schema: public; Owner: postgres
--

CREATE TYPE public.mood AS ENUM (
    'good',
    'it''s',
    'a,b'
);


ALTER TYPE public.mood OWNER TO postgres;

--
-- Name: note(); Type: FUNCTION; Schema: public; Owner: postgres
--

CREATE FUNCTION public.note() RETURNS trigger
    LANGUAGE plpgsql
    AS $$ BEGIN IF NEW.b = 'no; way' THEN NEW.b := ';'; END IF; RETURN NEW; END $$;


ALTER FUNCTION public.note() OWNER TO postgres;

SET default_tablespace = '';

SET default_table_access_method = heap;

--
-- Name: posts; Type: TABLE; Schema: Odd one; Owner: postgres
--

CREATE TABLE "Odd one".posts (
    id integer NOT NULL,
    person integer NOT NULL,
    "Title" text DEFAULT ''::text NOT NULL,
    size integer GENERATED ALWAYS AS (length("Title")) STORED
);


ALTER TABLE "Odd one".posts OWNER TO postgres;

--
-- Name: posts_id_seq; Type: SEQUENCE; Schema: Odd one; Owner: postgres
--

ALTER TABLE "Odd one".posts ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME "Odd one".posts_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);


--
-- Name: empty_; Type: TABLE; Schema: public; Owner: postgres
--

CREATE TABLE public.empty_ (
    id integer NOT NULL
);


ALTER TABLE public.empty_ OWNER TO postgres;

--
-- Name: loose; Type: TABLE; Schema: public; Owner: postgres
--

CREATE TABLE public.loose (
    a integer,
    b text
);


ALTER TABLE public.loose OWNER TO postgres;

--
-- Name: people; Type: TABLE; Schema: public; Owner: postgres
--

CREATE TABLE public.people (
    id integer NOT NULL,
    name character varying(60) NOT NULL,
    ok boolean DEFAULT true,
    big bigint,
    price numeric(40,20),
    free numeric,
    single real,
    real_ double precision,
    bits bit(10),
    day date,
    clock time(3) without time zone,
    made timestamp without time zone DEFAULT now(),
    seen timestamp with time zone,
    span interval,
    mood public.mood DEFAULT 'good'::public.mood,
    raw bytea,
    notes text,
    about jsonb,
    plain json,
    list text[],
    key uuid,
    net inet
);


ALTER TABLE public.people OWNER TO postgres;

--
-- Name: TABLE people; Type: COMMENT; Schema: public; Owner: postgres
--

COMMENT ON TABLE public.people IS 'people; -- and ''more''';


--
-- Name: COLUMN people.name; Type: COMMENT; Schema: public; Owner: postgres
--

COMMENT ON COLUMN public.people.name IS 'the name';


--
-- Name: people_id_seq; Type: SEQUENCE; Schema: public; Owner: postgres
--

CREATE SEQUENCE public.people_id_seq
    AS integer
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


ALTER SEQUENCE public.people_id_seq OWNER TO postgres;

--
-- Name: people_id_seq; Type: SEQUENCE OWNED BY; Schema: public; Owner: postgres
--

ALTER SEQUENCE public.people_id_seq OWNED BY public.people.id;


--
-- Name: tags; Type: TABLE; Schema: public; Owner: postgres
--

CREATE TABLE public.tags (
    post integer NOT NULL,
    tag text NOT NULL
);


ALTER TABLE public.tags OWNER TO postgres;

--
-- Name: titles; Type: VIEW; Schema: public; Owner: postgres
--

CREATE VIEW public.titles AS
 SELECT id,
    "Title"
   FROM "Odd one".posts;


ALTER VIEW public.titles OWNER TO postgres;

--
-- Name: people id; Type: DEFAULT; Schema: public; Owner: postgres
--

ALTER TABLE ONLY public.people ALTER COLUMN id SET DEFAULT nextval('public.people_id_seq'::regclass);


--
-- Data for Name: posts; Type: TABLE DATA; Schema: Odd one; Owner: postgres
--

INSERT INTO "Odd one".posts (id, person, "Title") OVERRIDING SYSTEM VALUE VALUES (1, 1, 'first');
INSERT INTO "Odd one".posts (id, person, "Title") OVERRIDING SYSTEM VALUE VALUES (2, 1, 'second');
INSERT INTO "Odd one".posts (id, person, "Title") OVERRIDING SYSTEM VALUE VALUES (3, 3, 'a');


--
-- Data for Name: empty_; Type: TABLE DATA; Schema: public; Owner: postgres
--



--
-- Data for Name: loose; Type: TABLE DATA; Schema: public; Owner: postgres
--

INSERT INTO public.loose (a, b) VALUES (1, 'same');
INSERT INTO public.loose (a, b) VALUES (1, 'same');
INSERT INTO public.loose (a, b) VALUES (NULL, NULL);


--
-- Data for Name: people; Type: TABLE DATA; Schema: public; Owner: postgres
--

INSERT INTO public.people (id, name, ok, big, price, free, single, real_, bits, day, clock, made, seen, span, mood, raw, notes, about, plain, list, key, net) VALUES (1, 'Ann', true, 9223372036854775807, 12345678901234567890.12345678901234567890, 'NaN', 0.1, 0.1, B'1000000001', '2024-02-29', '23:59:59.999', '2024-01-01 00:00:00.123456', '2024-01-01 08:00:00+00', '1 year 2 days 03:04:05', 'it''s', '\x00ff275c0a', 'line
line
	tab ''quote'' "double" back\slash end \N \.', '{"a": "x\ty", "b": [1, 2.50, null]}', '{"b" : 1,  "a": 2}', '{"a,b",NULL,"NULL","c\"d"}', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '10.0.0.1/8');
INSERT INTO public.people (id, name, ok, big, price, free, single, real_, bits, day, clock, made, seen, span, mood, raw, notes, about, plain, list, key, net) VALUES (2, '', false, -9223372036854775808, 0.00000000000000000000, 0.000000000000000000000000000001, 'Infinity', '-Infinity', B'0000000000', 'infinity', '00:00:00', '-infinity', '0044-03-15 12:00:00+00 BC', '-1 days', 'a,b', '\x', '', 'null', 'null', '{}', NULL, NULL);
INSERT INTO public.people (id, name, ok, big, price, free, single, real_, bits, day, clock, made, seen, span, mood, raw, notes, about, plain, list, key, net) VALUES (3, '👩‍💻 ''); DROP TABLE people; --', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
INSERT INTO public.people (id, name, ok, big, price, free, single, real_, bits, day, clock, made, seen, span, mood, raw, notes, about, plain, list, key, net) VALUES (7, '\N', NULL, 9007199254740993, 0.00000000000000000001, 1.50, 3.14159, 5e-324, NULL, '0001-01-01', NULL, NULL, NULL, NULL, NULL, NULL, '\.', NULL, NULL, NULL, NULL, NULL);


--
-- Data for Name: tags; Type: TABLE DATA; Schema: public; Owner: postgres
--

INSERT INTO public.tags (post, tag) VALUES (1, 'a');
INSERT INTO public.tags (post, tag) VALUES (1, 'A');
INSERT INTO public.tags (post, tag) VALUES (2, 'b');


--
-- Name: posts_id_seq; Type: SEQUENCE SET; Schema: Odd one; Owner: postgres
--

SELECT pg_catalog.setval('"Odd one".posts_id_seq', 3, true);


--
-- Name: people_id_seq; Type: SEQUENCE SET; Schema: public; Owner: postgres
--

SELECT pg_catalog.setval('public.people_id_seq', 7, true);


--
-- Name: posts posts_pkey; Type: CONSTRAINT; Schema: Odd one; Owner: postgres
--

ALTER TABLE ONLY "Odd one".posts
    ADD CONSTRAINT posts_pkey PRIMARY KEY (id);


--
-- Name: empty_ empty__pkey; Type: CONSTRAINT; Schema: public; Owner: postgres
--

ALTER TABLE ONLY public.empty_
    ADD CONSTRAINT empty__pkey PRIMARY KEY (id);


--
-- Name: people people_name_key; Type: CONSTRAINT; Schema: public; Owner: postgres
--

ALTER TABLE ONLY public.people
    ADD CONSTRAINT people_name_key UNIQUE (name);


--
-- Name: people people_pkey; Type: CONSTRAINT; Schema: public; Owner: postgres
--

ALTER TABLE ONLY public.people
    ADD CONSTRAINT people_pkey PRIMARY KEY (id);


--
-- Name: tags tags_pkey; Type: CONSTRAINT; Schema: public; Owner: postgres
--

ALTER TABLE ONLY public.tags
    ADD CONSTRAINT tags_pkey PRIMARY KEY (post, tag);


--
-- Name: loose loose_note; Type: TRIGGER; Schema: public; Owner: postgres
--

CREATE TRIGGER loose_note BEFORE INSERT ON public.loose FOR EACH ROW EXECUTE FUNCTION public.note();


--
-- Name: posts posts_person_fkey; Type: FK CONSTRAINT; Schema: Odd one; Owner: postgres
--

ALTER TABLE ONLY "Odd one".posts
    ADD CONSTRAINT posts_person_fkey FOREIGN KEY (person) REFERENCES public.people(id) ON DELETE CASCADE;


--
-- PostgreSQL database dump complete
--

\unrestrict D37FMfzwh4yjdNMFh9wQOSbyo9fzzzZsZkdydqGT67PhDuFWxTj4l5PQfHNoLl2

