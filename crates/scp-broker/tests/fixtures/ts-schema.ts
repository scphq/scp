import { Database } from "bun:sqlite";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { RelayCore } from "../../../../packages/core/src/core";

const db = new Database(":memory:");
const sql = { all: <T>(query: string, ...params: (string | number | null)[]): T[] => db.query(query).all(...params) as T[] };
const core = new RelayCore(sql, { now: () => 1_700_000_000_000, hash: (text) => text, transaction: (fn) => db.transaction(fn).immediate() });
core.migrate();
const schema = sql.all("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name");
const data = Object.fromEntries(["endpoints", "relay_migrations"].map((table) => [table, sql.all(`SELECT * FROM ${table} ORDER BY rowid`)]));
const seed = [
  { query: "DELETE FROM relay_migrations", params: [] },
  {
    query: "INSERT INTO endpoints (id, handle, kind, created_at, rules, caps) VALUES (?, ?, 'agent', 0, ?, ?)",
    params: [
      "ep_old",
      "worker",
      JSON.stringify({ in: ["tree:self"], out: ["tree:self"] }),
      JSON.stringify({
        caps: [
          { id: "cap1", dir: "out", sels: [{ sel: "tree:self" }] },
          { id: "cap2", dir: "in", sels: [{ sel: "tree:self", via: "ep_parent" }] },
        ],
        allow: { empty: [], kept: [{ sel: "tree:self" }] },
        lifted: ["cap3"],
        unused: true,
      }),
    ],
  },
  {
    query: "INSERT INTO endpoints (id, handle, kind, created_at, rules) VALUES ('ep_mixed', 'mixed', 'agent', 0, ?)",
    params: [JSON.stringify({ in: ["tree:self", "tree:parent"], out: ["tree:self"] })],
  },
  ...[
    ["live", "ep_old", null, null],
    ["missing", "ep_missing", null, null],
    ["used", "ep_old", "ep_old", null],
    ["revoked", "ep_old", null, 1],
  ].map(([token, under, used, revoked]) => ({
    query:
      "INSERT INTO grants (token_hash, issuer, under, caps, used_by, revoked_at, created_at, expires_at) VALUES (?, 'ep_old', ?, ?, ?, ?, 0, 9999999999999)",
    params: [token, under, JSON.stringify([{ dir: "in", sels: [{ sel: "tree:self" }] }]), used, revoked],
  })),
];
for (const { query, params } of seed) sql.all(query, ...params);
core.migrate();
const after = {
  endpoints: sql.all("SELECT id, rules, caps FROM endpoints WHERE kind = 'agent' ORDER BY rowid"),
  grants: sql.all("SELECT token_hash, caps FROM grants ORDER BY rowid"),
  audit: sql.all("SELECT at, event, endpoint, ref, detail FROM audit ORDER BY id"),
};
db.close();

function comparable(name: string, text: string): string {
  if (name !== "ts-relay.json") return text;
  // The clock is fixed, but RelayCore draws eight random bytes for each built-in endpoint.
  return text.replace(/(?<="id": "ep_[0-9a-z]{9})[0-9a-f]{16}(?=",\s+"handle": "_(?:relay|human)")/g, "0".repeat(16));
}

const check = process.argv.includes("--check");
const fixtures = { "ts-schema.json": schema, "ts-relay.json": data, "ts-tree.json": { seed, after } };
for (const [name, fixture] of Object.entries(fixtures)) {
  const file = new URL(name, import.meta.url);
  const text = `${JSON.stringify(fixture, null, 2)}\n`;
  if (!check) writeFileSync(file, text);
  else if (!existsSync(file) || comparable(name, readFileSync(file, "utf8")) !== comparable(name, text)) {
    console.error(`${name} drifted from the TypeScript broker: run bun crates/scp-broker/tests/fixtures/ts-schema.ts`);
    process.exitCode = 1;
  }
}
