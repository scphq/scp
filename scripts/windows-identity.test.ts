import { describe, expect, test } from "bun:test";
import { join } from "node:path";
import { identityProblems } from "./windows-identity";

const ordinary = { integrity: 8192, elevated: false, administrator: false };
const runner = { account: "runner", sid: "S-1-5-21-1", integrity: 12288, elevated: true, administrator: true, temp: "runner-temp" };
const a = { ...ordinary, account: "scp-a", sid: "S-1-5-21-2", temp: "a-temp" };
const b = { ...ordinary, account: "scp-b", sid: "S-1-5-21-3", temp: "b-temp" };
const good = { runner, a, b };
const elevatedA = { ...good, a: { ...a, elevated: true } };

describe("Windows identities", () => {
  test("accepts two ordinary accounts and an elevated runner", () => {
    expect(identityProblems(good)).toEqual([]);
  });

  test.each(["a", "b"] as const)("rejects an elevated %s", (role) => {
    expect(identityProblems({ ...good, [role]: { ...good[role], elevated: true } })).toContain(`${role}: elevated`);
  });

  test.each([12288, 4096])("rejects integrity %i", (integrity) => {
    expect(identityProblems({ ...good, a: { ...a, integrity } })).toContain("a: expected medium integrity (8192)");
  });

  test("rejects an administrator even at medium integrity", () => {
    expect(identityProblems({ ...good, b: { ...b, administrator: true } })).toContain("b: administrator");
  });

  test.each([b.sid, runner.sid])("rejects a sharing SID %s", (sid) => {
    expect(identityProblems({ ...good, a: { ...a, sid } }).join()).toContain("duplicate SID");
  });

  test.each(Object.keys(a))("rejects a missing or mistyped %s", (field) => {
    const incomplete: Record<string, unknown> = { ...a };
    delete incomplete[field];
    expect(identityProblems({ ...good, a: incomplete })).toHaveLength(1);
    expect(identityProblems({ ...good, runner: { ...runner, [field]: null } })).toHaveLength(1);
  });

  test("requires an elevated runner", () => {
    expect(identityProblems({ ...good, runner: { ...runner, elevated: false } })).toContain("runner: not elevated");
  });

  function check(input: string) {
    return Bun.spawnSync([process.execPath, join(import.meta.dir, "windows-identity.ts")], { stdin: Buffer.from(input) });
  }

  test("reports all identities on success", () => {
    const { exitCode, stdout } = check(JSON.stringify(good));
    expect(exitCode).toBe(0);
    expect(stdout.toString().trim().split("\n")).toHaveLength(3);
    expect(stdout.toString()).toContain("medium (8192), elevated no, administrator no");
  });

  test("exits with an error for an elevated a", () => {
    const { exitCode, stderr } = check(JSON.stringify(elevatedA));
    expect(exitCode).toBe(1);
    expect(stderr.toString()).toContain("a: elevated");
  });

  test("fails on empty input", () => {
    expect(check("").exitCode).not.toBe(0);
  });
});
