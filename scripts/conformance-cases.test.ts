import { expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkCases } from "./conformance-cases";

const parity = "packages/conformance/src/broker/";
const file = `${parity}wire.test.ts`;
const both = { engines: ["ts", "rust"], reference: "ts", parity };
const native = { ...both, engines: ["rust"] };
const rule = { file, describe: "wire", name: "send", engines: ["rust"], reason: "fixture" };

function entry(describe: string, name: string, skipped = false, path = file) {
  return `<testcase file="${path}" classname="${describe}" name="${name}" assertions="0">${skipped ? "<skipped/>" : ""}</testcase>`;
}

const report = (...tests: string[]) => `<testsuites><testsuite>${tests.join("")}</testsuite></testsuites>`;
const ts = entry("wire [ts]", "send");
const rust = entry("wire [rust]", "send");

test("empty and all-skipped runs fail, zero assertions still count", () => {
  const options = { engines: [] };
  expect(() => checkCases(report(), options)).toThrow("zero executed cases");
  expect(() => checkCases(report(entry("", "shutdown", true)), options)).toThrow("zero executed cases");
  expect(checkCases(report(entry("", "shutdown")), options)).toBe(1);
});

test("listed engines need cases with or without parity", () => {
  const xml = report(ts);
  expect(() => checkCases(xml, { engines: both.engines })).toThrow("no cases for engine rust");
  expect(() => checkCases(xml, both)).toThrow("no cases for engine rust");
});

test("requires skips need a live allow-list entry even outside parity", () => {
  const path = "packages/conformance/src/objectives/portable.test.ts";
  const name = "requires a binary";
  const skip = entry("wire [broker:rust]", name, true, path);
  const allow = { ...rule, file: path, name, kind: "allow" as const };
  expect(() => checkCases(report(ts, rust, skip), both)).toThrow(`${path} [rust] wire > ${name}`);
  expect(checkCases(report(ts, rust, skip), { ...both, rules: [allow] })).toBe(2);
  expect(() => checkCases(report(ts, rust), { ...both, rules: [allow] })).toThrow("stale entry");
  expect(() => checkCases(report(ts, rust, entry("", name, true)), both)).toThrow("[untagged]");
  expect(checkCases(report(ts, rust, entry("wire [ts-node]", name, true)), both)).toBe(2);
});

test("reference parity includes skipped cases and checks the running reference itself", () => {
  expect(() => checkCases(report(ts), both)).toThrow(`missing: ${file} [rust] wire > send`);
  expect(() => checkCases(report(entry("wire [ts]", "send", true), rust), both)).toThrow(`missing: ${file} [ts] wire > send`);
  expect(() => checkCases(report(rust), native)).toThrow("no reference cases");
  expect(() => checkCases(report(ts, rust, entry("other [rust]", "send")), both)).toThrow(`extra: ${file} [rust] other > send`);
});

test("exclusions and engine-only entries must account for the exact difference", () => {
  const exclude = { ...rule, kind: "exclude" as const };
  const only = { ...rule, kind: "only" as const, name: "receive" };
  const options = { ...both, rules: [exclude, only] };
  expect(checkCases(report(ts, entry("wire [rust]", "receive")), options)).toBe(2);
  expect(() => checkCases(report(ts, rust), { ...both, rules: [exclude] })).toThrow("extra");
  expect(() => checkCases(report(ts, rust), { ...both, rules: [only] })).toThrow("stale entry");
  expect(() => checkCases(report(ts, rust), { ...both, rules: [{ ...exclude, name: "gone" }] })).toThrow("stale entry");
  expect(checkCases(report(ts, rust), { ...both, rules: [{ ...exclude, engines: ["ts-node"] }] })).toBe(2);
});

test("clean multi-engine and skipped reference runs pass, ignoring skipped describe placeholders", () => {
  expect(checkCases(report(ts, rust), both)).toBe(2);
  const skipped = entry("wire [ts]", "(unnamed)", true) + entry("wire [ts]", "send", true);
  expect(checkCases(report(`<testsuite>${skipped}</testsuite>`, rust), native)).toBe(1);
  expect(() => checkCases(report(skipped, entry("", "unrelated")), native)).toThrow("[rust] wire > send");
});

test("relay tags are leading words, and Rust broker grants keep their own identity", () => {
  const path = "packages/conformance/src/grants.test.ts";
  const grant = (title: string) => entry(title, "R&amp;D", false, path);
  const options = { ...both, engines: ["ts", "rust-pg"], parity: "packages/conformance/src/*.test.ts" };
  const xml = report(grant("ts grants"), grant("rust-pg grants"), grant("other ts grants"), grant("rust@ts grants"));
  expect(() => checkCases(xml, options)).toThrow("[rust-pg] rust@grants > R&D");
  expect(checkCases(report(grant("ts grants"), grant("rust-pg grants"), grant("other ts grants")), options)).toBe(3);
});

const review = "packages/conformance/src/objectives/review-multi.test.ts";
const hosted = { engines: ["hosted"], namedSkips: true };
const skip = { ...rule, kind: "skip" as const, file: review, describe: "multi-principal review", engines: hosted.engines };
const reviewCase = (skipped: boolean) => entry("multi-principal review [hosted]", "send", skipped, review);

test("a hosted review skip matches its rule and requires a reason", () => {
  const xml = report(ts, reviewCase(true));
  expect(checkCases(xml, { ...hosted, rules: [skip] })).toBe(1);
  expect(() => checkCases(xml, { ...hosted, rules: [{ ...skip, reason: " " }] })).toThrow("missing reason");
});

test("missing and non-string rule reasons are reported as missing", () => {
  const xml = report(ts, reviewCase(true));
  for (const reason of [undefined, 42]) {
    const rules = JSON.parse(JSON.stringify([{ ...skip, reason }]));
    expect(() => checkCases(xml, { ...hosted, rules })).toThrow("missing reason");
  }
});

test("a skip rule goes stale when the case runs or its file disappears from a selected suite", () => {
  const options = { ...hosted, rules: [skip], ruleFiles: review };
  const stale = `stale entry: ${review} [hosted] multi-principal review > send`;
  expect(() => checkCases(report(reviewCase(false)), options)).toThrow(stale);
  expect(() => checkCases(report(ts), options)).toThrow(stale);

  const relay = { ...options, ruleFiles: "packages/conformance/src/*.test.ts" };
  const hostedWire = entry("hosted wire", "send", false, "packages/conformance/src/wire.test.ts");
  expect(checkCases(report(ts, hostedWire), relay)).toBe(2);
  expect(() => checkCases(report(ts), relay)).toThrow("no cases for engine hosted");
});

test("named skips report the exact unlisted case on checked engines", () => {
  const xml = report(ts, reviewCase(true));
  expect(() => checkCases(xml, hosted)).toThrow(`unexpected skip: ${review} [hosted] multi-principal review > send`);
  expect(checkCases(xml, { engines: ["ts"], namedSkips: true })).toBe(1);
});

test("ordinary skips need no rule by default", () => {
  expect(checkCases(report(ts, reviewCase(true)), { engines: hosted.engines })).toBe(1);
});

test("a named skip leaves parity expectations intact", () => {
  const xml = report(ts, entry("wire [rust]", "send", true));
  const options = { ...both, namedSkips: true, rules: [{ ...rule, kind: "skip" as const }] };
  expect(() => checkCases(xml, options)).toThrow(`missing: ${file} [rust] wire > send`);
});

function runChecker(xml: string, ...args: string[]) {
  const dir = mkdtempSync(join(tmpdir(), "scp-cases-"));
  try {
    writeFileSync(join(dir, "report.xml"), xml);
    writeFileSync(join(dir, "rules.json"), "[]");
    const cmd = [process.execPath, join(import.meta.dir, "conformance-cases.ts"), "report.xml", ...args];
    const { exitCode, stdout, stderr } = Bun.spawnSync(cmd, { cwd: dir });
    return { exitCode, stdout: stdout.toString(), stderr: stderr.toString() };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const flags = ["--engines", "ts,rust", "--reference", "ts", "--parity", parity, "--rules", "rules.json"];

test("the CLI prints one hint after all case errors and names the rules file", () => {
  const { exitCode, stderr } = runChecker(report(ts), ...flags);
  expect(exitCode).toBe(1);
  expect(stderr).toContain(`report.xml: no cases for engine rust\nmissing: ${file} [rust] wire > send\nHint:`);
  expect(stderr.match(/Hint:/g)).toHaveLength(1);
  expect(stderr).toContain("Record exceptions in rules.json");
  expect(stderr).toContain("packages/conformance/README.md#checking-conformance-cases");
});

test("the CLI reports when the failing step has no rules file", () => {
  const { exitCode, stderr } = runChecker(report());
  expect(exitCode).toBe(1);
  expect(stderr).toContain("This step has no rules file.");
});

test("the CLI prints only the count on success", () => {
  const { exitCode, stdout, stderr } = runChecker(report(ts, rust), ...flags);
  expect(exitCode).toBe(0);
  expect(stdout).toBe("report.xml: 2 executed cases\n");
  expect(stderr).toBe("");
});

test("the CLI omits the hint on usage errors", () => {
  const { exitCode, stderr } = runChecker(report(ts), "--parity", parity);
  expect(exitCode).toBe(1);
  expect(stderr).toContain("Usage:");
  expect(stderr).not.toContain("Hint:");
});
