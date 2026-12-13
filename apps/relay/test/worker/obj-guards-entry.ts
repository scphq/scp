import type { Env } from "../../src/env";
import { OrgHub as Hub } from "../../src/hub/object";

export { default } from "../../src/index";

export class OrgHub extends Hub {
  private elapsed = 0;

  protected override reviewProbeNow(): number {
    return Date.now() + this.elapsed;
  }

  constructor(ctx: DurableObjectState, env: Env & { FAIL_FIRST_PROBE?: string }) {
    if (env.FAIL_FIRST_PROBE) {
      ctx.storage.sql.exec("CREATE TABLE probe_blocker (blocked INTEGER)");
      ctx.storage.sql.exec("CREATE TRIGGER obj_review_probe_write BEFORE INSERT ON probe_blocker BEGIN SELECT 1; END");
    }
    super(ctx, env);
  }

  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const { sql } = this.ctx.storage;
    if (url.searchParams.has("advance")) this.elapsed += 10 * 60_000;
    if (url.searchParams.has("unblock")) {
      const response = await super.fetch(request);
      sql.exec("DROP TABLE probe_blocker");
      sql.exec("CREATE TABLE obj_review_probe (settings TEXT)");
      sql.exec("INSERT INTO obj_review_policy (space, generation) VALUES ('', 1)");
      return response;
    }
    if (url.pathname !== "/test/guards") return super.fetch(request);
    const valid = '{"review":{"mode":"required"}}';
    const json = [valid, "{bad"].map((settings) => {
      const probe = (expression: string) => {
        try {
          return sql.exec(`SELECT ${expression} AS v`, settings).one().v;
        } catch (error) {
          return String(error);
        }
      };
      return { valid: probe("json_valid(?)"), mode: probe("json_extract(?, '$.review.mode')"), type: probe("json_type(?, '$.review')") };
    });
    const guards = sql.exec("SELECT name FROM sqlite_master WHERE type = 'trigger' AND name GLOB 'obj_review_guard_v1_*' ORDER BY name").toArray();
    const snapshot = () => ["obj_spaces", "obj_items", "obj_reviews", "obj_events"].map((table) => sql.exec(`SELECT * FROM ${table} ORDER BY id`).toArray());
    const attempts = [
      "UPDATE obj_items SET state = 'done', state_cat = 'completed', version = version + 1",
      `INSERT INTO obj_items (id, space, number, kind, title, body, state, state_cat, priority, prio_rank, creator, path, depth, rank, created_at, updated_at, version)
       SELECT 'old', space, 2, kind, title, body, 'done', 'completed', priority, prio_rank, creator, path, depth, rank, created_at, updated_at, 1 FROM obj_items`,
      "UPDATE obj_spaces SET settings = '{bad'",
    ].map((write) => {
      const before = snapshot();
      let error = "";
      try {
        this.ctx.storage.transactionSync(() => {
          sql.exec("UPDATE obj_spaces SET seq = seq + 1, next_number = next_number + 1");
          sql.exec("UPDATE obj_items SET r_completed = r_completed + 1");
          sql.exec("INSERT INTO obj_events (space, seq, id, at, actor, type, summary) SELECT id, seq, 'old', 1, created_by, 'updated', 'old' FROM obj_spaces");
          sql.exec(write);
        });
      } catch (e) {
        error = String(e);
      }
      return { error, before, after: snapshot() };
    });
    return Response.json({ json, guards, attempts });
  }
}
