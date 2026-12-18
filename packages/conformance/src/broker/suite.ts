import { afterAll, afterEach, beforeAll, beforeEach, test as bunTest, describe, expect, setDefaultTimeout } from "bun:test";
import { mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { REGISTRY_FILE } from "../../../cli/src/route";
import { ensureBuilt } from "../../../cli/src/testing/fixtures";
import { brokerReferenceWakers, swarmBinary } from "../environment";
import { command } from "../targets";
import { type BrokerFiles, BrokerTarget, brokerTargetEnabled, brokerTargetNames, nativeBrokerTarget } from "./target";
import { BrokerWire, type Hello, resetViolations, violations } from "./wire";

export type Claim = { handle: string; harness?: string; [key: string]: unknown };

/** one running broker for a test, with helpers that only speak the socket protocol */
export class BrokerFixture {
  private wires: BrokerWire[] = [];
  constructor(readonly target: BrokerTarget) {}
  async wire() {
    const wire = await BrokerWire.connect(this.target.socket);
    this.wires.push(wire);
    return wire;
  }
  /** a session connection claiming `handle` */
  async agent(handle: string, harness = "claude-code", extra: Record<string, unknown> = {}, claim: Record<string, unknown> = {}) {
    const wire = await this.wire();
    const hello = await wire.hello({ claim: { handle, harness, ...claim }, ...extra });
    return Object.assign(wire, { hello, id: hello.endpoint!.id, address: hello.endpoint!.address });
  }
  /** the human, at a terminal unless `tty` is false */
  async human(tty = true) {
    const wire = await this.wire();
    const hello = await wire.hello({ human: true, tty });
    return Object.assign(wire, { hello });
  }
  async observer(extra: Record<string, unknown> = {}) {
    const wire = await this.wire();
    const hello = await wire.hello({ observe: true, ...extra });
    return Object.assign(wire, { hello });
  }
  /** a transient hook connection; it closes after `hello` resolves unless kept */
  async hook(claim: Claim, extra: Record<string, unknown> = {}) {
    const wire = await this.wire();
    const hello = await wire.hello<Hello>({ transient: true, claim: { harness: "claude-code", ...claim }, ...extra });
    return Object.assign(wire, { hello });
  }
  async restart() {
    await this.closeWires();
    await this.target.restart();
  }
  async closeWires() {
    for (const wire of this.wires.splice(0)) await wire.close();
  }
}

export type Start = (files?: BrokerFiles) => Promise<BrokerFixture>;

/** suites the native engine does not implement yet; they are registered as pending on its targets */
export const rustPending = new Set<string>([]);

/** single tests the native engine does not implement yet, as `<suite title> > <test name>`; they are todo on its targets */
export const rustPendingTests = new Set<string>([]);

let registering: { title: string; name: string } | undefined;

/** bun's `test`, registered as todo on the native engine's targets when {@link rustPendingTests} lists it */
export const test = Object.assign((name: string, fn: () => undefined | Promise<unknown>, timeout?: number) => {
  if (registering && nativeBrokerTarget(registering.name) && rustPendingTests.has(`${registering.title} > ${name}`)) return bunTest.todo(name);
  return bunTest(name, fn, timeout);
}, bunTest) as typeof bunTest;

// Multiple suites in one file share the CLI's registry across broker starts.
let swarmDir: string | undefined;

async function prepareSwarm() {
  if (swarmDir) return;
  const bin = resolve(swarmBinary!);
  const registry = await command([bin, "__verbs", "--json"], process.env, 60_000);
  swarmDir = mkdtempSync(join(tmpdir(), "scp-swarm-"));
  symlinkSync(bin, join(swarmDir, "swarm"));
  writeFileSync(join(swarmDir, REGISTRY_FILE), registry);
}

/**
 * registers `body` once per broker target; each test calls `start` for a fresh broker. A disabled target is skipped by name.
 * After every test the fixture fails it when any frame either way broke the wire schemas.
 */
export function brokerSuite(title: string, body: (start: Start) => void, options: { referenceWakers?: boolean } = {}) {
  setDefaultTimeout(30_000);
  for (const name of brokerTargetNames) {
    const skipped = !brokerTargetEnabled(name) || (options.referenceWakers === true && nativeBrokerTarget(name) && !brokerReferenceWakers);
    if (nativeBrokerTarget(name) && rustPending.has(title)) {
      describe.todo(`${title} [${name}]`, () => {});
      continue;
    }
    if (name === "ts-native" && !skipped) {
      afterAll(() => {
        if (swarmDir) rmSync(swarmDir, { recursive: true, force: true });
        swarmDir = undefined;
      });
    }
    describe.skipIf(skipped)(`${title} [${name}]`, () => {
      const fixtures: BrokerFixture[] = [];
      beforeAll(async () => {
        ensureBuilt();
        if (name === "ts-native") await prepareSwarm();
      }, 180_000);
      beforeEach(resetViolations);
      afterEach(async () => {
        for (const fixture of fixtures.splice(0)) {
          await fixture.closeWires();
          await fixture.target.dispose();
        }
        expect(violations.splice(0)).toEqual([]);
      });
      registering = { title, name };
      body(async (files) => {
        const target = new BrokerTarget(name, files);
        if (name === "ts-native") target.env.SCP_SWARM_BIN = join(swarmDir!, "swarm");
        const fixture = new BrokerFixture(target);
        fixtures.push(fixture);
        await target.start();
        return fixture;
      });
      registering = undefined;
    });
  }
}
