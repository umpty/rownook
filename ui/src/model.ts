import { z } from './shape.ts';

const engines = ['mysql', 'mariadb', 'postgres', 'sqlite'] as const;
export type Engine = (typeof engines)[number];

const environments = ['none', 'development', 'staging', 'production'] as const;
export type Environment = (typeof environments)[number];

export const connection = z.object({
  id: z.string(),
  name: z.string(),
  engine: z.enum(engines),
  environment: z.enum(environments),
  road: z.enum(['direct', 'socket', 'ssh']),
  host: z.string(),
  port: z.number(),
  socket: z.string(),
  file: z.string(),
  user: z.string(),
  database: z.string(),
  ssh_host: z.string(),
  ssh_user: z.string(),
  ssh_port: z.number().nullable(),
  ssh_key: z.string(),
  encryption: z.enum(['automatic', 'off']),
  authority: z.string(),
  pinned: z.string().nullable(),
  read_only: z.boolean(),
  time_zone: z.string(),
});
export type Connection = z.infer<typeof connection>;

export const newConnection: Connection = {
  id: '',
  name: '',
  engine: 'mysql',
  environment: 'none',
  road: 'direct',
  host: '127.0.0.1',
  port: 3306,
  socket: '',
  file: '',
  user: 'root',
  database: '',
  ssh_host: '',
  ssh_user: '',
  ssh_port: null,
  ssh_key: '',
  encryption: 'automatic',
  authority: '',
  pinned: null,
  read_only: false,
  time_zone: '',
};

const protection = z.object({
  state: z.enum(['verified', 'pinned', 'unverified', 'local', 'none']),
  version: z.string().optional(),
});

export const opened = z.object({
  workspace: z.number(),
  connection,
  server: z.object({
    engine: z.enum(engines),
    version: z.string(),
    protection,
    tunnel: z.boolean(),
    local: z.boolean(),
  }),
  schemas: z.array(z.string()),
  schema: z.string().nullable(),
  zone: z.string().nullable(),
  /** What to know about a file of statements. A server has none. */
  remarks: z.array(z.string()).nullable(),
});
export type Opened = z.infer<typeof opened>;

export const connected = z.union([
  opened,
  z.object({ needs: z.literal('password'), trouble: z.string() }),
]);

const tableKind = z.enum(['table', 'view', 'system']);
export const entries = z.array(
  z.object({
    name: z.string(),
    kind: tableKind,
    rows: z.number().nullable(),
    bytes: z.number().nullable(),
  }),
);
export type TableEntry = z.infer<typeof entries>[number];

const column = z.object({ name: z.string(), kind: z.string(), type: z.string() });
export type Column = z.infer<typeof column>;

const tableColumn = column.extend({
  length: z.number().nullable(),
  nullable: z.boolean(),
  default: z.string().nullable(),
  extra: z.string(),
  generated: z.boolean(),
  counts: z.boolean(),
  choices: z.array(z.string()),
  collation: z.string().nullable(),
  comment: z.string(),
});
export type TableColumn = z.infer<typeof tableColumn>;

const relation = z.object({
  name: z.string(),
  schema: z.string(),
  table: z.string(),
  columns: z.array(z.string()),
  other_schema: z.string(),
  other_table: z.string(),
  other_columns: z.array(z.string()),
  on_update: z.string(),
  on_delete: z.string(),
});
export type Relation = z.infer<typeof relation>;

export const table = z.object({
  schema: z.string(),
  name: z.string(),
  kind: tableKind,
  storage: z.string(),
  transactional: z.boolean(),
  rows: z.number().nullable(),
  columns: z.array(tableColumn),
  keys: z.array(
    z.object({
      name: z.string(),
      shown: z.array(z.string()),
      unique: z.boolean(),
      primary: z.boolean(),
      type: z.string(),
    }),
  ),
  outgoing: z.array(relation),
  incoming: z.array(relation),
  triggers: z.array(
    z.object({ name: z.string(), timing: z.string(), event: z.string(), statement: z.string() }),
  ),
  create: z.string(),
  comment: z.string(),
});
export type Table = z.infer<typeof table>;

export const browsed = z.object({
  sheet: z.number(),
  table,
  identity: z.array(z.number()),
  locked: z.enum(['read-only', 'view', 'no-key']).nullable(),
});

export const extent = z.object({
  first: z.number(),
  count: z.number(),
  start: z.boolean(),
  end: z.boolean(),
});
export type Extent = z.infer<typeof extent>;

export const operators = {
  is: 'is',
  'is-not': 'is not',
  less: '<',
  'at-most': '\u2264',
  greater: '>',
  'at-least': '\u2265',
  contains: 'contains',
  'contains-not': 'does not contain',
  starts: 'starts with',
  ends: 'ends with',
  'one-of': 'is one of',
  between: 'between',
  null: 'is NULL',
  'not-null': 'is not NULL',
} as const;
export type Operator = keyof typeof operators;

export type Filter = {
  readonly column: string | null;
  readonly operator: Operator;
  readonly value: string;
  readonly until: string;
};

export type View = {
  readonly filters: readonly Filter[];
  readonly any: boolean;
  readonly condition: string;
  readonly sort: readonly { readonly column: string; readonly descending: boolean }[];
};

export const everything: View = { filters: [], any: false, condition: '', sort: [] };

export const whole = z.object({
  text: z.string().nullable(),
  hex: z.string().nullable(),
  bytes: z.number(),
});

export type Input =
  | { readonly kind: 'null' }
  | { readonly kind: 'default' }
  | { readonly kind: 'text'; readonly value: string }
  | { readonly kind: 'hex'; readonly value: string };

const step = z.object({
  verb: z.enum(['update', 'delete', 'insert']),
  row: z.string(),
  statement: z.string(),
});

export const dumpChanges = z.object({
  tables: z.array(
    z.object({
      table: z.string(),
      changed: z.number(),
      added: z.number(),
      removed: z.number(),
      is_new: z.boolean(),
      is_dropped: z.boolean(),
    }),
  ),
  changes: z.array(step),
  is_cut: z.boolean(),
});

export const plan = z.object({
  table: z.string(),
  steps: z.array(step),
  along: z.array(z.object({ table: z.string(), rows: z.number(), rule: z.string() })),
  unknown: z.array(z.string()),
  triggers: z.array(z.string()),
  atomic: z.boolean(),
});
export type Plan = z.infer<typeof plan>;

export const applied = z.object({
  applied: z.object({
    rows: z.number(),
    altered: z.array(
      z.object({
        row: z.string(),
        column: z.string(),
        typed: z.string(),
        stored: z.string().nullable(),
      }),
    ),
    reload: z.boolean(),
  }),
  extent,
});

export const statements = z.array(
  z.object({
    start: z.number(),
    end: z.number(),
    text: z.string(),
    effect: z.enum(['read', 'write', 'session']),
    danger: z.enum(['update', 'delete', 'truncate', 'drop', 'unsure']).nullable(),
    target: z.string().nullable(),
  }),
);
export type Statement = z.infer<typeof statements>[number];

export const ran = z.object({
  parts: z.array(
    z.object({
      sheet: z.number().nullable(),
      columns: z.array(column),
      count: z.number(),
      outcome: z.object({
        affected: z.number().nullable(),
        last_id: z.number().nullable(),
        warnings: z.number(),
        note: z.string(),
        cut: z.boolean(),
      }),
    }),
  ),
  problem: z.object({ text: z.string() }).nullable(),
  milliseconds: z.number(),
  transaction: z.enum(['none', 'open']),
  schema: z.string().nullable(),
  reconnected: z.boolean(),
  /** What a copy of a file works out by its own rules. */
  remarks: z.array(z.string()),
  history: z.string().nullable(),
});
export type Ran = z.infer<typeof ran>;

export const historyEntries = z.array(
  z.object({
    at: z.number(),
    connection: z.string(),
    schema: z.string().nullable(),
    statement: z.string(),
    milliseconds: z.number(),
    problem: z.string().nullable(),
    masked: z.boolean().default(false),
  }),
);

export const cleaning = z.object({ changed: z.number(), unreadable: z.number() }).nullable();

export const chosenFile = z.object({ file: z.string(), name: z.string() }).nullable();
export type ChosenFile = NonNullable<z.infer<typeof chosenFile>>;

export const look = z.object({ separator: z.string(), records: z.array(z.array(z.string())) });
export type Look = z.infer<typeof look>;

export const progress = z.object({
  rows: z.number(),
  bytes: z.number(),
  total: z.number(),
  done: z.unknown(),
  problem: z.string().nullable(),
});
export type Progress = z.infer<typeof progress>;

export const report = z.object({
  rows: z.number(),
  tables: z.number().optional(),
  views: z.number().optional(),
  statements: z.number().optional(),
  bytes: z.number().optional(),
  left_out: z.array(z.string()).optional(),
});
export type Report = z.infer<typeof report>;

export const favourites = z.array(z.object({ name: z.string(), statement: z.string() }));
export type Favourite = z.infer<typeof favourites>[number];

export const notice = z
  .discriminatedUnion('event', [
    z.object({
      event: z.literal('question'),
      id: z.number(),
      text: z.string(),
      secret: z.boolean(),
    }),
    z.object({ event: z.literal('menu'), item: z.string() }),
    z.object({ event: z.literal('file'), file: z.string(), name: z.string() }),
    z.object({ event: z.literal('drag'), over: z.boolean() }),
  ])
  .nullable();
