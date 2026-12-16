import { readFileSync } from "node:fs";
import { parseArgs } from "node:util";

type Test = { "@file": string; "@classname"?: string; "@name": string; skipped?: unknown };
type Suite = { testcase?: Test | Test[]; testsuite?: Suite | Suite[] };
type Identity = { file: string; describe: string; name: string };
type Rule = Identity & { kind: "exclude" | "only" | "allow" | "skip"; engines: string[]; reason: string };
type Options = { engines: string[]; reference?: string; parity?: string; rules?: Rule[]; namedSkips?: boolean; ruleFiles?: string };

function* cases(suite: Suite): Generator<Test> {
  for (const test of [suite.testcase ?? []].flat()) yield test;
  for (const child of [suite.testsuite ?? []].flat()) yield* cases(child);
}

const brokerTag = / \[(?:(?:broker|broker-provider):)?(ts|ts-node|ts-native|rust|rust-turso)\]$/;
const relayTag = /(^| > )(rust@)?(ts|rust-sqlite|rust-pg|docker|hosted)(?: |$)/;
const hostedReviewTag = " [hosted]";

function identify(test: Test) {
  const file = test["@file"];
  let describe = test["@classname"] ?? "";
  let name = test["@name"];
  let engine = "untagged";
  if (/^packages\/conformance\/src\/[^/]+\.test\.ts$/.test(file)) {
    // Preserve the broker qualifier on spawn grants so the two broker runs stay distinct.
    const tag = relayTag.exec(describe);
    if (tag) {
      engine = tag[3]!;
      describe = describe.replace(relayTag, "$1$2");
    }
  } else if (file === "packages/conformance/src/objectives/review-multi.test.ts" && describe.endsWith(hostedReviewTag)) {
    engine = "hosted";
    describe = describe.slice(0, -hostedReviewTag.length);
  } else {
    const tag = brokerTag.exec(describe) ?? brokerTag.exec(name);
    if (tag) {
      engine = tag[1]!;
      describe = describe.replace(brokerTag, "");
      name = name.replace(brokerTag, "");
    }
  }
  return { file, describe, name, engine, skipped: "skipped" in test };
}

const key = ({ file, describe, name }: Identity) => JSON.stringify([file, describe, name]);
const label = ({ file, describe, name }: Identity, engine: string) => `${file} [${engine}] ${describe || "(root)"} > ${name}`;

export function checkCases(xml: string, { engines, reference, parity, rules = [], namedSkips, ruleFiles }: Options) {
  const root = Bun.XML.parse(xml) as Suite & { testsuites?: Suite };
  const tests = Array.from(cases(root.testsuites ?? root), identify);
  const errors: string[] = [];
  const count = tests.filter((t) => !t.skipped).length;
  if (!count) errors.push(tests[0] ? `zero executed cases, first skip: ${label(tests[0], tests[0].engine)}` : "zero executed cases");
  const scope = parity && new Bun.Glob(parity.endsWith("/") ? `${parity}**` : parity);
  const scoped = tests.filter((t) => scope && scope.match(t.file) && !(t.skipped && t.name === "(unnamed)"));
  const listed = new Map(scoped.filter((t) => t.engine === reference).map((t) => [key(t), t]));
  if (scope && !listed.size) errors.push(`no reference cases listed for ${reference} in ${parity}`);

  // Scope shared rules by the test selection so a missing file still produces stale entries.
  const selection = ruleFiles && new Bun.Glob(ruleFiles);
  for (const engine of [...engines, "untagged"]) {
    const matches = tests.filter((t) => t.engine === engine);
    if (engine !== "untagged" && !matches.length) errors.push(`no cases for engine ${engine}`);
    const skipped = new Map(matches.filter((t) => t.skipped).map((t) => [key(t), t]));
    const expected = new Map<string, Identity>(listed);
    const executed = new Map(scoped.filter((t) => t.engine === engine && !t.skipped).map((t) => [key(t), t]));
    for (const rule of rules) {
      if (!rule.engines.includes(engine) || (selection && !selection.match(rule.file))) continue;
      const id = key(rule);
      if (typeof rule.reason !== "string" || !rule.reason.trim()) errors.push(`missing reason: ${label(rule, engine)}`);
      if (rule.kind === "skip") {
        if (!skipped.delete(id)) errors.push(`stale entry: ${label(rule, engine)}`);
      } else if (rule.kind === "allow") {
        // An allowed prerequisite skip also excludes that placeholder from parity.
        if (!rule.name.startsWith("requires ") || !skipped.delete(id)) errors.push(`stale entry: ${label(rule, engine)}`);
        expected.delete(id);
      } else if (rule.kind === "only") {
        if (expected.has(id) || !executed.has(id)) errors.push(`stale entry: ${label(rule, engine)}`);
        expected.set(id, rule);
      } else if (rule.kind !== "exclude" || !expected.delete(id)) {
        errors.push(`stale entry: ${label(rule, engine)}`);
      }
    }
    for (const t of skipped.values()) if (namedSkips || t.name.startsWith("requires ")) errors.push(`unexpected skip: ${label(t, engine)}`);
    if (!scope || engine === "untagged") continue;
    for (const [id, t] of expected) if (!executed.has(id)) errors.push(`missing: ${label(t, engine)}`);
    for (const [id, t] of executed) if (!expected.has(id)) errors.push(`extra: ${label(t, engine)}`);
  }
  if (errors.length) throw new Error(errors.join("\n"));
  return count;
}

if (import.meta.main) {
  const { positionals, values } = parseArgs({
    allowPositionals: true,
    options: {
      engines: { type: "string" },
      reference: { type: "string" },
      parity: { type: "string" },
      rules: { type: "string" },
      "named-skips": { type: "boolean", default: false },
      "rule-files": { type: "string" },
    },
  });
  const [file] = positionals;
  if (!file || positionals.length !== 1 || (values.parity && (!values.engines || !values.reference))) {
    throw new Error(
      "Usage: bun scripts/conformance-cases.ts <junit.xml> [--engines a,b] [--reference a --parity glob] [--rules file] [--rule-files glob] [--named-skips]",
    );
  }
  try {
    const count = checkCases(readFileSync(file, "utf8"), {
      ...values,
      engines: values.engines?.split(",") ?? [],
      namedSkips: values["named-skips"],
      ...(values["rule-files"] && { ruleFiles: values["rule-files"] }),
      rules: values.rules ? JSON.parse(readFileSync(values.rules, "utf8")) : [],
    });
    console.log(`${file}: ${count} executed cases`);
  } catch (error) {
    console.error(`${file}: ${error instanceof Error ? error.message : error}`);
    const rules = values.rules ? `Record exceptions in ${values.rules}.` : "This step has no rules file.";
    console.error(`Hint: Run the case on every engine in this step. ${rules}
Use "exclude" for engines that omit a reference case, or "only" for engines that run a case absent from the reference.
Use "skip" for intentional skips with --named-skips, or "allow" for expected "requires ..." prerequisite skips.
Give each entry a reason and remove stale entries. See packages/conformance/README.md#checking-conformance-cases.`);
    process.exit(1);
  }
}
