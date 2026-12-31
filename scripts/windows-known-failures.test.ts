import { describe, expect, test } from "bun:test";
import { checkFailures } from "./windows-known-failures";

const report = (cases: string) => `<testsuites><testsuite name="src/run.test.ts">${cases}</testsuite></testsuites>`;
const group = (cause: string, ...tests: string[]) => ({ cause, reason: "Requires a local socket.", tests });
const empty = { groups: [] };
const known = { groups: [group("local transport", "src/run.test.ts > connect")] };
const failure = report('<testcase name="connect"><failure/></testcase>');

describe("Windows known failures", () => {
  test("accepts passes, skips and todos with an empty list", () => {
    const xml = report(`
      <testcase name="pass" classname=""/>
      <testcase name="skip"><skipped/></testcase>
      <testcase name="todo"><skipped message="TODO"/></testcase>`);
    expect(checkFailures(xml, empty, "0")).toContain("3 cases, 2 skipped");
  });

  test("rejects reports with only skips and todos", () => {
    const xml = report(`
      <testcase name="skip"><skipped/></testcase>
      <testcase name="todo"><skipped message="TODO"/></testcase>`);
    expect(() => checkFailures(xml, empty, "0")).toThrow("no tests executed");
  });

  test("matches nested Bun IDs and counts failures and errors by cause across suites", () => {
    const xml = `<?xml version="1.0"?>
      <testsuites>
        <testsuite name="src/run.test.ts">
          <testcase name="connect"><failure/></testcase>
          <testsuite name="outer">
            <testsuite name="inner">
              <testcase file="src\\run.test.ts" classname="inner &gt; outer" name="a &amp; b"><error/></testcase>
            </testsuite>
          </testsuite>
        </testsuite>
        <testsuite name="src/tool.test.ts"><testcase name="spawn"><failure message="missing"/></testcase></testsuite>
      </testsuites>`;
    const groups = [...known.groups, group("POSIX shell", "src/run.test.ts > inner > outer > a & b"), group("local transport", "src/tool.test.ts > spawn")];
    const summary = checkFailures(xml, { groups }, "1");
    expect(summary).toContain("local transport: 2");
    expect(summary).toContain("POSIX shell: 1");
  });

  test("reports all new failures and errors with just the first decoded line", () => {
    const xml = report(`
      <testcase name="open"><failure message="can&apos;t find &quot;a&quot;&#13;&#10;details"/></testcase>
      <testcase name="read"><error><![CDATA[bad <input>
details]]></error></testcase>
      <testcase name="close"><failure/></testcase>`);
    expect(() => checkFailures(xml, empty)).toThrow(`new failure: src/run.test.ts > open: can't find "a"
new failure: src/run.test.ts > read: bad <input>
new failure: src/run.test.ts > close: (no message)`);
  });

  test.each([
    '<testcase name="connect"/>',
    '<testcase name="connect"><skipped/></testcase>',
    '<testcase name="connect"><skipped message="TODO"/></testcase>',
    '<testcase name="other"/>',
  ])("rejects stale entries for %s", (result) => {
    expect(() => checkFailures(report(result), known)).toThrow("stale entry: src/run.test.ts > connect, remove it from the file");
  });

  test.each(["", "<testsuites/>", "<testsuite><testcase name='x'/></testsuites>", "<testsuite name='x'><testcase/></testsuite>"])(
    "rejects empty or malformed JUnit: %s",
    (xml) => {
      expect(() => checkFailures(xml, empty)).toThrow();
    },
  );

  test("rejects duplicate IDs across groups and unrecognized causes", () => {
    const duplicate = group("paths and modes", "src/run.test.ts > connect");
    expect(() => checkFailures(failure, { groups: [...known.groups, duplicate] })).toThrow("duplicate entry");
    expect(() => checkFailures(failure, { groups: [group("other", "src/run.test.ts > connect")] })).toThrow("unknown cause");
  });

  test("rejects an unexplained nonzero exit, a crash or a missing exit code", () => {
    expect(() => checkFailures(report('<testcase name="pass"/>'), empty, "1")).toThrow("unexpected bun test exit code 1");
    expect(() => checkFailures(failure, known, "2")).toThrow("unexpected bun test exit code 2");
    expect(() => checkFailures(failure, known, "")).toThrow("unexpected bun test exit code (missing)");
  });
});
