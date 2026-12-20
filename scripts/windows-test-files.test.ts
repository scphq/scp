import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkDirectory } from "./windows-known-failures";
import { runFiles } from "./windows-test-files";

const empty = { groups: [] };
const slow = "src/blocked.test.ts";
const other = "src/tool.test.ts";
const timeout = { groups: [{ cause: "timeout", reason: "The file hangs.", tests: [slow] }] };
const loadError = { groups: [{ cause: "paths and modes", reason: "The temporary directory is missing.", tests: [slow] }] };
const known = { groups: [{ cause: "local transport", reason: "Requires a local socket.", tests: [`${other} > connect`] }] };
const unstable = [{ reason: "Intermittent connection failure.", tests: [`${other} > connect`] }];

let dir: string;
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "windows-tests-"));
  mkdirSync(join(dir, "src"));
  writeFileSync(join(dir, "files.json"), JSON.stringify([slow, other]));
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

function result(file: string, status: string, body?: string) {
  writeFileSync(join(dir, `${file}.status`), status);
  if (body !== undefined) writeFileSync(join(dir, `${file}.xml`), `<testsuite name="${file}"><testcase name="connect">${body}</testcase></testsuite>`);
}

test("the file deadline stops a blocked process and the same worker runs the next file", async () => {
  const out = join(dir, "results");
  mkdirSync(join(dir, "src/nested"));
  const next = "src/nested/pass.test.ts";
  writeFileSync(join(dir, slow), 'import { test } from "bun:test"; test("blocked", () => Bun.sleepSync(10000))');
  writeFileSync(join(dir, next), 'import { test } from "bun:test"; test("pass", () => console.log("done"))');
  await runFiles(dir, out, (file) => (file === slow ? 100 : 5000), 1);
  expect(readFileSync(join(out, `${slow}.status`), "utf8")).toBe("timeout");
  expect(readFileSync(join(out, `${next}.status`), "utf8")).toBe("0");
  expect(readFileSync(join(out, `${next}.log`), "utf8")).toContain("done");
  expect(() => checkDirectory(out, empty)).toThrow(`new timeout: ${slow}`);
  expect(checkDirectory(out, timeout)).toContain("timeout: 1");
}, 10_000);

test("a known timeout counts separately from the other file's failures", () => {
  result(slow, "timeout");
  result(other, "1", "<failure/>");
  const summary = checkDirectory(dir, { groups: [...timeout.groups, ...known.groups] });
  expect(summary).toContain("timeout: 1");
  expect(summary).toContain("local transport: 1");
  expect(() => checkDirectory(dir, timeout)).toThrow(`new failure: ${other} > connect`);
});

test("unstable entries count once per failed ID and never become stale", () => {
  result(slow, "0", "");
  const list = { groups: [], unstable };
  result(other, "1", "<failure/>");
  expect(checkDirectory(dir, list)).toContain("unstable: 1 of 1 failed");
  const repeated = '<testcase name="connect"><failure/></testcase><testcase name="connect"><error/></testcase>';
  writeFileSync(join(dir, `${other}.xml`), `<testsuite name="${other}">${repeated}</testsuite>`);
  expect(checkDirectory(dir, list)).toContain("unstable: 1 of 1 failed");
  result(other, "0", "");
  expect(checkDirectory(dir, list)).toContain("unstable: 0 of 1 failed");
  result(other, "0", "<skipped/>");
  expect(checkDirectory(dir, list)).toContain("unstable: 0 of 1 failed");
  result(slow, "1", "<failure/>");
  expect(() => checkDirectory(dir, list)).toThrow(`new failure: ${slow} > connect`);
});

test("an unstable ID cannot also be a required failure", () => {
  result(slow, "0", "");
  result(other, "1", "<failure/>");
  expect(() => checkDirectory(dir, { ...known, unstable })).toThrow(`duplicate entry: ${other} > connect`);
});

test.each(["timeout", "1"])("an unstable file can exit with %s or finish normally without covering individual failures", (status) => {
  const list = { groups: [], unstable: [{ reason: "Sometimes fails before reporting.", tests: [slow] }] };
  result(other, "0", "");
  result(slow, status);
  expect(checkDirectory(dir, list)).toContain("unstable: 1 of 1 failed");
  result(slow, "0", "");
  expect(checkDirectory(dir, list)).toContain("unstable: 0 of 1 failed");
  result(slow, "1", "<failure/>");
  expect(() => checkDirectory(dir, list)).toThrow(`new failure: ${slow} > connect`);
});

test.each(["1", "2", "-1"])("a file exiting %s without JUnit must be listed as a load error", (status) => {
  result(slow, status);
  result(other, "0", "");
  expect(checkDirectory(dir, loadError)).toContain("paths and modes: 1");
  expect(() => checkDirectory(dir, empty)).toThrow(`new load error: ${slow}`);
});

test("a load error becomes stale when the file reports test cases", () => {
  result(slow, "0", "");
  result(other, "0", "<skipped/>");
  expect(() => checkDirectory(dir, loadError)).toThrow(`stale entry: ${slow}`);
  result(slow, "1", "<failure/>");
  expect(() => checkDirectory(dir, loadError)).toThrow(`new failure: ${slow} > connect`);
  expect(() => checkDirectory(dir, loadError)).toThrow(`stale entry: ${slow}`);
});

test("file entries distinguish a timeout from a load error", () => {
  result(other, "0", "");
  result(slow, "timeout");
  expect(() => checkDirectory(dir, loadError)).toThrow(`new timeout: ${slow}`);
  result(slow, "1");
  expect(() => checkDirectory(dir, timeout)).toThrow(`new load error: ${slow}`);
});

test("a load error cannot cover a runner error, a missing status or an empty report", () => {
  result(other, "0", "");
  expect(() => checkDirectory(dir, loadError)).toThrow("exit code (missing)");
  result(slow, "0");
  expect(() => checkDirectory(dir, loadError)).toThrow("missing or empty JUnit report");
  result(slow, "runner error");
  expect(() => checkDirectory(dir, loadError)).toThrow("unexpected bun test exit code runner error");
  result(slow, "1");
  writeFileSync(join(dir, `${slow}.xml`), "");
  expect(() => checkDirectory(dir, loadError)).toThrow("missing or empty JUnit report");
});

test("the checker matches both files before checking for stale entries", () => {
  result(slow, "1", "<error/>");
  result(other, "1", "<failure/>");
  const groups = [{ cause: "local transport", reason: "Requires a local socket.", tests: [`${slow} > connect`, `${other} > connect`] }];
  expect(checkDirectory(dir, { groups })).toContain("local transport: 2");
  expect(() => checkDirectory(dir, known)).toThrow(`new failure: ${slow} > connect`);
});

test("exit codes are checked per file and skipped cases count across the set", () => {
  result(slow, "0", "<skipped/>");
  result(other, "1", "<failure/>");
  expect(checkDirectory(dir, known)).toContain("2 cases, 1 skipped");
  result(slow, "1", "<skipped/>");
  expect(() => checkDirectory(dir, known)).toThrow(`${slow}: unexpected bun test exit code 1`);
});

test("a finished file makes its timeout stale and timeouts cannot cover individual tests", () => {
  result(slow, "0", "<skipped/>");
  result(other, "1", "<failure/>");
  expect(() => checkDirectory(dir, timeout)).toThrow(`stale entry: ${slow}`);
  const groups = [{ cause: "timeout", reason: "Waits forever.", tests: [`${other} > connect`] }];
  expect(() => checkDirectory(dir, { groups })).toThrow("invalid test ID");
});

test("a timeout and a skipped case leave nothing executed", () => {
  result(slow, "timeout");
  result(other, "0", "<skipped/>");
  expect(() => checkDirectory(dir, timeout)).toThrow("no tests executed");
});

test("a partial run fails even if the completed files match the list", () => {
  result(other, "1", "<failure/>");
  expect(() => checkDirectory(dir, known)).toThrow("exit code (missing)");
  result(slow, "0");
  expect(() => checkDirectory(dir, known)).toThrow(`${slow}: missing or empty JUnit report`);
  writeFileSync(join(dir, `${slow}.xml`), "<testsuites/>");
  expect(() => checkDirectory(dir, known)).toThrow("zero test cases");
});
