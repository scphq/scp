import { expect, test } from "bun:test";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { waitFor } from "../targets";
import { BrokerFixture } from "./suite";
import { BrokerTarget, socketPath } from "./target";

class DeafTarget extends BrokerTarget {
  constructor(private readonly extra: string[] = []) {
    super("ts");
  }
  override command() {
    return [process.execPath, "--no-env-file", join(import.meta.dir, "deaf-engine.ts"), ...super.command().slice(-5), ...this.extra];
  }
}

test("socket discovery keeps paths of at most 100 bytes in the relay directory", () => {
  const dir = `/${"a".repeat(88)}`;
  expect(Buffer.byteLength(`${dir}/relay.sock`)).toBe(100);
  expect(socketPath(dir)).toBe(`${dir}/relay.sock`);
});

test("socket discovery hashes paths over 100 bytes, counting UTF-8 bytes", () => {
  expect(socketPath(`/${"a".repeat(89)}`)).toBe(`/tmp/scp-${process.getuid!()}-215c7631b57b/relay.sock`);
  expect(socketPath(`/${"é".repeat(45)}`)).toBe(`/tmp/scp-${process.getuid!()}-11e4519eb572/relay.sock`);
});

test("stopping a broker that ignores SIGTERM fails, though the kill closes its connections as a clean stop would", async () => {
  const target = new DeafTarget();
  try {
    await target.start();
    const broker = new BrokerFixture(target);
    const watcher = await broker.observer();
    await watcher.request("watch");
    const a = await broker.agent("a");
    const waiting = a.request("inbox", { wait_s: 3 }).catch((error: unknown) => error);
    await expect(target.stop(500)).rejects.toThrow("the ts broker did not exit on SIGTERM: it ended on SIGKILL");
    expect(await waiting).toBeInstanceOf(Error);
    await waitFor(() => a.closed && watcher.closed, "the killed broker's connections to close");
  } finally {
    await target.dispose();
  }
}, 30_000);

test("the kill leaves a process alone that the broker lock names but the engine did not start", async () => {
  const target = new DeafTarget();
  const bystander = Bun.spawn(["sleep", "30"]);
  try {
    await target.start();
    writeFileSync(join(target.dir, "broker.lock"), `${bystander.pid}:0`);
    await target.stop(100).catch(() => {});
    await Bun.sleep(200);
    expect(bystander.signalCode).toBeNull();
    expect(bystander.exitCode).toBeNull();
  } finally {
    bystander.kill("SIGKILL");
    await target.dispose();
  }
}, 30_000);

test("the kill ends the engine when the process the lock names cannot be looked up", async () => {
  const target = new DeafTarget();
  const bystander = Bun.spawn(["sleep", "30"]);
  const path = process.env.PATH;
  try {
    await target.start();
    writeFileSync(join(target.dir, "broker.lock"), `${bystander.pid}:0`);
    process.env.PATH = target.dir;
    const began = Date.now();
    await target.stop(100).catch(() => {});
    expect(Date.now() - began).toBeLessThan(1000);
    expect(target.running).toBe(false);
  } finally {
    process.env.PATH = path;
    bystander.kill("SIGKILL");
    await target.dispose();
  }
}, 30_000);

test("stopping a broker that exits on SIGTERM with a failure code fails", async () => {
  const target = new DeafTarget(["--exit", "143"]);
  try {
    await target.start();
    const [first, second] = [target.stop(), target.stop()];
    await expect(first).rejects.toThrow("the ts broker exited with code 143");
    await expect(second).rejects.toThrow("the ts broker exited with code 143");
  } finally {
    await target.dispose();
  }
}, 30_000);
