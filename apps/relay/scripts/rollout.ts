/**
 * Rolls a new relay Worker out in steps: upload a version, deploy it to a share of the org hubs at a time with a health gate between steps,
 * and keep `GET /v1/rollout` current so bridges show "updating" and link again once it is done. Durable Object class changes cannot be
 * uploaded as a version and fall back to one `wrangler deploy`.
 *
 *   bun run rollout --origin https://relay.example.com [--steps 10,100] [--dwell 120] [--sha <git sha>] [--full] [--dry-run]
 *
 * Each version is tagged with the commit it was built from, and the next rollout compares the Durable Object migrations with that commit;
 * without one, or with a change, it deploys in one go.
 *
 * ROLLOUT_SECRET is the Worker secret of the same name; CLOUDFLARE_API_TOKEN and CLOUDFLARE_ACCOUNT_ID are wrangler's.
 */
import { parseArgs } from "node:util";

export interface Plan {
  origin: string;
  steps: number[];
  dwellS: number;
  /** `auto` compares the Durable Object migrations with the commit the serving version was tagged with */
  full: boolean | "auto";
  /** the commit this version is built from, kept as its version tag for the next rollout to compare with */
  tag?: string | undefined;
  dryRun: boolean;
}

export type Run = (args: string[]) => Promise<string>;
export type Sleep = (ms: number) => Promise<void>;
export type Fetch = (url: string, init?: RequestInit) => Promise<Response>;

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/;
const PROBE_MS = 10_000;

/** the step percentages: strictly rising whole numbers from 1 to 100, ending at 100 */
export function parseSteps(text: string): number[] {
  const steps = text.split(",").map((s) => Number(s.trim()));
  if (!steps.length || steps.some((s, i) => !Number.isInteger(s) || s < 1 || s > 100 || (i > 0 && s <= steps[i - 1]!)) || steps.at(-1) !== 100)
    throw new Error(`--steps is rising percentages ending at 100, e.g. 10,100 (got ${text})`);
  return steps;
}

/** the Durable Object migrations of a wrangler.jsonc, whose comments are whole lines; null when it cannot be read */
export function migrationsOf(config: string): unknown {
  try {
    const text = config
      .split("\n")
      .filter((line) => !line.trim().startsWith("//"))
      .join("\n");
    return (JSON.parse(text) as { migrations?: unknown }).migrations ?? [];
  } catch {
    return null;
  }
}

/** whether the migrations changed between two configs, which only a plain deploy applies; an unreadable one counts as changed */
export function changesMigrations(before: string, after: string): boolean {
  const a = migrationsOf(before);
  const b = migrationsOf(after);
  return a === null || b === null || JSON.stringify(a) !== JSON.stringify(b);
}

/** the tag of a version, from `wrangler versions view --json`, or null */
export function versionTag(output: string): string | null {
  const find = (value: unknown): string | null => {
    if (!value || typeof value !== "object") return null;
    for (const [key, inner] of Object.entries(value as Record<string, unknown>)) {
      if ((key === "workers/tag" || key === "tag") && typeof inner === "string" && inner) return inner;
      const found = find(inner);
      if (found) return found;
    }
    return null;
  };
  try {
    return find(JSON.parse(output));
  } catch {
    return null;
  }
}

/** the version id `wrangler versions upload` printed */
export function uploadedVersion(output: string): string {
  const line = output.split("\n").find((l) => /version id/i.test(l)) ?? output;
  const id = UUID.exec(line)?.[0];
  if (!id) throw new Error(`no version id in the upload output:\n${output}`);
  return id;
}

/** the version serving all traffic, from `wrangler deployments status --json` */
export function servingVersion(output: string): string {
  const parsed = JSON.parse(output) as { versions?: { version_id?: string; percentage?: number }[] };
  const versions = parsed.versions ?? [];
  const top = [...versions].sort((a, b) => (b.percentage ?? 0) - (a.percentage ?? 0))[0];
  if (!top?.version_id || top.percentage !== 100) throw new Error("the Worker is not fully on one version; finish or roll back the last deployment first");
  return top.version_id;
}

/** the `wrangler versions deploy` arguments for one step */
export function deployArgs(previous: string, next: string, percent: number, message: string): string[] {
  const specs = percent === 100 ? [`${next}@100%`] : [`${previous}@${100 - percent}%`, `${next}@${percent}%`];
  return ["versions", "deploy", ...specs, "--message", message, "--yes"];
}

export async function rollout(
  plan: Plan,
  deps: {
    run: Run;
    fetch: Fetch;
    sleep: Sleep;
    secret: string;
    id: string;
    log: (line: string) => void;
    /** whether the Durable Object migrations differ from those at commit `base`; true when that commit cannot be read */
    migrationsChanged?: (base: string) => Promise<boolean>;
  },
) {
  const { run, fetch, sleep, log } = deps;
  const tagged = plan.tag ? ["--tag", plan.tag] : [];
  /** false when the serving Worker has no admin path (404) */
  const admin = async (body: object): Promise<boolean> => {
    if (plan.dryRun) {
      log(`would POST /v1/admin/rollout ${JSON.stringify(body)}`);
      return true;
    }
    const response = await fetch(new URL("/v1/admin/rollout", plan.origin).toString(), {
      method: "POST",
      headers: { authorization: `Bearer ${deps.secret}`, "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    if (response.status === 404) return false;
    if (!response.ok) throw new Error(`rollout ${JSON.stringify(body)} answered ${response.status}: ${await response.text()}`);
    return true;
  };
  /** every probe over the dwell answers: /health from the new version, and the rollout status */
  const gate = async (version: string) => {
    for (let waited = 0; waited < plan.dwellS * 1000; waited += PROBE_MS) {
      if (plan.dryRun) return log(`would probe ${plan.origin}/health and /v1/rollout for ${plan.dwellS} s`);
      const health = await fetch(new URL("/health", plan.origin).toString(), { headers: { "Cloudflare-Workers-Version-Overrides": `scp-relay="${version}"` } });
      const status = await fetch(new URL("/v1/rollout", plan.origin).toString(), { headers: { "cache-control": "no-cache" } });
      if (!health.ok || !status.ok) throw new Error(`the health gate failed: /health ${health.status}, /v1/rollout ${status.status}`);
      await sleep(PROBE_MS);
    }
  };
  const plain = async (why: string) => {
    log(`${why}: one plain deploy, no steps`);
    await run(["deploy", "--message", `rollout ${deps.id}`, ...tagged]);
  };
  if (plan.full === true) return plain("asked for a full deploy");
  const previous = servingVersion(await run(["deployments", "status", "--json"]));
  if (plan.full === "auto") {
    const base = versionTag(await run(["versions", "view", previous, "--json"]));
    if (!base) return plain("the serving version names no commit to compare the Durable Object migrations with");
    if (!deps.migrationsChanged || (await deps.migrationsChanged(base))) return plain(`the Durable Object migrations changed since ${base}`);
  }
  const next = uploadedVersion(await run(["versions", "upload", "--message", `rollout ${deps.id}`, ...tagged]));
  log(`rollout ${deps.id}: ${previous} -> ${next} in steps ${plan.steps.join("%, ")}%`);
  if (!(await admin({ action: "begin", id: deps.id, version: next, steps: plan.steps.length }))) {
    log("the serving Worker has no rollout admin path yet: deploying this version to all hubs at once");
    await run(deployArgs(previous, next, 100, `rollout ${deps.id}, the first with rollouts`));
    return;
  }
  try {
    for (const [i, percent] of plan.steps.entries()) {
      await run(deployArgs(previous, next, percent, `rollout ${deps.id} step ${i + 1}`));
      await admin({ action: "step", id: deps.id, step: i + 1 });
      log(`step ${i + 1}: ${percent}% of the org hubs on ${next}`);
      await gate(next);
    }
  } catch (error) {
    log(`rolling back to ${previous}: ${error instanceof Error ? error.message : String(error)}`);
    await run(deployArgs(next, previous, 100, `rollback ${deps.id}`));
    await admin({ action: "abort", id: deps.id });
    throw error;
  }
  for (let tries = 1; ; tries++) {
    try {
      await admin({ action: "done", id: deps.id });
      break;
    } catch (error) {
      if (tries < 3) {
        await sleep(PROBE_MS);
        continue;
      }
      await admin({ action: "abort", id: deps.id }).catch(() => false);
      throw new Error(`all hubs run ${next}, but the rollout could not be marked done: ${error instanceof Error ? error.message : String(error)}`);
    }
  }
  log(`rollout ${deps.id} done`);
}

if (import.meta.main) {
  const { values } = parseArgs({
    options: {
      origin: { type: "string" },
      steps: { type: "string", default: "10,100" },
      dwell: { type: "string", default: "120" },
      sha: { type: "string" },
      full: { type: "boolean", default: false },
      "dry-run": { type: "boolean", default: false },
    },
  });
  if (!values.origin) throw new Error("--origin is the relay's https origin");
  const dryRun = values["dry-run"] === true;
  const secret = process.env.ROLLOUT_SECRET ?? "";
  if (!secret && !dryRun) throw new Error("ROLLOUT_SECRET is the Worker's rollout secret");
  const sh = async (args: string[]) => {
    const child = Bun.spawn(args, { cwd: `${import.meta.dir}/..`, stdout: "pipe", stderr: "inherit" });
    const [out, code] = await Promise.all([new Response(child.stdout).text(), child.exited]);
    if (code !== 0) throw new Error(`${args.join(" ")} exited ${code}`);
    return out;
  };
  const after = await Bun.file(`${import.meta.dir}/../wrangler.jsonc`).text();
  const migrationsChanged = async (base: string) => {
    try {
      return changesMigrations(await sh(["git", "show", `${base}:./wrangler.jsonc`]), after);
    } catch {
      return true;
    }
  };
  const run: Run = dryRun
    ? async (args) => {
        console.log(`would run wrangler ${args.join(" ")}`);
        if (args[0] === "deployments") return JSON.stringify({ versions: [{ version_id: "00000000-0000-4000-8000-000000000000", percentage: 100 }] });
        if (args[0] === "versions" && args[1] === "view") return JSON.stringify({ annotations: { "workers/tag": "HEAD" } });
        return "Worker Version ID: 11111111-1111-4111-8111-111111111111";
      }
    : (args) => sh(["bunx", "wrangler", ...args]);
  await rollout(
    {
      origin: values.origin,
      steps: parseSteps(values.steps!),
      dwellS: Number(values.dwell),
      full: values.full === true ? true : "auto",
      tag: (values.sha ?? (await sh(["git", "rev-parse", "HEAD"]))).trim().slice(0, 12),
      dryRun,
    },
    {
      run,
      fetch,
      sleep: Bun.sleep,
      secret,
      id: `r-${new Date()
        .toISOString()
        .replace(/[^0-9]/g, "")
        .slice(0, 14)}`,
      log: (line) => console.log(line),
      migrationsChanged,
    },
  );
}
