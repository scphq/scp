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
const known = { groups: [{ cause: "local transport", reason: "Requires a local socket.", tests: [`${other} > connect`] }] };

let dir: string;
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "windows-tests-"));
  mkdirSync(join(dir, "src"));
  writeFileSync(join(dir, "files.json"), JSON.stringify([slow, other]));
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

function result(file: string, status: string, body?: string) {
  writeFileSync(join(dir, `${file}.status`), status);
  if (body) writeFileSync(join(dir, `${file}.xml`), `<testsuite name="${file}"><testcase name="connect">${body}</testcase></testsuite>`);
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
