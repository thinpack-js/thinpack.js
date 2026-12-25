"use strict";

const { DatabaseSync } = require("node:sqlite");
const { now, measure, report } = require("./_report.cjs");

const db = new DatabaseSync(":memory:");
db.exec(`
  CREATE TABLE items (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    score REAL NOT NULL,
    active INTEGER NOT NULL,
    tag TEXT NOT NULL,
    payload BLOB NOT NULL
  );
`);

const insertStmt = db.prepare(
  "INSERT INTO items (id, name, score, active, tag, payload) VALUES (?, ?, ?, ?, ?, ?)"
);
const selectStmt = db.prepare(
  "SELECT id, name, score, active, tag, payload FROM items WHERE id > ?"
);
const blob = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);

const sub = {};
const start = now();
let total = 0;

measure(sub, "bulk_insert_5k", () => {
  db.exec("BEGIN");
  for (let i = 1; i <= 5000; i++) {
    const info = insertStmt.run(i, `item-${i}`, i * 0.5, i & 1, `tag-${i & 15}`, blob);
    total += Number(info.changes);
  }
  db.exec("COMMIT");
});

measure(sub, "bulk_select_80k_rows", () => {
  for (let round = 0; round < 20; round++) {
    const rows = selectStmt.all(1000);
    if (rows.length !== 4000) throw new Error(`expected 4000 rows, got ${rows.length}`);
    total += rows.length + rows[0].id + rows[3999].id;
  }
});

db.close();
report(start, total, sub);
