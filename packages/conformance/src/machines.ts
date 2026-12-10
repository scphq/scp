import { expect } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import { RelayClient, socketPath } from "@scp-dev/broker";
import type { EndpointView, Envelope, SendResult } from "@scp-dev/core";
import type { Subprocess } from "bun";
import { ensureBuilt } from "../../cli/src/testing/fixtures";
import { brokerBinary, machineBrokers, machineProgram, mcpBinary, routeLog, swarmBinary } from "./environment";
import { command, type Target, terminate, waitFor } from "./targets";

export const cli = join(import.meta.dir, "../../cli/dist/cli.js");
/** the CLI routes its native verbs to SCP_SWARM_BIN, under Node so the hand-off is an execve */
const routed = machineProgram === "native" && swarmBinary !== undefined;
/** this release's CLI */
export const currentProgram: readonly string[] = routed ? ["node", cli] : [process.execPath, "--no-env-file", cli];
export { ensureBuilt };
let machinesMade = 0;
/** whether the next machine fixture runs the native broker, per SCP_MACHINE_BROKERS */
function nativeNext(): boolean {
  const index = machinesMade++;
  if (!brokerBinary) return false;
  return machineBrokers === "rust" || (machineBrokers === "mixed" && index % 2 === 0);
}

export class Machine {
  readonly native = nativeNext();
  readonly root = mkdtempSync(join(tmpdir(), "scp-conformance-machine-"));
  readonly env: Record<string, string | undefined>;
  private daemon?: Subprocess;
  private clients: RelayClient[] = [];
  private errors = "";
  constructor(
    readonly name: string,
    readonly target: Target,
    token: string,
    readonly program: readonly string[] = currentProgram,
    /** the CLI whose `daemon` runs this machine's broker, unless it runs the native one */
    readonly brokerProgram: readonly string[] = program,
  ) {
    this.env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("SCP_")));
    Object.assign(this.env, {
      HOME: this.root,
      XDG_CONFIG_HOME: join(this.root, "config"),
      XDG_STATE_HOME: join(this.root, "state"),
      XDG_DATA_HOME: join(this.root, "data"),
      SCP_DIR: join(this.root, "broker"),
      SCP_MACHINE: name,
      SCP_RUNNERS_FILE: join(this.root, "runners.json"),
      SCP_TOKEN: token,
      SCP_RELAY: target.url,
      SCP_HARNESS_DETECT: "0",
      SCP_MEMORY_FREE_PCT: "100",
      CODEX_HOME: join(this.root, "codex"),
      CLAUDE_CONFIG_DIR: join(this.root, "harness"),
      GEMINI_CLI_HOME: this.root,
      SCP_NATIVE: "0",
      ...(mcpBinary ? { SCP_NATIVE: "1", SCP_MCP_BIN: mcpBinary } : {}),
      ...(this.native && swarmBinary ? { SCP_NATIVE: "1", SCP_SWARM_BIN: swarmBinary } : {}),
      ...(routed ? { SCP_SWARM_BIN: swarmBinary, ...(routeLog ? { SCP_ROUTE_LOG: routeLog } : {}) } : {}),
    });
    if (routed) delete this.env.SCP_NATIVE;
    this.assertIsolated();
    mkdirSync(this.env.SCP_DIR!, { recursive: true });
    mkdirSync(join(this.env.XDG_CONFIG_HOME!, "scp"), { recursive: true });
  }
  assertIsolated() {
    for (const key of ["HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "SCP_DIR", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "GEMINI_CLI_HOME"]) {
      const value = this.env[key]!;
      expect(value.startsWith(`${tmpdir()}/`)).toBe(true);
      const path = relative(this.root, value);
      expect(path === "" || (!path.startsWith("..") && !path.startsWith("/"))).toBe(true);
    }
  }
  async run(args: string[], extra: Record<string, string> = {}, timeoutMs?: number) {
    this.assertIsolated();
    this.env.SCP_RELAY = this.target.url;
    return command([...this.program, ...args], { ...this.env, ...extra }, timeoutMs);
  }
  async json<T>(args: string[], extra: Record<string, string> = {}): Promise<T> {
    return JSON.parse(await this.run([args[0]!, "--json", ...args.slice(1)], extra)) as T;
  }
  /** the native broker binary this machine runs: the cutover `swarm` with SCP_SWARM_BIN (which CLI-started brokers then run too), else scp-broker */
  get nativeDaemon(): string[] {
    return swarmBinary ? [swarmBinary, "daemon"] : [brokerBinary!, "daemon"];
  }
  /** `linkMs` bounds the wait for the bridge to link, which for an account with many rows includes taking them all in */
  async start(options: { linked?: boolean; cloud?: boolean; linkMs?: number } = {}) {
    if (options.cloud !== false) await this.run(["cloud", "enable", "--machine", this.name]);
    const policy = join(this.env.XDG_CONFIG_HOME!, "scp/policy.json");
    const daemon = this.native ? [...this.nativeDaemon, "--idle", "600"] : [...this.brokerProgram, "daemon", "--idle", "10m"];
    const child = Bun.spawn([...daemon, "--policy", policy], {
      env: this.env,
      stdin: "ignore",
      stdout: "ignore",
      stderr: "pipe",
    });
    this.daemon = child;
    void new Response(child.stderr).text().then((text) => {
      this.errors = text;
    });
    await waitFor(() => {
      if (child.exitCode !== null) throw new Error(`broker exited: ${this.errors}`);
      return existsSync(socketPath(this.env.SCP_DIR!));
    }, `${this.name} broker socket`);
    if (options.linked !== false && options.cloud !== false) await this.linked(options.linkMs);
  }
  /** whether the broker this fixture started has exited */
  get exited(): boolean {
    return this.daemon?.exitCode !== null && this.daemon?.exitCode !== undefined;
  }
  /** the pid of the broker serving this machine's socket, whoever started it */
  async brokerPid(): Promise<number> {
    const client = await RelayClient.connect(socketPath(this.env.SCP_DIR!));
    try {
      return (await client.hello({ observe: true })).broker.pid;
    } finally {
      client.close();
    }
  }
  async linked(timeoutMs?: number) {
    await waitFor(async () => (await this.json<{ broker: { connected: boolean } }>(["cloud", "status"])).broker.connected, `${this.name} bridge`, timeoutMs);
  }
  async claim(handle: string) {
    await this.json(["whoami", "--as", handle]);
    const client = await RelayClient.connect(socketPath(this.env.SCP_DIR!));
    this.clients.push(client);
    await client.hello({ claim: { handle, harness: "cli", exact: true } });
    return client;
  }
  /** a child of `parent`'s endpoint, placed by a grant it mints, with no lists of its own */
  async child(parent: RelayClient, handle: string) {
    const { token } = await parent.grant({ name: handle });
    const client = await RelayClient.connect(socketPath(this.env.SCP_DIR!));
    this.clients.push(client);
    await client.hello({ claim: { handle, harness: "cli", grant: token } });
    return client;
  }
  async list(): Promise<EndpointView[]> {
    return (await this.json<{ endpoints: EndpointView[] }>(["list", "--all"])).endpoints;
  }
  async inbox(handle: string, keep = false): Promise<Envelope[]> {
    return (await this.json<{ messages: Envelope[] }>(["inbox", "--as", handle, ...(keep ? ["--keep"] : [])])).messages;
  }
  async send(handle: string, to: string, text: string) {
    return this.json<SendResult>(["send", to, text, "--as", handle]);
  }
  async stopBroker() {
    for (const client of this.clients.splice(0)) client.close();
    if (this.daemon) await terminate(this.daemon);
  }
  async stop() {
    try {
      await this.stopBroker();
      if (existsSync(socketPath(this.env.SCP_DIR!))) await this.run(["daemon", "stop"]);
    } finally {
      rmSync(this.root, { recursive: true, force: true });
    }
  }
}

/** a TCP relay to `url` that turns every connection away until it is opened, as a hub a machine cannot reach yet */
export function hubGate(url: string) {
  const hub = new URL(url);
  let open = false;
  type Side = { peer?: { write(data: Uint8Array): number; end(): void }; queued: Uint8Array[]; closed?: boolean };
  const server = Bun.listen<Side>({
    hostname: "127.0.0.1",
    port: 0,
    socket: {
      open(socket) {
        socket.data = { queued: [] };
        if (!open) return void socket.end();
        void Bun.connect({
          hostname: hub.hostname,
          port: Number(hub.port),
          socket: {
            open(peer) {
              if (socket.data.closed) return void peer.end();
              socket.data.peer = peer;
              for (const chunk of socket.data.queued.splice(0)) peer.write(chunk);
            },
            data(_peer, chunk) {
              socket.write(chunk);
            },
            close() {
              socket.end();
            },
            error() {
              socket.end();
            },
          },
        }).catch(() => socket.end());
      },
      data(socket, chunk) {
        if (socket.data.peer) socket.data.peer.write(chunk);
        else socket.data.queued.push(new Uint8Array(chunk));
      },
      close(socket) {
        socket.data.closed = true;
        socket.data.peer?.end();
      },
    },
  });
  return {
    url: `http://127.0.0.1:${server.port}`,
    open() {
      open = true;
    },
    stop() {
      server.stop(true);
    },
  };
}
