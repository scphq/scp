import { expect, test } from "bun:test";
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
