// ID: <file> > <classname> > <name> from Bun's testcase, or <file> > <name> for an empty classname.
// Use package-relative paths with "/" and the decoded classname as emitted (innermost describe first).
// If file is absent, use the outer testsuite name. Only cause "timeout" uses the file path alone.
import { existsSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";

const causes = ["local transport", "POSIX shell", "signals and process groups", "paths and modes", "timeout"];
type Known = { groups: { cause: string; reason: string; tests: string[] }[] };
type Failure = string | { "@message"?: string; "#text"?: string };
type Test = {
  "@file"?: string;
  "@classname"?: string;
  "@name": string;
  failure?: Failure | Failure[];
  error?: Failure | Failure[];
  skipped?: unknown;
};
type Suite = { "@name"?: string; testsuite?: Suite | Suite[]; testcase?: Test | Test[] };

function knownFailures(known: Known) {
  if (!Array.isArray(known?.groups)) throw new Error("expected a groups array");
  const entries = new Map<string, string>();
  for (const { cause, reason, tests } of known.groups) {
    if (!causes.includes(cause)) throw new Error(`unknown cause: ${cause}`);
    if (typeof reason !== "string" || !reason.trim() || !Array.isArray(tests)) throw new Error(`expected a reason and tests for ${cause}`);
    for (const id of tests) {
      if (typeof id !== "string" || !id.trim()) throw new Error(`invalid test ID for ${cause}`);
      const fileOnly = !id.includes(" > ");
      if (fileOnly !== (cause === "timeout")) throw new Error(`invalid test ID for ${cause}: ${id}`);
      if (entries.has(id)) throw new Error(`duplicate entry: ${id}`);
      entries.set(id, cause);
    }
  }
  return entries;
}

function* cases(suite: Suite, file = suite["@name"]): Generator<{ id: string; test: Test }> {
  for (const test of [suite.testcase ?? []].flat()) {
    const path = test["@file"] ?? file;
    if (!path || !test["@name"]) throw new Error("JUnit testcase missing file or name");
    const id = [path.replaceAll("\\", "/").replace(/^\.\//, ""), test["@classname"], test["@name"]].filter(Boolean).join(" > ");
    yield { id, test };
  }
  for (const child of [suite.testsuite ?? []].flat()) yield* cases(child, file);
}

function* parseReport(xml: string) {
  const root = Bun.XML.parse(xml) as Suite & { testsuites?: Suite };
  for (const suite of [(root.testsuites ?? root).testsuite ?? []].flat()) yield* cases(suite);
}

function firstLine(problem: Failure | Failure[]) {
  const first = Array.isArray(problem) ? problem[0] : problem;
  const message = typeof first === "string" ? first : first?.["@message"] || first?.["#text"];
  return message?.trim().split(/[\r\n]/, 1)[0] || "(no message)";
}

export function checkFailures(xml: string, known: Known, exitCode?: string) {
  return checkReports([{ file: "", xml, exitCode }], known);
}

type Report = { file: string; xml: string; exitCode: string | undefined };

export function checkDirectory(dir: string, known: Known) {
  const files: string[] = JSON.parse(readFileSync(join(dir, "files.json"), "utf8"));
  if (!Array.isArray(files) || !files.length) throw new Error("no test files in report directory");
  const reports = files.map((file) => {
    const path = join(dir, file);
    const exitCode = existsSync(`${path}.status`) ? readFileSync(`${path}.status`, "utf8") : "";
    const xml = existsSync(`${path}.xml`) ? readFileSync(`${path}.xml`, "utf8") : "";
    return { file, xml, exitCode };
  });
  return checkReports(reports, known);
}

function checkReports(reports: Report[], known: Known) {
  const entries = knownFailures(known);
  const counts = new Map(causes.map((cause) => [cause, 0]));
  const failed = new Set<string>();
  const stale = new Set<string>();
  const errors: string[] = [];
  let total = 0;
  let skipped = 0;
  for (const { file, xml, exitCode } of reports) {
    const prefix = file ? `${file}: ` : "";
    const timedOut = file !== "" && exitCode === "timeout";
    if (timedOut) {
      failed.add(file);
      if (entries.has(file)) counts.set("timeout", counts.get("timeout")! + 1);
      else errors.push(`new timeout: ${file}`);
      if (!xml) continue;
    }
    let tests: { id: string; test: Test }[] = [];
    try {
      if (!xml.trim()) throw new Error("missing or empty JUnit report");
      tests = Array.from(parseReport(xml));
      if (!tests.length) throw new Error("zero test cases in JUnit report");
    } catch (error) {
      errors.push(`${prefix}${error instanceof Error ? error.message : error}`);
    }
    let hasFailure = false;
    for (const { id, test } of tests) {
      total++;
      const cause = entries.get(id);
      const problem = test.failure ?? test.error;
      if (problem !== undefined) {
        hasFailure = true;
        failed.add(id);
        if (cause) counts.set(cause, counts.get(cause)! + 1);
        else errors.push(`new failure: ${id}: ${firstLine(problem)}`);
      } else {
        if ("skipped" in test) skipped++;
        if (cause) stale.add(id);
      }
    }
    // Bun can omit file load errors from a valid report.
    if (!timedOut && exitCode !== undefined && exitCode !== "0" && (exitCode !== "1" || !hasFailure)) {
      errors.push(`${prefix}unexpected bun test exit code ${exitCode || "(missing)"}, check the raw log`);
    }
  }
  if (total === skipped) errors.push("no tests executed");
  for (const id of entries.keys()) if (!failed.has(id)) stale.add(id);
  for (const id of stale) errors.push(`stale entry: ${id}, remove it from the file`);
  const summary = [`${total} cases, ${skipped} skipped`, ...Array.from(counts, ([cause, count]) => `${cause}: ${count}`)].join(", ");
  if (errors.length) throw new Error([summary, ...errors].join("\n"));
  return summary;
}

if (import.meta.main) {
  const { positionals, values } = parseArgs({ allowPositionals: true, options: { label: { type: "string" }, "exit-code": { type: "string" } } });
  const [file, known] = positionals;
  if (!file || !known || positionals.length !== 2) {
    console.error("Usage: bun scripts/windows-known-failures.ts <report-directory|junit.xml> <known.json> [--label cli] [--exit-code code]");
    process.exit(1);
  }
  const label = values.label ?? file;
  try {
    const list = JSON.parse(readFileSync(known, "utf8"));
    const summary = statSync(file).isDirectory() ? checkDirectory(file, list) : checkFailures(readFileSync(file, "utf8"), list, values["exit-code"]);
    console.log(`${label}: ${summary}`);
  } catch (error) {
    console.error(`${label}: ${error instanceof Error ? error.message : error}`);
    process.exit(1);
  }
}
