import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { spawnSync } from "node:child_process";
import { basename, dirname, join, resolve } from "node:path";
import { createHash } from "node:crypto";
import type { Subprocess } from "bun";
import { brokerBinary, brokerNode, brokerReferenceTargets, selectedBrokerTargets, swarmBinary } from "../environment";
import { waitFor } from "../targets";
import { BrokerWire } from "./wire";

/** SPEC Appendix E.1 socket discovery, including the Unix path limit. */
export function socketPath(dir: string): string {
  const inside = join(dir, "relay.sock");
  if (Buffer.byteLength(inside) <= 100) return inside;
  const hash = createHash("sha256").update(dir).digest("hex").slice(0, 12);
  return join("/tmp", `scp-${process.getuid!()}-${hash}`, "relay.sock");
}

export const cli = join(import.meta.dir, "../../../cli/dist/cli.js");

/**
 * `ts` runs the built CLI's foreground broker under Bun, `ts-node` under Node, `rust` the engine named by SCP_BROKER_BIN,
 * `rust-turso` the same engine on its experimental Turso store, and `ts-native` the built CLI's foreground broker with
 * SCP_NATIVE unset, the default, which runs the native swarm named by SCP_SWARM_BIN. `ts` and `ts-node` set SCP_NATIVE=0.
 * `rust` and `rust-turso` get the built CLI as SCP_CLI_ARGV, as the CLI hands it to a native broker it starts, for their built-in
 * wakers and side chat launcher. `rust-turso` runs only when SCP_BROKER_TARGETS names it.
 * SCP_BROKER_REFERENCE_TARGETS registers skipped suites for JUnit parity checks.
 */
export const brokerTargetNames = ["ts", "ts-node", "rust", "rust-turso", "ts-native"].filter(
  (name) => brokerReferenceTargets?.includes(name) || (selectedBrokerTargets ? selectedBrokerTargets.includes(name) : name !== "rust-turso"),
);
export const brokerTargetEnabled = (name: string) => {
  if (brokerReferenceTargets?.includes(name)) return false;
  return name === "ts" ? true : name === "ts-node" ? !!brokerNode : name === "ts-native" ? !!swarmBinary : !!brokerBinary;
};
/** the targets whose broker is the native engine */
export const nativeBrokerTarget = (name: string) => name === "rust" || name === "rust-turso" || name === "ts-native";

export type BrokerFiles = {
  limits?: Record<string, number | null>;
  /** written to the policy path the broker is started with */
  policy?: unknown;
  /** written relative to the isolated home */
  files?: Record<string, string>;
  /** set in the broker's environment, which the processes it starts inherit */
  env?: Record<string, string>;
};

/** how long a broker gets to exit after SIGTERM before the fixture kills it: twice what `daemon stop` waits */
const STOP_WAIT_MS = 10_000;
const STDERR_WAIT_MS = 5_000;
const STDERR_TIMEOUT = `stderr did not close within ${STDERR_WAIT_MS} ms after exit`;

async function readStderr(stream: ReadableStream<Uint8Array>, exited: Subprocess["exited"]) {
  const reader = stream.getReader();
  const decoder = new TextDecoder();
  let text = "";
  const drained = (async () => {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return true;
      text += decoder.decode(value, { stream: true });
    }
  })();
  await exited;
  const timeout = Promise.withResolvers<boolean>();
  const timer = setTimeout(() => timeout.resolve(false), STDERR_WAIT_MS);
  const closed = await Promise.race([drained, timeout.promise]).finally(() => clearTimeout(timer));
  if (!closed) void reader.cancel().catch(() => {});
  return { text: text + decoder.decode(), closed };
}

/**
 * one broker engine over a fresh relay directory and home. The engine contract: `<engine> daemon --idle <s> --policy <file>`
 * in the foreground, the relay directory from SCP_DIR, serving the socket of Appendix E.1 until SIGTERM.
 */
export class BrokerTarget {
  readonly home = mkdtempSync(join(tmpdir(), "scp-bc-"));
  readonly dir = join(this.home, "state", "scp");
  readonly socket = socketPath(this.dir);
  readonly policyPath = join(this.home, "config", "scp", "policy.json");
  readonly env: Record<string, string | undefined>;
  private child: Subprocess | undefined;
  private stopping: Promise<void> | undefined;
  private stderr = Promise.resolve({ text: "", closed: true });
  constructor(
    readonly name: string,
    files: BrokerFiles = {},
  ) {
    this.env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("SCP_")));
    Object.assign(this.env, {
      HOME: this.home,
      XDG_CONFIG_HOME: join(this.home, "config"),
      XDG_STATE_HOME: join(this.home, "state"),
      XDG_DATA_HOME: join(this.home, "data"),
      SCP_DIR: this.dir,
      SCP_HARNESS_DETECT: "0",
      CODEX_HOME: join(this.home, "codex"),
      CLAUDE_CONFIG_DIR: join(this.home, "claude"),
      GEMINI_CLI_HOME: this.home,
    });
    if (name === "ts-native") this.env.SCP_SWARM_BIN = resolve(swarmBinary!);
    else this.env.SCP_NATIVE = "0";
    if (name === "rust" || name === "rust-turso") this.env.SCP_CLI_ARGV = JSON.stringify([process.execPath, "--no-env-file", cli]);
    if (name === "rust-turso") this.env.SCP_STORE = "turso";
    if (files.limits !== undefined) this.env.SCP_LIMITS = JSON.stringify(files.limits);
    if (files.env) Object.assign(this.env, files.env);
    if (files.policy !== undefined) this.write(this.policyPath, typeof files.policy === "string" ? files.policy : JSON.stringify(files.policy));
    for (const [path, text] of Object.entries(files.files ?? {})) this.write(join(this.home, path), text);
  }
  private write(path: string, text: string) {
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, text);
  }
  writePolicy(policy: unknown) {
    this.write(this.policyPath, typeof policy === "string" ? policy : JSON.stringify(policy));
  }
  command(): string[] {
    const args = ["daemon", "--idle", "600", "--policy", this.policyPath];
    if (this.name === "rust" || this.name === "rust-turso") return [resolve(brokerBinary!), ...args];
    if (this.name === "ts-node") return [brokerNode === "1" ? "node" : brokerNode!, cli, ...args];
    return [process.execPath, "--no-env-file", cli, ...args];
  }
  async start(): Promise<void> {
    const started = performance.now();
    const child = Bun.spawn(this.command(), { env: this.env, stdin: "ignore", stdout: "ignore", stderr: "pipe" });
    this.child = child;
    const stderr = readStderr(child.stderr, child.exited);
    this.stderr = stderr;
    const failed = async (reason: string): Promise<never> => {
      await this.stop(0).catch(() => {});
      const { text, closed } = await stderr;
      const note = closed ? "" : `\n${STDERR_TIMEOUT}`;
      throw new Error(`${reason}, stderr: ${text}${note}`);
    };
    await waitFor(
      async () => {
        if (!this.running) return true;
        if (!existsSync(this.socket)) return false;
        try {
          const wire = await BrokerWire.connect(this.socket);
          await wire.close();
          return true;
        } catch {
          return false;
        }
      },
      `${this.name} broker socket`,
      20_000,
    ).catch((error: Error) => {
      const elapsed = Math.round(performance.now() - started);
      const state = this.running ? "still running" : `exited (${child.exitCode ?? child.signalCode})`;
      return failed(`${error.message} after ${elapsed} ms (pid ${child.pid}, ${state})`);
    });
    if (!this.running) return failed(`${this.name} broker exited (${child.exitCode ?? child.signalCode})`);
    if (this.name === "ts-native" && !nativeProcess(Number(readFileSync(join(this.dir, "broker.lock"), "utf8").split(":")[0])))
      return failed("ts-native ran the TypeScript broker");
  }
  get pid() {
    return this.child?.pid;
  }
  get running() {
    return !!this.child && this.child.exitCode === null && this.child.signalCode === null;
  }
  /**
   * SIGTERM and wait for the broker to exit by itself with code 0; the relay directory stays. A broker still running after `waitMs`
   * is killed, with the process its lock names when that is the engine's child, and that, a signal ending it or any other exit
   * code is an error. Concurrent calls share one stop.
   */
  stop(waitMs = STOP_WAIT_MS): Promise<void> {
    const child = this.child;
    if (!child) return Promise.resolve();
    this.stopping ??= (async () => {
      if (child.exitCode === null && child.signalCode === null) child.kill("SIGTERM");
      const timer = setTimeout(() => {
        let started: number | undefined;
        try {
          const pid = lockPid(this.dir);
          if (pid !== undefined && pid !== child.pid && parentOf(pid) === child.pid) started = pid;
        } finally {
          child.kill("SIGKILL");
        }
        if (started !== undefined) signal(started, "SIGKILL");
      }, waitMs);
      const code = await child.exited.finally(() => clearTimeout(timer));
      const { text, closed } = await this.stderr;
      this.child = undefined;
      this.stopping = undefined;
      if (!closed) {
        const status = child.signalCode ? `signal ${child.signalCode}` : `exit code ${code}`;
        throw new Error(`the ${this.name} broker's ${STDERR_TIMEOUT} (pid ${child.pid}, ${status}, a process still holds it): ${text.slice(-2000)}`);
      }
      if (child.signalCode) throw new Error(`the ${this.name} broker did not exit on SIGTERM: it ended on ${child.signalCode}`);
      if (code !== 0) throw new Error(`the ${this.name} broker exited with code ${code}: ${text.slice(-2000)}`);
    })();
    return this.stopping;
  }
  async restart() {
    await this.stop();
    await this.start();
  }
  async dispose() {
    try {
      await this.stop();
    } finally {
      rmSync(this.home, { recursive: true, force: true });
      if (!this.socket.startsWith(this.home)) rmSync(dirname(this.socket), { recursive: true, force: true });
    }
  }
}

/** the pid a relay directory's broker lock names */
function lockPid(dir: string): number | undefined {
  try {
    const pid = Number(readFileSync(join(dir, "broker.lock"), "utf8").split(":")[0]);
    return Number.isInteger(pid) && pid > 0 ? pid : undefined;
  } catch {
    return undefined;
  }
}

function parentOf(pid: number): number | undefined {
  const result = spawnSync("ps", ["-p", String(pid), "-o", "ppid="], { encoding: "utf8", timeout: 2000 });
  const parent = Number((result.stdout ?? "").trim());
  return result.status === 0 && Number.isInteger(parent) && parent > 0 ? parent : undefined;
}

function signal(pid: number, name: NodeJS.Signals) {
  try {
    process.kill(pid, name);
  } catch {}
}

/** whether `pid` runs a native swarm: the CLI's child under the native broker, or the CLI process itself once it handed over by execve */
function nativeProcess(pid: number): boolean {
  const result = spawnSync("ps", ["-p", String(pid), "-o", "comm="], { encoding: "utf8" });
  return basename(result.stdout.trim()) === "swarm";
}
