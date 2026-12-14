import type { Database } from "bun:sqlite";

export type ReviewFixture =
  | { kind: "legacy"; item: string; prior: string }
  | { kind: "tree"; admin: string; worker: string }
  | { kind: "group"; admin: string; worker: string }
  | { kind: "unbound"; machine: string };

/** Older or incomplete stores that a client cannot create through RPC. Only on disposable fixture databases. */
export function seedReviewFixture(db: Database, fixture: ReviewFixture) {
  switch (fixture.kind) {
    case "legacy":
      return db.query("UPDATE obj_items SET review_contributors = ? WHERE id = ?").run(JSON.stringify([fixture.prior]), fixture.item);
    case "tree":
      return db.query("INSERT INTO admins (subject, scope_kind, scope, granted_at) VALUES (?, 'tree', ?, ?)").run(fixture.admin, fixture.worker, Date.now());
    case "group":
      // Only local rows carry runtime groups. Model a legacy holder without a current machine.
      return db.transaction(() => {
        const id = crypto.randomUUID();
        const now = Date.now();
        db.query("UPDATE endpoints SET remote = NULL WHERE id = ?").run(fixture.worker);
        db.query("INSERT INTO groups (name, owner, created_at, id) VALUES ('workers', ?, ?, ?)").run(fixture.admin, now, id);
        db.query("INSERT INTO group_members (name, endpoint, added_by, at) VALUES ('workers', ?, ?, ?)").run(fixture.worker, fixture.admin, now);
        return db
          .query("INSERT INTO admins (subject, scope_kind, scope, scope_id, granted_at) VALUES (?, 'group', 'workers', ?, ?)")
          .run(fixture.admin, id, now);
      })();
    case "unbound":
      return db.query("DELETE FROM machines WHERE name = ?").run(fixture.machine);
  }
}
