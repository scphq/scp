import { describe, expect, test } from "bun:test";
import { changesMigrations, deployArgs, parseSteps, rollout, servingVersion, uploadedVersion, versionTag } from "../scripts/rollout";

const OLD = "00000000-0000-4000-8000-000000000000";
const NEW = "11111111-1111-4111-8111-111111111111";

function harness(options: { failHealthAt?: number; adminMissing?: boolean; untagged?: boolean; migrated?: boolean; doneFails?: boolean } = {}) {
  const runs: string[][] = [];
  const posts: Record<string, unknown>[] = [];
  const bases: string[] = [];
  let probes = 0;
  return {
    runs,
    posts,
    deps: {
      run: async (args: string[]) => {
        runs.push(args);
        if (args[0] === "deployments") return JSON.stringify({ versions: [{ version_id: OLD, percentage: 100 }] });
        if (args[0] === "versions" && args[1] === "upload") return `Uploaded scp-relay\nWorker Version ID: ${NEW}\n`;
        if (args[0] === "versions" && args[1] === "view") return JSON.stringify({ id: OLD, annotations: options.untagged ? {} : { "workers/tag": "abc123" } });
        return "";
      },
      fetch: async (url: string, init?: RequestInit) => {
        if (url.endsWith("/v1/admin/rollout")) {
          const body = JSON.parse(String(init?.body));
          posts.push(body);
          return new Response("{}", { status: options.adminMissing ? 404 : options.doneFails && body.action === "done" ? 500 : 200 });
        }
        if (url.endsWith("/health")) probes++;
        return new Response("{}", { status: url.endsWith("/health") && probes === options.failHealthAt ? 502 : 200 });
      },
      sleep: async () => {},
      secret: "s",
      id: "r-1",
      log: () => {},
      migrationsChanged: async (base: string) => {
        bases.push(base);
        return options.migrated === true;
      },
    },
    bases,
  };
}

const plan = { origin: "https://relay.example", steps: [10, 100], dwellS: 20, full: "auto" as const, tag: "def456", dryRun: false };

describe("the rollout script", () => {
  test("uploads, steps through the percentages with a gate between, and marks the rollout done", async () => {
    const h = harness();
    await rollout(plan, h.deps);
    expect(h.bases).toEqual(["abc123"]);
    expect(h.runs).toEqual([
      ["deployments", "status", "--json"],
      ["versions", "view", OLD, "--json"],
      ["versions", "upload", "--message", "rollout r-1", "--tag", "def456"],
      ["versions", "deploy", `${OLD}@90%`, `${NEW}@10%`, "--message", "rollout r-1 step 1", "--yes"],
      ["versions", "deploy", `${NEW}@100%`, "--message", "rollout r-1 step 2", "--yes"],
    ]);
    expect(h.posts.map((p) => p.action)).toEqual(["begin", "step", "step", "done"]);
    expect(h.posts[0]).toMatchObject({ id: "r-1", version: NEW, steps: 2 });
  });

  test("a failed health gate rolls back to the previous version and aborts the rollout", async () => {
    const h = harness({ failHealthAt: 2 });
    await expect(rollout(plan, h.deps)).rejects.toThrow("the health gate failed");
    expect(h.runs.at(-1)).toEqual(["versions", "deploy", `${OLD}@100%`, "--message", "rollback r-1", "--yes"]);
    expect(h.posts.map((p) => p.action)).toEqual(["begin", "step", "abort"]);
  });

  test("a serving Worker without the admin path gets this version on all hubs in one step", async () => {
    const h = harness({ adminMissing: true });
    await rollout(plan, h.deps);
    expect(h.runs.at(-1)).toEqual(["versions", "deploy", `${NEW}@100%`, "--message", "rollout r-1, the first with rollouts", "--yes"]);
    expect(h.runs.filter((r) => r[1] === "deploy")).toHaveLength(1);
  });

  test("a failed gate after the last step still rolls back", async () => {
    const h = harness({ failHealthAt: 3 });
    await expect(rollout(plan, h.deps)).rejects.toThrow("the health gate failed");
    expect(h.runs.at(-1)).toEqual(["versions", "deploy", `${OLD}@100%`, "--message", "rollback r-1", "--yes"]);
    expect(h.posts.map((p) => p.action)).toEqual(["begin", "step", "step", "abort"]);
  });

  test("a migration change since the serving version's commit, an untagged serving version, or --full deploys once in full", async () => {
    for (const [options, full] of [
      [{ migrated: true }, "auto"],
      [{ untagged: true }, "auto"],
      [{}, true],
    ] as const) {
      const h = harness(options);
      await rollout({ ...plan, full }, h.deps);
      expect(h.runs.at(-1)).toEqual(["deploy", "--message", "rollout r-1", "--tag", "def456"]);
      expect(h.runs.some((r) => r[1] === "upload")).toBe(false);
      expect(h.posts).toEqual([]);
    }
  });

  test("a rollout that cannot be marked done is marked aborted and fails loudly", async () => {
    const h = harness({ doneFails: true });
    await expect(rollout(plan, h.deps)).rejects.toThrow("could not be marked done");
    expect(h.posts.map((p) => p.action)).toEqual(["begin", "step", "step", "done", "done", "done", "abort"]);
  });

  test("parses its inputs", () => {
    expect(parseSteps("5,25,100")).toEqual([5, 25, 100]);
    expect(() => parseSteps("25,5,100")).toThrow();
    expect(() => parseSteps("10,50")).toThrow();
    expect(uploadedVersion(`Worker Version ID: ${NEW}`)).toBe(NEW);
    expect(() => uploadedVersion("no id")).toThrow();
    expect(servingVersion(JSON.stringify({ versions: [{ version_id: OLD, percentage: 100 }] }))).toBe(OLD);
    expect(() => servingVersion(JSON.stringify({ versions: [{ version_id: OLD, percentage: 60 }] }))).toThrow();
    expect(deployArgs(OLD, NEW, 25, "m")).toEqual(["versions", "deploy", `${OLD}@75%`, `${NEW}@25%`, "--message", "m", "--yes"]);
    const config = (migrations: string) =>
      `{\n  // the relay\n  "name": "scp-relay",\n  "routes": [{ "pattern": "https://x" }],\n  "migrations": ${migrations}\n}`;
    const v1 = `[{ "tag": "v1", "new_sqlite_classes": ["OrgHub"] }]`;
    expect(changesMigrations(config(v1), config(v1))).toBe(false);
    expect(changesMigrations(config(v1), config(`[{ "tag": "v1", "new_sqlite_classes": ["OrgHub"] }, { "tag": "v2", "new_sqlite_classes": ["Other"] }]`))).toBe(
      true,
    );
    expect(changesMigrations("not json", config(v1))).toBe(true);
    expect(versionTag(JSON.stringify({ annotations: { "workers/tag": "abc" } }))).toBe("abc");
    expect(versionTag(JSON.stringify({ annotations: {} }))).toBeNull();
  });
});
