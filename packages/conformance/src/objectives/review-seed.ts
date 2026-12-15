export type ReviewFixture =
  | { kind: "legacy"; item: string; prior: string }
  | { kind: "tree"; admin: string; worker: string }
  | { kind: "group"; admin: string; worker: string }
  | { kind: "adoption"; machine: string; replacement: string }
  | { kind: "unproven" | "purged" | "uncached"; worker: string }
  | { kind: "unbound"; machine: string };

export const reviewSeedUrl = "https://hub.internal/test/seed-review";

export function parseReviewSeed(value: unknown): ReviewFixture | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const { kind, item, prior, admin, worker, machine, replacement } = value as Record<string, unknown>;
  const size = Object.keys(value).length;
  const valid = (field: unknown): field is string => typeof field === "string" && field.trim().length > 0;
  switch (kind) {
    case "legacy":
      return size === 3 && valid(item) && valid(prior) ? { kind, item, prior } : null;
    case "tree":
    case "group":
      return size === 3 && valid(admin) && valid(worker) ? { kind, admin, worker } : null;
    case "uncached":
    case "unproven":
    case "purged":
      return size === 2 && valid(worker) ? { kind, worker } : null;
    case "unbound":
      return size === 2 && valid(machine) ? { kind, machine } : null;
    case "adoption":
      return size === 3 && valid(machine) && valid(replacement) ? { kind, machine, replacement } : null;
    default:
      return null;
  }
}

/** Older or incomplete stores that a client cannot create through RPC. Only on disposable fixture databases. */
export function applyReviewSeed(
  fixture: ReviewFixture,
  execute: (sql: string, ...params: (string | number)[]) => number,
  transaction: (write: () => number) => number,
): number {
  return transaction(() => {
    switch (fixture.kind) {
      case "legacy":
        return execute("UPDATE obj_items SET review_contributors = ? WHERE id = ?", JSON.stringify([fixture.prior]), fixture.item);
      case "tree":
        return execute(
          "INSERT INTO admins (subject, scope_kind, scope, granted_at) SELECT a.id, 'tree', w.id, ? FROM endpoints a, endpoints w WHERE a.id = ? AND w.id = ?",
          Date.now(),
          fixture.admin,
          fixture.worker,
        );
      case "group": {
        // Only local rows carry runtime groups. Model a legacy holder without a current machine.
        const { admin, worker } = fixture;
        if (!execute("UPDATE endpoints SET remote = NULL WHERE id = ? AND EXISTS (SELECT 1 FROM endpoints WHERE id = ?)", worker, admin)) return 0;
        const id = crypto.randomUUID();
        const now = Date.now();
        const insert = (sql: string, ...params: (string | number)[]) => {
          const changes = execute(sql, ...params);
          if (!changes) throw new Error("Missing group fixture row");
          return changes;
        };
        insert("INSERT INTO groups (name, owner, created_at, id) VALUES ('workers', ?, ?, ?)", admin, now, id);
        insert("INSERT INTO group_members (name, endpoint, added_by, at) VALUES ('workers', ?, ?, ?)", worker, admin, now);
        return insert("INSERT INTO admins (subject, scope_kind, scope, scope_id, granted_at) VALUES (?, 'group', 'workers', ?, ?)", admin, id, now);
      }
      case "uncached":
        return execute("UPDATE endpoints SET obj_controller = NULL WHERE id = ? AND kind = 'agent'", fixture.worker);
      case "unproven":
        return execute("UPDATE endpoints SET remote = NULL, obj_controller = NULL WHERE id = ? AND kind = 'agent'", fixture.worker);
      case "purged":
        return execute("DELETE FROM endpoints WHERE id = ? AND kind = 'agent'", fixture.worker);
      case "unbound":
        return execute("DELETE FROM machines WHERE name = ?", fixture.machine);
      case "adoption":
        // Model a new binder with the original direct claim and its queue still in place.
        return execute("UPDATE OR REPLACE machines SET name = ? WHERE name = ? AND kind = 'client'", fixture.machine, fixture.replacement);
    }
  });
}
