import { expect, spyOn, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type Broker, startBroker } from "@scp-dev/broker";
import { type FakeHubServer, startFakeHubServer } from "@scp-dev/broker/testing";
import { ObjectivesClient, type ObjTransport } from "@scp-dev/core";
import { BrokerWire, type View } from "../broker/wire";
import { ProcessTarget, waitFor } from "../targets";
import { reviewLink } from "./review-bridge-link";
import { opt, refused, required } from "./review-single";
import { type Device, type ReviewMachine, type ReviewMachines, ReviewWorld } from "./review-world";
import { type Connection, httpTarget } from "./targets";

const trio = ["objectives", "objectives.wake", "objectives.reviews"];
export const suffix = "objectives.reviews.org";
const terminal = { human: true, tty: true };

export function checkRoute(parts: string[], brokerParts: string[], boot?: string[]) {
  if (boot) for (const part of trio) expect(boot.includes(part)).toBe(parts.includes(part));
  const serves = trio.every((part) => parts.includes(part));
  expect(brokerParts.filter((part) => part === suffix)).toHaveLength(serves ? 1 : 0);
  return serves;
}

async function settle(jobs: Promise<unknown>[]) {
  const results = await Promise.allSettled(jobs);
  for (const result of results) if (result.status === "rejected") throw result.reason;
}

type Intent = { address: string; was?: string; parent_addr?: string | null; parent_ep?: string | null; depth?: number };
type Claim = { key: string; id: string; holder: string; token: string; wire: BrokerWire };

class BrokerReviewMachine implements ReviewMachine {
  readonly link = reviewLink();
  private readonly wires: BrokerWire[] = [];
  private readonly agents = new Map<string, Claim>();
  private readonly dir = mkdtempSync(join(tmpdir(), "scp-rev-"));
  broker: Broker | undefined;
  human!: BrokerWire;
  parts!: string[];
  brokerParts!: string[];
  constructor(
    readonly pool: BrokerReviewMachines,
    public device: Device,
    readonly machine: string,
  ) {}

  get closeCode() {
    return this.link.closeCode;
  }
  async connect(params: Record<string, unknown>) {
    const wire = await BrokerWire.connect(this.broker!.socket, this.pool.violations);
    this.wires.push(wire);
    this.pool.links.set(wire, this.link);
    const hello = await wire.hello(params);
    return { wire, hello };
  }
  async probe(after = 0, expected = true) {
    const account = this.pool.world.account;
    this.parts = await this.link.waitLinked(account, after);
    await waitFor(async () => {
      const status = await this.human.request("cloud_status");
      return status.state === "linked" && status.account === account && status.machine === this.machine;
    }, "linked broker");
    const { hello } = await this.connect({ observe: true });
    this.brokerParts = hello.capabilities;
    const boot =
      expected && !this.pool.world.personal && this.pool.world.relay === "hosted" && this.pool.live.size === 1
        ? (await httpTarget(this.pool.url, this.device.token)).parts
        : undefined;
    const serves = checkRoute(this.parts, this.brokerParts, boot);
    if (expected) expect(serves).toBe(true);
    return { parts: this.parts, brokerParts: this.brokerParts };
  }
  async startMachine(expected: boolean) {
    const generation = this.link.generation;
    this.broker = await startBroker({
      dir: this.dir,
      policyPath: join(this.dir, "policy.json"),
      idleMs: 0,
      log: () => {},
      bridge: {
        url: this.pool.url,
        token: this.device.token,
        machine: this.machine,
        webSocket: this.link.webSocket,
        backoff: { minMs: 10, maxMs: 30 },
      },
    });
    this.human = (await this.connect(terminal)).wire;
    await this.probe(generation, expected);
    for (const [handle, prior] of this.agents) await this.claim(handle, prior);
  }
  async claim(handle: string, prior?: Claim) {
    const key = prior?.key ?? `pid:${process.pid}:${crypto.randomUUID()}`;
    const at = this.link.cursor;
    const { wire, hello } = await this.connect(
      prior ? { resume: prior.token } : { claim: { handle, harness: "cli", process: key, session: key, lineage: [key] } },
    );
    const endpoint = hello.endpoint;
    if (!endpoint || endpoint.address !== `local/${handle}`) throw new Error("Claim did not bind the requested handle");
    const token = prior?.token ?? hello.token;
    if (!token) throw new Error("Missing claim resume token");
    const holder = await this.link.waitMirrored(at, handle);
    if (prior) {
      expect(endpoint.id).toBe(prior.id);
      expect(holder).toBe(prior.holder);
    }
    this.agents.set(handle, { key, id: endpoint.id, token, holder, wire });
  }
  hasClaim(intent: object) {
    return this.agents.has((intent as Intent).address.split("/").at(-1)!);
  }
  agent(handle: string) {
    const actor = this.agents.get(handle);
    if (!actor) throw new Error(`No claim for ${handle}`);
    return actor;
  }
  address(from = "me") {
    return `${this.pool.world.account}/${this.machine}/${from}`;
  }
  as(from = "") {
    return this.pool.client(from ? this.agent(from).wire : this.human);
  }
  deliveries() {
    return this.link.deliveries;
  }
  async mirror(...endpoints: object[]) {
    for (const intent of endpoints as Intent[]) {
      const handle = intent.address.split("/").at(-1)!;
      if (intent.was) {
        const actor = this.agent(intent.was);
        const at = this.link.cursor;
        await this.human.request("rename", { endpoint: intent.was, handle });
        expect(await this.link.waitMirrored(at, handle)).toBe(actor.holder);
        expect(await actor.wire.request("whoami")).toMatchObject({ id: actor.id, address: `local/${handle}` });
        this.agents.delete(intent.was);
        this.agents.set(handle, actor);
        continue;
      }
      const parent = intent.parent_addr ?? intent.parent_ep;
      if (!this.agents.has(handle)) {
        await this.claim(handle);
        if (!parent) continue;
      }
      if (intent.parent_addr) {
        const address = `${this.pool.world.account}/${intent.parent_addr}`;
        await waitFor(async () => {
          const { endpoints } = await this.human.request<{ endpoints: View[] }>("list", { all: true });
          return endpoints.some((row) => row.address === address);
        }, "remote parent");
      }
      const at = this.link.cursor;
      if (parent) await this.human.request("adopt", { endpoint: handle, parent });
      else await this.human.request("unlink", { endpoint: handle });
      expect(await this.link.waitMirrored(at, handle, intent.parent_ep, intent.parent_addr, intent.depth)).toBe(this.agent(handle).holder);
    }
  }
  async assertNoLocalWork() {
    if (!this.broker || !this.human) return;
    this.link.release();
    const local = new ObjectivesClient((method, params) => this.human.request(method, { ...params, home: "local" }));
    expect((await local.spaces({ include_archived: true })).spaces).toEqual([]);
    expect((await local.items({ include_archived: true })).items).toEqual([]);
    for (const slug of this.pool.slugs) await refused(local.spaces({ space: `local/${slug}` }), "not_found");
  }
  async stopMachine() {
    this.link.release();
    try {
      await settle(this.wires.splice(0).map((wire) => wire.close()));
    } finally {
      await this.broker?.stop();
      this.broker = undefined;
    }
  }
  async close() {
    this.pool.live.delete(this.machine);
    try {
      await this.assertNoLocalWork();
    } finally {
      await this.stopMachine();
    }
  }
  dispose() {
    rmSync(this.dir, { recursive: true, force: true });
  }
}

class BrokerReviewMachines implements ReviewMachines {
  readonly violations: string[] = [];
  readonly live = new Map<string, BrokerReviewMachine>();
  readonly slugs = new Set<string>();
  private readonly owned: BrokerReviewMachine[] = [];
  private readonly wires = new WeakMap<ObjectivesClient, BrokerWire>();
  readonly links = new WeakMap<BrokerWire, ReturnType<typeof reviewLink>>();
  private readonly displaced = new Map<string, BrokerReviewMachine>();
  private personal?: FakeHubServer;
  constructor(readonly world: ReviewWorld) {}
  get url() {
    return this.personal?.url ?? this.world.target!.url;
  }
  async personalDevice() {
    if (this.personal) throw new Error("Personal grant already allocated");
    const token = crypto.randomUUID();
    const credentialId = crypto.randomUUID();
    this.personal = startFakeHubServer({ tokens: { [token]: { tokenId: credentialId, user: this.world.account } } });
    return { token, credentialId, name: "0", id: "mb_0" };
  }
  private async startMachine(device: Device, name: string, expected = true) {
    let machine = this.displaced.get(name);
    if (machine) {
      this.displaced.delete(name);
      machine.device = device;
    } else {
      machine = new BrokerReviewMachine(this, device, name);
      this.owned.push(machine);
    }
    this.live.set(name, machine);
    await machine.startMachine(expected);
    return machine;
  }
  async probe(device: Device) {
    const { parts, brokerParts } = await this.startMachine(device, "probe", false);
    return { parts, brokerParts };
  }
  async bind(device: Device, name: string, endpoints: object[]) {
    const machine = await this.startMachine(device, name);
    await machine.mirror(...endpoints.filter((e) => !machine.hasClaim(e)));
    return machine;
  }
  async member(device: Device) {
    const existing = [...this.live.values()].find((m) => m.device.credentialId === device.credentialId);
    return (existing ?? (await this.startMachine(device, `desk${this.owned.length}`))).as();
  }
  async observer(machine: ReviewMachine, lineage?: string) {
    const actor = this.live.get(machine.machine)!;
    const { wire } = await actor.connect(lineage ? { ...terminal, lineage: [actor.agent(lineage).key] } : { observe: true });
    return this.client(wire);
  }
  orgTransport(wire: BrokerWire, unchecked = false): ObjTransport {
    return async (method, params) => {
      const routing = method === "obj_space_create" ? { org: true } : method === "obj_forward" ? {} : { home: "org" };
      const { forwards } = this.links.get(wire)!;
      const at = forwards.length;
      const answer = await wire.request(method, { ...params, ...routing }, { unchecked });
      expect(forwards.slice(at)).toContain(method);
      if (method === "obj_space_create") {
        this.slugs.add(String(params.slug));
        expect(answer.address).toBe(`${this.world.account}/${params.slug}`);
      }
      return answer;
    };
  }
  client(wire: BrokerWire) {
    const client = new ObjectivesClient(this.orgTransport(wire));
    this.wires.set(client, wire);
    return client;
  }
  raw(client: ObjectivesClient, method: string, params: Record<string, unknown>) {
    return this.orgTransport(this.wires.get(client)!, true)(method, params);
  }
  subscribeItem(client: ObjectivesClient, topic: string) {
    return this.wires.get(client)!.request<{ topic: string; replayed: number; events?: unknown[] }>("subscribe", { topic, replay: true });
  }
  async beforeRetire(name: string) {
    await this.live.get(name)?.close();
  }
  async beforeRevoke(device: Device) {
    for (const machine of this.live.values())
      if (machine.device.credentialId === device.credentialId) {
        await machine.close();
        this.displaced.set(machine.machine, machine);
      }
  }
  async assertNoLocalWork() {
    await settle([...this.live.values()].map((m) => m.assertNoLocalWork()));
  }
  async disconnect() {
    await settle(this.owned.map((m) => m.stopMachine()));
  }
  async restart() {
    for (const machine of this.live.values()) await machine.startMachine(true);
  }
  assertForwarded() {
    const calls = this.owned.flatMap((m) => m.link.forwards);
    expect(calls).toContain("obj_space_create");
    expect(calls.some((method) => method !== "obj_space_create")).toBe(true);
  }
  async close() {
    try {
      await settle([...this.owned.map(async (m) => m.dispose()), this.personal?.stop() ?? Promise.resolve()]);
    } finally {
      expect(this.violations.splice(0).map((v) => v.split(" against ")[0]!.split(":")[0])).toEqual([]);
    }
  }
}

export function bridgeWorld(target: ProcessTarget, personal = false) {
  let pool!: BrokerReviewMachines;
  const world = new ReviewWorld("bridge", target, personal, (w) => (pool = new BrokerReviewMachines(w)));
  return { world, pool };
}

export async function openSingle(target: ProcessTarget): Promise<Connection> {
  const { world, pool } = bridgeWorld(target);
  try {
    const client = await world.member(await world.device("m"));
    const machine = pool.live.get("desk0")!;
    return {
      parts: machine.parts,
      client,
      raw: (method, params) => pool.raw(client, method, params),
      async close() {
        try {
          pool.assertForwarded();
        } finally {
          await world.close();
        }
      },
    };
  } catch (error) {
    await world.close();
    throw error;
  }
}

async function legacyRefusals(machine: BrokerReviewMachine) {
  const c = machine.as();
  const before = machine.link.forwards.length;
  const item = `${machine.pool.world.account}/round/R-1`;
  const code = machine.parts.includes("objectives") ? "method_not_found" : "unavailable";
  const option = machine.parts.includes("objectives") ? "invalid_params" : "unavailable";
  await refused(c.reviews(item), code);
  await refused(c.reviewRequest(item, "me", { if_version: 1, if_material: "0".repeat(64), if_review: null }), code);
  await refused(c.reviewDecide(item, "rvw_missing", "approved"), code);
  await refused(c.spaces(opt), option);
  await refused(c.items({ filter: "review:requested" }), option);
  await refused(c.spaceUpdate(`${machine.pool.world.account}/round`, { settings: { review: required } }, { reason: "Require review" }), option);
  await refused(c.spaceCreate({ slug: "round", key: "R", settings: { review: required } }), option);
  expect(machine.link.forwards).toHaveLength(before);
}

async function round(world: ReviewWorld, pool: BrokerReviewMachines) {
  const { owner, z } = await world.team();
  const space = await owner.spaceCreate({ slug: "round", key: "R", access: "org_write", settings: { review: { mode: "required", reviewer: "either" } } });
  const item = await owner.create({ space: space.address, kind: "issue", title: "Work" });
  const { version, material, latest_id } = await owner.reviews(item.address);
  const { review } = await owner.reviewRequest(item.address, z.address("root"), { if_version: version, if_material: material, if_review: latest_id });
  const voter = pool.live.get("z")!;
  const author = pool.live.get("y")!;
  await waitFor(() => voter.deliveries().some((d) => d.endpoint === "z/root" && d.message.obj?.item === item.id), "review delivery");
  const inbox = await voter.agent("root").wire.request<{ messages: { obj?: { item: string } }[] }>("inbox", { wait_s: 3 });
  expect(inbox.messages.filter((m) => m.obj?.item === item.id)).toHaveLength(1);
  const events = async () => (await author.as().events(space.id, { item: item.id })).events.filter((e) => e.changes?.review);
  const vote = () => voter.as("root").reviewDecide(item.address, review.id, "approved", { client_id: "verdict" });
  const close = () => author.human.request<{ version: number; state: string }>("obj_update", { item: item.address, set: { state: "done" } });
  const consume = async () => {
    const done = await close();
    expect(done.state).toBe("done");
    const history = await events();
    expect(history).toHaveLength(3);
    expect(history.at(-1)).toMatchObject({ changes: { review: { to: { used_version: done.version } } } });
  };
  return { author, voter, vote, close, consume, events, item, review };
}

export function registerRouteFaults(target: ProcessTarget, serves: boolean) {
  function check(name: string, run: (world: ReviewWorld, pool: BrokerReviewMachines) => Promise<void>) {
    test(name, async () => {
      const { world, pool } = bridgeWorld(target);
      try {
        await run(world, pool);
      } finally {
        await world.close();
      }
    }, 45000);
  }
  check("Bridge selection requires a live org review route", async (world, pool) => {
    const { parts, brokerParts, boot } = await world.probe();
    expect(checkRoute(parts, brokerParts!, boot)).toBe(serves);
    const machine = pool.live.get("probe")!;
    expect(brokerParts).toContain("objectives.reviews");
    if (serves) {
      expect((await machine.as().spaces(opt)).spaces).toEqual([]);
      expect(machine.link.forwards).toContain("obj_spaces");
      const after = machine.link.generation;
      machine.link.disconnect("objectives.wake");
      const legacy = await machine.probe(after, false);
      expect(legacy.parts).not.toContain("objectives.wake");
      expect(legacy.brokerParts).toContain("objectives.reviews");
      expect(legacy.brokerParts).not.toContain(suffix);
    }
    await legacyRefusals(machine);
  });
  if (!serves) return;
  check("A settled verdict with a lost reply replays once after restart", async (world, pool) => {
    const { author, voter, vote, consume, events, item, review } = await round(world, pool);
    const decisions = () => voter.link.forwards.filter((method) => method === "obj_review_decide");
    const deliveries = () => [...pool.live.values()].flatMap((m) => m.deliveries()).filter((d) => d.message.obj?.item === item.id).length;
    const generation = voter.link.generation;
    voter.link.dropReply("obj_review_decide");
    await refused(vote(), "unavailable");
    const settled = await author.as().reviews(item.id);
    expect(settled.reviews).toHaveLength(1);
    expect(settled.reviews).toMatchObject([{ id: review.id, state: "approved", used_version: null }]);
    await voter.probe(generation);
    const before = await events();
    expect(before).toHaveLength(2);
    expect(before[1]).toMatchObject({ changes: { review: { to: { state: "approved" } } } });
    const count = deliveries();
    await world.restart();
    expect(decisions()).toHaveLength(1);
    expect((await vote()).review).toEqual(settled.reviews[0]!);
    expect(decisions()).toHaveLength(2);
    expect(await events()).toEqual(before);
    expect(deliveries()).toBe(count);
    await consume();
  });
  check("A delayed mirror cannot move a close to a replacement", async (world, pool) => {
    const { author, vote, close, consume, item } = await round(world, pool);
    await vote();
    const snapshot = async () => [await author.as().get(item.address), await author.as().reviews(item.id)];
    const before = await snapshot();
    const link = author.link;
    const generation = link.generation;
    const updates = () => link.forwards.filter((method) => method === "obj_update");
    link.hold();
    const key = `pid:${process.pid}:${crypto.randomUUID()}`;
    await author.connect({ claim: { handle: "waiting", harness: "cli", process: key, session: key, lineage: [key] } });
    await link.waitHeld();
    const forward = spyOn(author.broker!.bridge!, "objForward");
    try {
      const pending = close().catch((error: unknown) => error);
      await waitFor(() => forward.mock.calls.some((args) => args[1] === "obj_update"), "close entering bridge");
      expect(updates()).toHaveLength(0);
      link.disconnect();
      await author.probe(generation);
      expect(await pending).toMatchObject({ data: { code: "unavailable" } });
    } finally {
      forward.mockRestore();
      link.release();
    }
    expect(updates()).toHaveLength(0);
    expect(await snapshot()).toEqual(before);
    await consume();
    expect(updates()).toHaveLength(1);
  });
  if (target.name === "hosted")
    check("Hosted review seeding stays private", async (world, pool) => {
      const { owner, x, z, w } = await world.team();
      const { account } = world;
      const space = await owner.spaceCreate({ slug: "round", key: "R", access: "org_write", settings: { review: { mode: "required", reviewer: "either" } } });
      const issue = (agent: string) => owner.create({ space: space.address, kind: "issue", title: "Work", agent });
      const first = await issue(x.address("worker"));
      const second = await issue(w.address("root"));
      const { version, material } = await owner.reviews(first.id);
      const { review } = await owner.reviewRequest(first.id, z.address("root"), { if_version: version, if_material: material, if_review: null });
      const admin = review.reviewer;
      const fixture = { kind: "unbound", machine: "w" } as const;
      for (const [path, body] of [
        ["/_admin", { action: "seed-review", account, fixture }],
        ["/test/seed-review", fixture],
      ] as const) {
        const res = await fetch(target.url + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
        await res.body?.cancel();
        expect(res.status).toBe(404);
      }
      expect(await target.unauthenticatedSeedStatus()).toBe(401);
      await expect(target.seedReview(account, { ...fixture, kind: "invalid" as "unbound" })).rejects.toThrow("admin failed: 400");
      await expect(target.seedReview(`rev-${crypto.randomUUID().slice(0, 10)}`, fixture)).rejects.toThrow("admin failed: 404");
      const bound = async () => expect((await w.as("root").get(second.address)).agent).toBe(second.agent);
      await bound();
      await world.seed({ kind: "group", admin, worker: first.agent! }, x);
      await expect(target.seedReview(account, { kind: "group", admin, worker: second.agent! })).rejects.toThrow("admin failed: 500");
      await bound();
      pool.assertForwarded();
      const ordinary = new ProcessTarget("hosted");
      try {
        await ordinary.start({}, {}, [], { SCP_TEST_HOOKS: "0" });
        await expect(ordinary.seedReview(account, fixture)).rejects.toThrow("admin failed: 501");
      } finally {
        await ordinary.stop();
      }
    });
}
