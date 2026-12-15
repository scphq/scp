import { Database } from "bun:sqlite";
import { ObjectivesClient, PASS_GATE, PROTOCOL, RelayCore, sha256Hex, type SqlValue, type XContact } from "@scp-dev/core";
import { type AccountMember, type HubGrant, type HubRole, type HubSocket, RelayHub } from "@scp-dev/hub";
import { type ProcessTarget, waitFor } from "../targets";
import { type Frame, Wire } from "../wire";
import { type ReviewFixture, seedReviewFixture } from "./review-fixtures";
import { httpTarget, result } from "./targets";

export const marker = "refuse-review-write";
export type Adapter = "in-process" | "hub" | "hosted" | "bridge";
type Socket = Pick<Wire, "call" | "close" | "frames" | "closeCode">;
export type Session = { client: ObjectivesClient; socket: Socket; parts: string[] };
export type Device = { name: string; token: string; id: string; credentialId: string };
type Dashboard = { frames: Record<string, unknown>[]; close(): void };
export type Delivery = {
  endpoint: string;
  message: { obj?: { item: string; type: string }; body: { text: string } };
};

export interface ReviewMachine {
  readonly machine: string;
  readonly device: Device;
  readonly closeCode: number | undefined;
  address(from?: string): string;
  as(from?: string): ObjectivesClient;
  mirror(...endpoints: object[]): Promise<unknown>;
  deliveries(): Delivery[];
  close(): Promise<void>;
}

export interface ReviewMachines {
  personalDevice?(): Promise<Device>;
  probe(device: Device): Promise<{ parts: string[]; brokerParts: string[] }>;
  bind(device: Device, machine: string, endpoints: object[]): Promise<ReviewMachine>;
  member(device: Device): Promise<ObjectivesClient>;
  observer(machine: ReviewMachine, lineage?: string): Promise<ObjectivesClient>;
  raw(client: ObjectivesClient, method: string, params: Record<string, unknown>): Promise<unknown>;
  subscribeItem(client: ObjectivesClient, topic: string): Promise<{ topic: string; replayed: number; events?: unknown[] }>;
  beforeRetire(machine: string): Promise<void>;
  beforeRevoke(device: Device): Promise<void>;
  assertNoLocalWork(): Promise<void>;
  disconnect(): Promise<void>;
  restart(): Promise<void>;
  close(): Promise<void>;
}

export type ReviewMachinesFactory = (world: ReviewWorld) => ReviewMachines;

function embedded(account: string, personal = false) {
  const db = new Database(":memory:");
  const live = new Set<HubSocket>();
  const members = new Map<string, AccountMember>();
  const credentials = new Map<string, HubGrant>();
  const dashboards = new Map<string, Dashboard>();
  const peers = new Map<string, { contact: XContact; hub: RelayHub }>();
  let since = Date.now();
  let clockOffsetMs = 0;
  let hold = false;
  const actions: Record<string, unknown>[] = [];
  let pause: (() => Promise<void>) | undefined;
  function open() {
    const hub = new RelayHub({
      sql: { all: <T>(query: string, ...args: SqlValue[]) => db.query(query).all(...args) as T[] },
      transaction: (run) => db.transaction(run)(),
      hash: sha256Hex,
      now: () => Date.now() + clockOffsetMs,
      sockets: () => [...live],
      save: () => {},
      log(event, fields) {
        if (event === "relay_action") actions.push(fields);
      },
      hostWriteFails: marker,
      crossAccount: {
        self: { id: account, handle: account },
        contacts: async () => [...peers.values()].map((row) => row.contact),
        contactById: async (id) => peers.get(id)?.contact ?? null,
        contactByHandle: async (handle) => peers.get(handle)?.contact ?? null,
        list: async (peer) => peers.get(peer.peerId)!.hub.xlist(account),
        deliver: async (peer, message) => peers.get(peer.peerId)!.hub.xreceive(account, message),
        gate: PASS_GATE,
      },
      ...(!personal
        ? {
            objDirectory: async () => {
              if (pause) await pause();
              return [...members.values()];
            },
          }
        : {}),
      objDashboard(frame, sees, render) {
        if (hold) throw new Error("Dashboard temporarily unavailable");
        let sent = false;
        for (const [id, dashboard] of dashboards) {
          const member = members.get(id);
          if (!member) continue;
          const reader = { member: `mb_${id}`, role: member.role };
          if (!sees(reader)) continue;
          dashboard.frames.push(render ? render(reader) : frame);
          sent = true;
        }
        return sent;
      },
    });
    hub.init({ user: account });
    return hub;
  }
  let hub = open();
  function membership(name: string, role: HubRole | null) {
    if (role === null) members.delete(name);
    else members.set(name, { id: name, name, role, since: members.get(name)?.since ?? ++since });
  }
  function authenticate(token: string) {
    const grant = credentials.get(token);
    if (personal && grant) return grant;
    const member = grant?.actorId && members.get(grant.actorId);
    if (!grant || !member) throw new Error("Unrecognized fixture credential");
    return { ...grant, role: member.role };
  }
  return {
    membership,
    actions,
    contributors() {
      return db.query("SELECT id, review_contributors FROM obj_items ORDER BY id").all();
    },
    binding(machine: string) {
      return (db.query("SELECT grant_binding FROM machines WHERE name = ?").get(machine) as { grant_binding: string }).grant_binding;
    },
    get hub() {
      return hub;
    },
    link(peer: string, remote: RelayHub) {
      peers.set(peer, { hub: remote, contact: { peerId: peer, peerHandle: peer, dir: "both", limits: null, allow: [{ machine: "*", sel: "tree:root" }] } });
    },
    holdDashboard(value: boolean) {
      if (hold && !value) clockOffsetMs += RelayCore.OBJ_RETRY_MS;
      hold = value;
    },
    pauseDirectory() {
      const waiting = Promise.withResolvers<void>();
      const resume = Promise.withResolvers<void>();
      pause = () => {
        pause = undefined;
        waiting.resolve();
        return resume.promise;
      };
      return { waiting: waiting.promise, resume: resume.resolve };
    },
    mint(name: string, scoped: boolean) {
      if (!members.has(name)) membership(name, members.size ? "member" : "owner");
      const token = crypto.randomUUID();
      credentials.set(token, {
        tokenId: crypto.randomUUID(),
        userId: account,
        actorId: personal ? null : name,
        scoped,
        expiresAt: Date.now() + 3600000,
        role: personal ? null : members.get(name)!.role,
      });
      return { token, credentialId: credentials.get(token)!.tokenId };
    },
    revoke(device: Device) {
      credentials.delete(device.token);
      hub.revoke({ tokenId: device.credentialId });
    },
    connect(token: string): Socket {
      let id = 0;
      const frames: Frame[] = [];
      const socket: HubSocket = {
        conn: RelayHub.connection(authenticate(token)),
        send(text) {
          frames.push(JSON.parse(text));
        },
        close(code) {
          client.closeCode = code;
          live.delete(socket);
        },
      };
      const client: Socket = {
        frames,
        closeCode: undefined,
        async call(method, params = {}) {
          const want = ++id;
          await hub.message(socket, JSON.stringify({ jsonrpc: "2.0", id: want, method, params }));
          const reply = frames.find((frame) => frame.id === want);
          if (!reply) throw new Error(`No response to ${method}`);
          return reply;
        },
        async close() {
          if (live.delete(socket)) hub.closed(socket);
        },
      };
      live.add(socket);
      return client;
    },
    dashboard(token: string) {
      const id = authenticate(token).actorId!;
      const dashboard: Dashboard = { frames: [], close: () => dashboards.delete(id) };
      dashboards.set(id, dashboard);
      return dashboard;
    },
    bootstrap(token: string) {
      const { actorId, role, scoped } = authenticate(token);
      return hub.objBootstrap({ member: `mb_${actorId}`, name: actorId!, role, scoped });
    },
    seed(fixture: ReviewFixture) {
      if (!seedReviewFixture(db, fixture).changes) throw new Error(`Could not seed ${fixture.kind}`);
    },
    restart() {
      hub = open();
    },
    close() {
      db.close();
    },
  };
}

const human = { address: "me/", kind: "human", presence: "online" };
export function agent(handle: string, fields: Record<string, unknown> = {}) {
  return {
    address: `me/${handle}`,
    kind: "agent",
    harness: "cli",
    presence: "online",
    last_seen: new Date().toISOString(),
    tree: handle,
    depth: 0,
    parent_ep: null,
    parent_addr: null,
    incarnation: `${handle}.1`,
    ...fields,
  };
}

export class Bridge implements ReviewMachine {
  constructor(
    readonly account: string,
    readonly machine: string,
    readonly device: Device,
    readonly socket: Socket,
  ) {}
  get closeCode() {
    return this.socket.closeCode;
  }
  close() {
    return this.socket.close();
  }
  address(from = "me") {
    return `${this.account}/${this.machine}/${from}`;
  }
  as(from = "", narrow = false) {
    return new ObjectivesClient(async (method, params) =>
      result(await this.socket.call("obj_forward", { from, method, params, ...(narrow ? { narrow } : {}) })),
    );
  }
  async mirror(...endpoints: object[]) {
    return result(await this.socket.call("mirror", { endpoints }));
  }
  async subscribe() {
    return result(await this.socket.call("subscribe", { after: 0 }));
  }
  deliveries() {
    return this.socket.frames.filter((f) => f.method === "deliver").map((f) => f.params!) as Delivery[];
  }
}

export class ReviewWorld {
  readonly account = `rev-${crypto.randomUUID().slice(0, 10)}`;
  readonly relay: "ts" | "hosted" | "in-process";
  private readonly machines: ReviewMachines | undefined;
  private readonly local;
  private readonly sockets: Socket[] = [];
  private readonly dashboards: Dashboard[] = [];
  constructor(
    readonly adapter: Adapter,
    readonly target?: ProcessTarget,
    readonly personal = false,
    factory?: ReviewMachinesFactory,
  ) {
    if ((adapter === "bridge") !== !!factory) throw new Error("Only the bridge adapter requires a machine factory");
    if (adapter === "bridge" && !personal && target?.name !== "ts" && target?.name !== "hosted") throw new Error("Missing review relay");
    this.relay = target?.name === "hosted" ? "hosted" : target ? "ts" : "in-process";
    this.local = target || factory ? undefined : embedded(this.account, personal);
    this.machines = factory?.(this);
  }
  get embedded() {
    if (!this.local) throw new Error("Requires the embedded hub");
    return this.local;
  }
  async device(name: string, scoped = false): Promise<Device> {
    if (this.personal && this.machines) {
      if (!this.machines.personalDevice) throw new Error("Missing personal review grant");
      return this.machines.personalDevice();
    }
    const { token, credentialId } = this.local ? this.local.mint(name, scoped) : await this.target!.mint(this.account, name, { device: !scoped });
    return { name, token, credentialId, id: this.relay === "hosted" ? `mb_user_${this.account}_${name}` : `mb_${name}` };
  }
  async session(device: Device, params: object): Promise<Session> {
    const socket = this.local ? this.local.connect(device.token) : await Wire.connect(this.target!.url, device.token);
    this.sockets.push(socket);
    const hello = result(await socket.call("hello", { protocol: PROTOCOL, ...params })) as { capabilities: string[] };
    const client = new ObjectivesClient(async (method, args) => result(await socket.call(method, args)));
    return { socket, parts: hello.capabilities, client };
  }
  async member(device: Device) {
    if (this.machines) return this.machines.member(device);
    if (this.relay === "hosted") return (await httpTarget(this.target!.url, device.token)).client;
    return (await this.session(device, { machine: "desk", human: true, tty: true })).client;
  }
  async probe() {
    const device = await this.device("m");
    const probe = this.machines ? await this.machines.probe(device) : await this.session(device, { observe: true });
    const boot = this.local
      ? ((await this.local.bootstrap(device.token)).capabilities as string[])
      : this.relay === "hosted"
        ? (await httpTarget(this.target!.url, device.token)).parts
        : undefined;
    return { parts: probe.parts, boot, brokerParts: "brokerParts" in probe ? probe.brokerParts : undefined };
  }
  async bind(device: Device, machine: string, endpoints: object[] = [agent("root")]): Promise<ReviewMachine> {
    if (this.machines) return this.machines.bind(device, machine, endpoints);
    return this.bindRaw(device, machine, endpoints);
  }
  private async bindRaw(device: Device, machine: string, endpoints: object[]) {
    const { socket } = await this.session(device, { machine, bridge: true, topics: true, objectives: true });
    const bridge = new Bridge(this.account, machine, device, socket);
    result(await socket.call("mirror", { endpoints: [human, ...endpoints], full: true }));
    result(await socket.call("watch"));
    await bridge.subscribe();
    return bridge;
  }
  async observer(machine: ReviewMachine, lineage?: string) {
    if (this.machines) return this.machines.observer(machine, lineage);
    if (lineage && machine instanceof Bridge) return machine.as(lineage, true);
    return (await this.session(machine.device, { observe: true })).client;
  }
  async unknownSender(machine: ReviewMachine) {
    return (await this.bindRaw(machine.device, "control", [])).as("system");
  }
  async invalidPlacement(machine: ReviewMachine, ...endpoints: object[]) {
    const control = await this.bindRaw(machine.device, "broken", []);
    await control.mirror(...endpoints);
    return control;
  }
  raw(client: ObjectivesClient, method: string, params: Record<string, unknown>) {
    return this.machines ? this.machines.raw(client, method, params) : client.call(method, params);
  }
  subscribeItem(client: ObjectivesClient, topic: string) {
    if (this.machines) return this.machines.subscribeItem(client, topic);
    return client.call<{ subscribed: boolean; events?: unknown[] }>("obj_subscribe", { topic, replay: true });
  }
  async revoke(device: Device) {
    await this.machines?.beforeRevoke(device);
    if (this.local) this.local.revoke(device);
    else await this.target!.revoke(device.credentialId);
  }
  async retire(machine: string, admin: Device) {
    await this.machines?.beforeRetire(machine);
    const { socket } = await this.session(admin, { observe: true });
    result(await socket.call("machines_rm", { name: machine }));
  }
  async rebind(bridge: ReviewMachine, admin: Device, next: Device, endpoints?: object[]) {
    await this.retire(bridge.machine, admin);
    return this.bind(next, bridge.machine, endpoints);
  }
  async membership(device: Device, role: HubRole | null) {
    if (this.local) this.local.membership(device.name, role);
    else await this.target!.membership(this.account, device.name, role);
  }
  async seed(fixture: ReviewFixture, quiesce?: ReviewMachine) {
    if (this.machines) await quiesce?.close();
    if (this.local) this.local.seed(fixture);
    else await this.target!.seedReview(this.account, fixture);
  }
  holdDashboard(value: boolean) {
    this.local!.holdDashboard(value);
  }
  pauseDirectory() {
    return this.local!.pauseDirectory();
  }
  async contact(peer: ReviewWorld) {
    if (this.local && peer.local) {
      this.local.link(peer.account, peer.local.hub);
      peer.local.link(this.account, this.local.hub);
      return;
    }
    const allow = [{ machine: "*", sel: "tree:root" }] as const;
    await this.target!.contact("invite", this.account, peer.account, { allow: [...allow] });
    await this.target!.contact("accept", peer.account, this.account, { allow: [...allow] });
  }
  async dashboard(device: Device) {
    if (this.local) {
      const view = this.local.dashboard(device.token);
      this.dashboards.push(view);
      return view.frames;
    }
    const ws = new WebSocket(`${this.target!.url.replace(/^http/, "ws")}/v1/dashboard/events?obj=1`, { headers: { authorization: `Bearer ${device.token}` } });
    const frames: Record<string, unknown>[] = [];
    ws.addEventListener("message", (e) => frames.push(JSON.parse(String(e.data))));
    this.dashboards.push({ frames, close: () => ws.close() });
    await waitFor(() => ws.readyState === WebSocket.OPEN, "dashboard open");
    return frames;
  }
  async assertNoLocalWork() {
    await this.machines?.assertNoLocalWork();
  }
  private async disconnectMachines() {
    try {
      await this.assertNoLocalWork();
    } finally {
      await this.machines?.disconnect();
    }
  }
  private async disconnect() {
    const connections = [...this.dashboards.splice(0), ...this.sockets.splice(0)];
    const closed = await Promise.allSettled([this.disconnectMachines(), ...connections.map(async (connection) => connection.close())]);
    for (const result of closed) if (result.status === "rejected") throw result.reason;
  }
  async restart() {
    await this.disconnect();
    if (this.local) this.local.restart();
    else await this.target!.restart();
    await this.machines?.restart();
  }
  async close() {
    try {
      await this.disconnect();
    } finally {
      await this.machines?.close();
      this.local?.close();
    }
  }
  async team() {
    const m = await this.device("m");
    const n = await this.device("n");
    const t = await this.device("t");
    const x = await this.bind(await this.device("m"), "x", [agent("worker"), agent("root")]);
    const y = await this.bind(await this.device("m"), "y");
    const z = await this.bind(n, "z", [agent("root"), agent("peer")]);
    const w = await this.bind(t, "w");
    const owner = this.machines ? y.as() : await this.member(m);
    return { m, n, t, x, y, z, w, owner, peer: await this.member(n), third: await this.member(t) };
  }
}
