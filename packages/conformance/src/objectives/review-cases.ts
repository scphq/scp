import { expect } from "bun:test";
import type { ObjAccess, ObjectivesClient, ObjItemFields, ObjReviewPolicy } from "@scp-dev/core";
import { waitFor } from "../targets";
import { type Adapter, agent, Bridge, marker, type ReviewWorld } from "./review-world";
import { result } from "./targets";

export type Scenario = {
  bridge: "org" | "personal" | "hub-only";
  name: string;
  run: (world: ReviewWorld, another: (personal?: boolean) => ReviewWorld) => Promise<void>;
  skip?: (adapter: Adapter) => string | undefined;
};
export const reviewCases: Scenario[] = [];
function scenario(bridge: Scenario["bridge"], name: string, run: Scenario["run"], skip?: Scenario["skip"]) {
  reviewCases.push({
    bridge,
    name,
    run,
    skip: (adapter) => {
      if (adapter === "bridge") return bridge === "hub-only" ? "requires direct hub control" : undefined;
      return skip?.(adapter);
    },
  });
}

const required = { mode: "required", reviewer: "either" } as const;
const embeddedOnly = (adapter: Adapter) => (adapter === "in-process" ? undefined : "requires embedded host control");

function space(c: ObjectivesClient, review: ObjReviewPolicy = required, access: ObjAccess = "org_write") {
  const tag = crypto.randomUUID().slice(0, 8);
  return c.spaceCreate({ slug: `round-${tag}`, key: `R${tag.toUpperCase()}`, access, settings: { review } });
}
function issue(c: ObjectivesClient, space: string, fields: Omit<ObjItemFields, "parent"> = {}) {
  return c.create({ kind: "issue", title: "Work", space, ...fields });
}
async function pins(c: ObjectivesClient, item: string) {
  const { version, material, latest_id } = await c.reviews(item);
  return { if_version: version, if_material: material, if_review: latest_id };
}
async function request(c: ObjectivesClient, item: string, reviewer: string, note?: string) {
  return (await c.reviewRequest(item, reviewer, { ...(await pins(c, item)), ...(note ? { request_note: note } : {}) })).review;
}
async function refused(call: Promise<unknown>, code = "scope_refused", reason?: string) {
  await expect(call).rejects.toMatchObject({ data: { code, ...(reason ? { reason } : {}) } });
}
async function exclude(c: ObjectivesClient, item: string, ...choices: string[]) {
  const pin = await pins(c, item);
  for (const reviewer of choices) await refused(c.reviewRequest(item, reviewer, pin), "scope_refused", "review_ineligible");
  expect(await pins(c, item)).toEqual(pin);
}
async function gated(c: ObjectivesClient, item: string) {
  await refused(c.update(item, { state: "done" }), "scope_refused", "review_required");
}
function hidden(data: unknown, ...values: string[]) {
  const text = JSON.stringify(data);
  for (const value of values) expect(text).not.toContain(value);
}

scenario("org", "P1 owner and worker exclusions survive release and null holders", async (world) => {
  const { m, n, x, y, z, third } = await world.team();
  const s = await space(third);
  const item = await issue(third, s.id, { agent: x.address("worker"), owner: n.id });
  const denied = () => exclude(third, item.id, m.id, x.address(), y.address(), n.id, z.address("root"));
  await denied();
  expect(await x.as("worker").release("me", "none")).toMatchObject({ moved: 1 });
  expect(await third.update(item.id, { owner: null })).toMatchObject({ owner: null, agent: null, last_agent: item.agent });
  await denied();
});

scenario("org", "P2 cross-machine ancestors and descendants of current and last workers", async (world) => {
  const { owner, x, z, w, n, peer } = await world.team();
  const s = await space(owner);
  await x.mirror(agent("worker", { parent_addr: "z/root" }));
  await w.mirror(agent("child", { parent_addr: "x/worker" }));
  const item = await issue(owner, s.id, { agent: x.address("worker") });
  for (const release of [false, true]) {
    if (release) expect((await owner.update(item.id, { agent: null })).last_agent).toBe(item.agent);
    await exclude(owner, item.id, x.address("worker"), z.address("root"), w.address("child"));
    const r = await request(owner, item.id, n.id);
    expect((await peer.reviewDecide(item.id, r.id, "approved")).review.state).toBe("approved");
    await request(owner, item.id, z.address("peer"));
  }
});

scenario("org", "P3 siblings and cousins cannot review through a shared tree", async (world) => {
  const { owner, x, z, w } = await world.team();
  await x.mirror(agent("branch", { parent_addr: "w/root" }), agent("worker", { parent_ep: "branch", depth: 1, tree: "branch" }));
  await z.mirror(
    agent("sibling", { parent_addr: "x/branch" }),
    agent("other", { parent_addr: "w/root" }),
    agent("cousin", { parent_ep: "other", depth: 1, tree: "other" }),
  );
  const item = await issue(owner, (await space(owner)).id, { agent: x.address("worker") });
  for (const release of [false, true]) {
    if (release) await owner.update(item.id, { agent: null });
    await exclude(owner, item.id, z.address("sibling"), z.address("cousin"), w.address("root"));
    await request(owner, item.id, z.address("peer"));
  }
});

scenario("org", "P4 same binder on two machines survives rename, release and rebind", async (world) => {
  const { m, n, x, y, z, third } = await world.team();
  const item = await issue(third, (await space(third)).id, { owner: null, agent: x.address("worker") });
  const denied = () => exclude(third, item.id, m.id, y.address(), y.address("root"));
  await denied();
  await x.mirror(agent("renamed", { was: "worker", incarnation: "worker.1" }));
  expect((await third.get(item.id)).agent).toBe(item.agent);
  await exclude(third, item.id, x.address(), x.address("root"), x.address("renamed"));
  await x.as("renamed").release("me", "none");
  await denied();
  const next = await world.rebind(x, m, n);
  await denied();
  expect((await request(third, item.id, next.address())).reviewer).toBe(n.id);
  const r = await request(third, item.id, z.address("root"));
  await z.as("root").reviewDecide(item.id, r.id, "approved");
});

scenario("org", "P4 replacing the binding of a current worker excludes both controllers", async (world) => {
  const { m, n, third, x, y, z } = await world.team();
  const item = await issue(third, (await space(third)).id, { agent: x.address("worker"), owner: null });
  const r = await request(third, item.id, n.id);
  await world.membership(n, "admin");
  await world.revoke(x.device);
  const next = await world.bind(await world.device("n"), "x", [agent("worker")]);
  expect((await third.get(item.id)).agent).toBe(item.agent);
  await exclude(third, item.id, m.id, n.id, y.address(), next.address(), y.address("root"), z.address("root"));
  expect((await third.reviews(item.id)).reviews).toMatchObject([{ id: r.id, state: "dismissed", dismissal: "ineligible" }]);
  const fourth = await world.device("fourth");
  const eligible = await request(third, item.id, fourth.id);
  await (await world.member(fourth)).reviewDecide(item.id, eligible.id, "approved");
});

scenario("org", "P5 an independent root decides without edit, close, claim or wake rights", async (world) => {
  const { owner, x, z, peer } = await world.team();
  const item = await issue(owner, (await space(owner)).id, { agent: x.address("worker") });
  const r = await request(owner, item.id, z.address("root"));
  const root = z.as("root");
  await refused(peer.reviewDecide(item.id, r.id, "approved"));
  expect((await root.reviewDecide(item.id, r.id, "approved")).review.state).toBe("approved");
  await refused(root.update(item.id, { title: "Changed" }));
  await refused(root.update(item.id, { state: "done" }));
  await refused(root.claim(item.id, { steal: true }));
  await refused(root.wake(item.id));
  expect((await owner.update(item.id, { state: "done" })).state).toBe("done");
});

scenario("org", "P5 a direct claim acts only for its own controller", async (world) => {
  const { n, owner, x, peer } = await world.team();
  const direct = await world.session(n, { machine: "direct", claim: { handle: "lead", harness: "cli" } });
  const item = await issue(owner, (await space(owner)).id, { agent: x.address("worker") });
  const r = await request(owner, item.id, `${world.account}/direct/lead`);
  await refused(peer.reviewDecide(item.id, r.id, "approved"));
  expect((await direct.client.reviewDecide(item.id, r.id, "approved")).review.state).toBe("approved");
  await owner.update(item.id, { owner: n.id });
  expect((await owner.reviews(item.id)).reviews[0]).toMatchObject({ state: "dismissed", dismissal: "ineligible" });
});

scenario("org", "P6 reviewer classes admit independent roots or humans, never children", async (world) => {
  const { owner, n, z } = await world.team();
  await z.mirror(agent("child", { parent_ep: "root", depth: 1, tree: "root" }));
  for (const reviewer of ["human", "orchestrator", "either"] as const) {
    const { id } = await issue(owner, (await space(owner, { ...required, reviewer })).id);
    await exclude(owner, id, z.address("child"));
    if (reviewer === "human") await exclude(owner, id, z.address("root"));
    else await request(owner, id, z.address("root"));
    if (reviewer === "orchestrator") await exclude(owner, id, n.id);
    else await request(owner, id, n.id);
  }
});

scenario("org", "P7 two devices share a contributor, an independent human approves", async (world) => {
  const { m, n, x, y, z, peer, third } = await world.team();
  for (const reviewer of ["human", "either"] as const) {
    const { id } = await issue(third, (await space(third, { ...required, reviewer })).id, { owner: m.id });
    await exclude(third, id, x.address(), y.address(), m.id);
    const r = await request(third, id, z.address());
    expect(r.reviewer).toBe(n.id);
    await refused(y.as().reviewDecide(id, r.id, "approved"));
    await peer.reviewDecide(id, r.id, "approved");
  }
});

scenario("org", "P8 independent human admins can review another member's worker", async (world) => {
  const { m, owner, z, third } = await world.team();
  const s = await space(third);
  const item = await issue(third, s.id, { agent: z.address("root") });
  const r = await request(third, item.id, m.id);
  await owner.reviewDecide(item.id, r.id, "approved");
});

for (const reverse of [false, true])
  scenario("org", `P8 disjoint tree authority from ${reverse ? "worker" : "reviewer"} excludes both slots`, async (world) => {
    const { owner, x, z } = await world.team();
    const s = await space(owner);
    const item = await issue(owner, s.id, { agent: x.address("worker") });
    const root = z.address("root");
    const reviewer = (await request(owner, item.id, root)).reviewer;
    await world.seed({ kind: "tree", admin: reverse ? item.agent! : reviewer, worker: reverse ? reviewer : item.agent! });
    await exclude(owner, item.id, root);
    await owner.update(item.id, { agent: null });
    await exclude(owner, item.id, root);
    await request(owner, item.id, z.address("peer"));
  });

scenario("org", "P8 group authority over a legacy worker excludes the admin in both slots", async (world) => {
  const { owner, m, n, x, z, third } = await world.team();
  const s = await space(owner);
  const item = await issue(owner, s.id, { agent: x.address("worker") });
  const admin = (await request(owner, item.id, z.address("root"))).reviewer;
  await world.seed({ kind: "group", admin, worker: item.agent! }, x);
  await exclude(owner, item.id, z.address("root"));
  await owner.update(item.id, { agent: null });
  await exclude(owner, item.id, z.address("root"));
  await request(owner, item.id, z.address("peer"));
  const next = await issue(third, s.id, { agent: item.agent });
  await exclude(third, next.id, m.id);
  await request(third, next.id, n.id);
});

scenario("org", "P9 three workers and two owners persist beyond retirement, former trees do not", async (world) => {
  const { owner, m, n, t, z, w, x } = await world.team();
  const a = await world.device("a");
  const b = await world.device("b");
  const d = await world.device("d");
  const u = await world.bind(a, "u");
  await u.mirror(agent("root", { parent_addr: "z/root" }));
  const s = await space(owner, { mode: "none" });
  const item = await issue(owner, s.id, { owner: b.id, agent: u.address("root") });
  await owner.update(item.id, { agent: w.address("root"), owner: d.id });
  await owner.update(item.id, { agent: x.address("worker") });
  await world.retire("u", m);
  await w.mirror(agent("renamed", { was: "root", incarnation: "root.1" }));
  await owner.spaceUpdate(s.id, { settings: { review: required } }, { reason: "Start review" });
  await exclude(owner, item.id, a.id, t.id, b.id, d.id, w.address("renamed"));
  await request(owner, item.id, z.address("root"));
  await request(owner, item.id, n.id);
});

scenario("org", "P10 creators and successful requesters persist, edits and refusals add nobody", async (world) => {
  const { m, n, t, x, z, w, peer, third, owner } = await world.team();
  const { id } = await issue(owner, (await space(owner)).id, { owner: null, agent: null });
  expect((await owner.get(id)).creator).toBe(m.id);
  await peer.update(id, { title: "Revision", body: "Details" });
  await peer.link(id, "https://example.invalid/text");
  await exclude(peer, id, n.id);
  await request(third, id, n.id);
  await exclude(owner, id, t.id, w.address("root"));
  await exclude(third, id, m.id, x.address("root"));
  const editor = await world.device("editor");
  await request(await world.member(editor), id, z.address("peer"));
  await exclude(owner, id, t.id, editor.id);
});

scenario("org", "P11 direct, inherited, guest and org access with read-only sessions", async (world) => {
  const { owner, n, t, z, w, peer, third } = await world.team();
  const s = await space(owner, required, "private");
  const { id } = await issue(owner, s.id);
  const grant = (principal: string, role: "guest" | "member", tree = false) => owner.spaceMember({ space: s.id, principal, role, tree });
  await refused(peer.reviews(id), "not_found");
  await refused(peer.reviewRequest(id, t.id, await pins(owner, id)), "not_found");
  await grant(n.id, "guest");
  await grant(z.address("root"), "member", true);
  await exclude(owner, id, n.id, z.address("root"));
  await refused(request(peer, id, t.id));
  await grant(n.id, "member");
  await z.mirror(agent("child", { parent_ep: "root", depth: 1, tree: "root" }));
  expect((await z.as("child").reviews(id)).reviews).toEqual([]);
  await exclude(owner, id, z.address("child"));
  const r = await request(owner, id, z.address("root"));
  const lineage = await world.observer(z, "root");
  await refused(lineage.reviewDecide(id, r.id, "approved"), "unauthorized");
  await refused(z.as("child").reviewDecide(id, r.id, "approved"));
  const unknown = await world.unknownSender(z);
  await refused(unknown.reviewDecide(id, r.id, "approved"), "not_found");
  const vote = { item: id, review: r.id, decision: "approved" };
  if (world.adapter === "bridge") await refused(world.raw(owner, "obj_forward", { from: "system", method: "obj_review_decide", params: vote }), "unauthorized");
  await refused(world.raw(owner, "obj_review_decide", { ...vote, principal: "system" }), "invalid_params");
  await z.as("root").reviewDecide(id, r.id, "approved");
  await owner.spaceUpdate(s.id, { access: "org_read" });
  await exclude(owner, id, t.id);
  await owner.spaceUpdate(s.id, { access: "org_write" });
  const human = await request(owner, id, t.id);
  const observer = await world.observer(w);
  await refused(observer.reviewDecide(id, human.id, "approved"), "unauthorized");
  const scoped = await world.bind(await world.device("t", true), "scoped");
  await refused(scoped.as().reviewDecide(id, human.id, "approved"), "unauthorized");
  await third.reviewDecide(id, human.id, "approved");
  const root = await request(owner, id, scoped.address("root"));
  await scoped.as("root").reviewDecide(id, root.id, "approved");
});

for (const cause of ["incarnation", "agent incarnation", "role", "placement", "authority", "retirement", "contributor", "binding"] as const) {
  scenario("org", `P12 ${cause} dismisses pending and approved rounds once`, async (world) => {
    const { owner, m, n, x, z, peer } = await world.team();
    const s = await space(owner, required, cause === "role" ? "private" : "org_write");
    const human = cause === "role" || cause === "incarnation";
    if (cause === "role") await world.membership(n, "admin");
    const reviewer = human ? n.id : z.address("root");
    const rounds: { item: string; id: string; decision: string | null }[] = [];
    for (const approve of [false, true]) {
      const item = await issue(owner, s.id, cause === "authority" ? { agent: x.address("worker") } : {});
      const r = await request(owner, item.id, reviewer);
      if (approve) await (human ? peer : z.as("root")).reviewDecide(item.id, r.id, "approved");
      rounds.push({ item: item.id, id: r.id, decision: approve ? "approved" : null });
    }
    if (cause === "incarnation" || cause === "agent incarnation") {
      await world.membership(n, null);
      await world.membership(n, "member");
    } else if (cause === "role") {
      await world.membership(n, "member");
      await owner.spaces();
      await world.membership(n, "admin");
    } else if (cause === "placement") {
      await z.mirror(agent("root", { parent_addr: "w/root" }));
      await z.mirror(agent("root"));
    } else if (cause === "authority") {
      await x.mirror(agent("worker", { parent_addr: "z/root" }));
      await x.mirror(agent("worker"));
    } else if (cause === "retirement") {
      await world.retire("z", m);
      await world.bind(n, "z");
    } else if (cause === "binding") {
      await world.membership(n, "admin");
      await world.revoke(z.device);
      const replacement = await world.bind(await world.device("m"), "z");
      await world.revoke(replacement.device);
      await world.bind(await world.device("n"), "z");
    } else {
      for (const { item } of rounds)
        await owner.batch([
          { method: "obj_update", params: { item, set: { owner: n.id } } },
          { method: "obj_update", params: { item, set: { owner: m.id } } },
        ]);
    }
    const check = async (c: ObjectivesClient) => {
      for (const round of rounds) {
        expect((await c.reviews(round.item)).reviews).toMatchObject([{ ...round, state: "dismissed", dismissal: "ineligible", used_version: null }]);
        await gated(c, round.item);
        const events = (await c.events(s.id, { item: round.item })).events.filter((e) => e.changes?.review);
        expect(events).toHaveLength(round.decision ? 3 : 2);
        expect(events.at(-1)).toMatchObject({ changes: { review: { to: { state: "dismissed", dismissal: "ineligible" } } } });
      }
    };
    await check(owner);
    if (cause === "incarnation") {
      await world.restart();
      const again = await world.member(m);
      await check(again);
      const pending = rounds[0]!;
      const fresh = await request(again, pending.item, n.id);
      expect(fresh.id).not.toBe(pending.id);
      await (await world.member(n)).reviewDecide(pending.item, fresh.id, "approved");
    }
  });
}

scenario("org", "P13 steward and space admin need independence or an audited policy change", async (world) => {
  const { owner, m, n, peer, third } = await world.team();
  const s = await space(third);
  await third.spaceMember({ space: s.id, principal: n.id, role: "admin" });
  for (const [candidate, admin] of [
    [m.id, owner],
    [n.id, peer],
  ] as const) {
    const item = await issue(third, s.id);
    const r = await request(third, item.id, candidate);
    await admin.reviewDecide(item.id, r.id, "approved");
    const own = await issue(admin, s.id);
    await exclude(third, own.id, candidate);
    await gated(admin, own.id);
    await refused(world.raw(admin, "obj_update", { item: own.id, set: { state: "done", bypass: true } }), "invalid_params");
  }
  const set = { settings: { review: { mode: "none" } } } as const;
  await refused(peer.spaceUpdate(s.id, set), "invalid_params");
  await peer.spaceUpdate(s.id, set, { reason: "End the requirement" });
  expect((await owner.events(s.id)).events.at(-1)).toMatchObject({
    actor: n.id,
    type: "space",
    changes: { review: { from: required, to: { mode: "none" } }, reason: { to: "End the requirement" } },
  });
});

scenario("org", "P14 foreign humans and agents are unknown even on an allowed contact", async (world, another) => {
  const remote = another();
  try {
    const { owner, n } = await world.team();
    const stranger = await remote.device("visitor");
    const other = await remote.bind(stranger, "far");
    if (world.relay !== "hosted") await world.contact(remote);
    const item = await issue(owner, (await space(owner)).id);
    await refused(owner.update(item.id, { agent: other.address("root") }), "not_found");
    await refused(owner.update(item.id, { owner: stranger.id }), "not_found");
    const note = "Only on this round";
    await request(owner, item.id, n.id, note);
    for (const candidate of [other.address(), other.address("root"), stranger.id, `${remote.account}/`]) {
      const error = await request(owner, item.id, candidate).then(
        () => null,
        (e) => e,
      );
      expect(error).toMatchObject({ data: { code: "not_found" } });
      hidden([error.message, error.data], note, "controller", "review_contributors", "tree", stranger.id);
    }
    expect((await owner.reviews(item.id)).reviews).toHaveLength(1);
  } finally {
    await remote.close();
  }
});

scenario("org", "P15 one human gets a warning and cannot self-complete", async (world) => {
  const m = await world.device("m");
  const owner = await world.member(m);
  const s = await space(owner);
  expect(s.settings.review).toEqual(required);
  expect((await owner.events(s.id)).events[0]!.summary).toContain("second human");
  const item = await issue(owner, s.id);
  await exclude(owner, item.id, m.id);
  await gated(owner, item.id);
});

scenario("org", "P16 partial, cyclic and truncated placement never establishes a root", async (world) => {
  const { owner, z } = await world.team();
  const { id } = await issue(owner, (await space(owner)).id);
  const broken = await world.invalidPlacement(
    z,
    { address: "me/partial", kind: "agent", presence: "online", incarnation: "partial.1" },
    agent("loop", { parent_ep: "other", depth: 1 }),
    agent("other", { parent_ep: "loop", depth: 1 }),
    agent("dangling", { parent_addr: "absent/parent" }),
    ...Array.from({ length: 36 }, (_, i) => agent(`deep${i}`, i ? { parent_ep: `deep${i - 1}`, depth: 1 } : {})),
  );
  for (const handle of ["partial", "loop", "other", "dangling", "deep35"]) await exclude(owner, id, broken.address(handle));
  await request(owner, id, z.address("root"));
});

scenario("org", "P16 independent approvals survive revocation and same-member rebinding", async (world) => {
  const { m, n, third, x, peer } = await world.team();
  const s = await space(third);
  const create = () => issue(third, s.id, { agent: x.address("worker") });
  const held = await create();
  const other = await create();
  const approve = async (id: string) => {
    const r = await request(third, id, n.id);
    return (await peer.reviewDecide(id, r.id, "approved")).review;
  };
  const approved = await approve(held.id);
  await world.revoke(x.device);
  expect((await third.reviews(held.id)).reviews).toEqual([approved]);
  await refused(request(third, other.id, x.address("root")), "not_found");
  await exclude(third, other.id, m.id);
  await approve(other.id);
  await world.bind(await world.device("m"), "x", [agent("worker")]);
  await exclude(third, other.id, m.id);
  await approve(other.id);
  expect((await third.update(held.id, { state: "done" })).state).toBe("done");
});

scenario("org", "P16 a revoked mirror retains its binder across restart", async (world) => {
  const { m, n, t, third, x } = await world.team();
  const s = await space(third);
  const cached = await issue(third, s.id, { agent: x.address("worker") });
  const uncached = await issue(third, s.id, { agent: x.address("root") });
  await world.revoke(x.device);
  await world.seed({ kind: "uncached", worker: uncached.agent! });
  for (const item of [cached, uncached]) await world.seed({ kind: "legacy", item: item.id, prior: t.id });
  await world.restart();
  const reader = await world.member(t);
  const peer = await world.member(n);
  for (const item of [cached, uncached]) {
    await exclude(reader, item.id, m.id);
    const round = await request(reader, item.id, n.id);
    await peer.reviewDecide(item.id, round.id, "approved");
  }
});

scenario("org", "P16 older unused and used approvals survive a missing machine", async (world) => {
  const { owner, m, n, peer, x } = await world.team();
  const s = await space(owner);
  const approved = async () => {
    const item = await issue(owner, s.id, { agent: x.address("worker") });
    const round = await request(owner, item.id, n.id);
    return (await peer.reviewDecide(item.id, round.id, "approved")).review;
  };
  const unused = await approved();
  const used = await approved();
  const { version } = await owner.update(used.item, { state: "done" });
  for (const { item } of [unused, used]) await world.seed({ kind: "legacy", item, prior: m.id });
  await world.seed({ kind: "unbound", machine: "x" }, x);
  await world.restart();
  const reader = await world.member(m);
  expect((await reader.reviews(unused.item)).reviews).toEqual([unused]);
  expect((await reader.update(unused.item, { state: "done" })).state).toBe("done");
  expect(await reader.get(used.item)).toMatchObject({ state: "done", version });
  expect((await reader.reviews(used.item)).reviews).toMatchObject([{ id: used.id, state: "approved", used_version: version, dismissal: null }]);
});

scenario("org", "P16 a direct claimant survives leave and restart for contributions only", async (world) => {
  const { owner, m, n, t } = await world.team();
  const direct = await world.session(n, { machine: "direct", claim: { handle: "lead", harness: "cli" } });
  const agent = `${world.account}/direct/lead`;
  const s = await space(owner);
  const held = await issue(owner, s.id, { agent });
  await direct.client.call("leave", {});
  await world.restart();
  const reader = await world.member(m);
  const third = await world.member(t);
  for (const item of [held, await issue(reader, s.id, { agent })]) {
    await exclude(reader, item.id, agent, n.id);
    const round = await request(reader, item.id, t.id);
    await third.reviewDecide(item.id, round.id, "approved");
  }
  await exclude(reader, (await issue(reader, s.id)).id, agent);
});

scenario("org", "P16 bridge adoption retains the offline direct claimant", async (world) => {
  const { owner, n, t } = await world.team();
  const direct = await world.session(n, { machine: "direct", claim: { handle: "lead", harness: "cli" } });
  const agent = `${world.account}/direct/lead`;
  const s = await space(owner);
  const held = await issue(owner, s.id, { agent });
  await direct.socket.close();
  await world.session(n, { machine: "direct", bridge: true, objectives: true });
  await exclude(owner, (await issue(owner, s.id)).id, agent);
  for (const item of [held, await issue(owner, s.id, { agent })]) {
    await exclude(owner, item.id, n.id);
    await request(owner, item.id, t.id);
  }
});

scenario("org", "P16 machine reuse alone cannot transfer a direct claim", async (world) => {
  const { m, n, t, third } = await world.team();
  const s = await space(third);
  const first = await world.device("n");
  const hello = (handle: string) => ({ machine: "desk2", claim: { handle, harness: "cli" } });
  await world.session(first, hello("lead"));
  const agent = `${world.account}/desk2/lead`;
  const held = await issue(third, s.id, { agent });
  await world.revoke(first);
  await world.seed({ kind: "legacy", item: held.id, prior: t.id });
  await exclude(third, held.id, n.id);
  await request(third, held.id, m.id);
  await world.session(m, hello("other"));
  const item = await issue(third, s.id, { agent });
  await exclude(third, item.id, n.id);
  const pending = await request(third, item.id, m.id);
  await world.session(m, hello("lead"));
  expect((await third.reviews(item.id)).reviews).toMatchObject([{ id: pending.id, dismissal: "ineligible" }]);
  await exclude(third, item.id, m.id, n.id);
  await request(third, item.id, (await world.device("fourth")).id);
});

scenario("org", "P16 a purged creator and last agent leave their controller excluded", async (world) => {
  const { m, n, x, third } = await world.team();
  const s = await space(third);
  const item = await issue(x.as("worker"), s.id, { agent: "me" });
  const released = await third.update(item.id, { agent: null });
  expect(released).toMatchObject({ creator: item.agent, last_agent: item.agent });
  await world.seed({ kind: "purged", worker: item.agent! }, x);
  await refused(request(third, item.id, item.agent!), "not_found");
  await exclude(third, item.id, m.id);
  await request(third, item.id, n.id);
});

scenario("org", "P16 a departed owner stays excluded after rejoining", async (world) => {
  const { owner, m, n, t } = await world.team();
  const item = await issue(owner, (await space(owner)).id, { owner: n.id });
  await world.membership(n, null);
  await refused(request(owner, item.id, n.id), "not_found");
  await world.seed({ kind: "legacy", item: item.id, prior: m.id });
  await request(owner, item.id, t.id);
  await owner.update(item.id, { owner: null });
  await world.membership(n, "member");
  await exclude(owner, item.id, n.id);
  await request(owner, item.id, t.id);
});

scenario("org", "P16 an incoming local agent without proof blocks approval", async (world) => {
  const { owner, x, t } = await world.team();
  const s = await space(owner);
  const source = await issue(owner, s.id, { agent: x.address("worker") });
  const item = await issue(owner, s.id);
  await world.seed({ kind: "unproven", worker: source.agent! }, x);
  await owner.update(item.id, { agent: source.agent });
  for (const release of [false, true]) {
    if (release) await owner.update(item.id, { agent: null });
    await expect(request(owner, item.id, t.id)).rejects.toMatchObject({
      data: { code: "scope_refused", reason: "review_ineligible" },
      message: expect.stringContaining("A contributor to this item could not be identified, so it cannot be approved. Open a new item for this work."),
    });
    expect((await owner.reviews(item.id)).reviews).toEqual([]);
  }
  await owner.update(source.id, { agent: null });
  await request(owner, source.id, t.id);
});

for (const loss of ["revoked", "missing"]) {
  scenario(
    "hub-only",
    `P16 a ${loss} machine cannot write contributor history`,
    async (world) => {
      const { third: owner, n, x } = await world.team();
      if (!(x instanceof Bridge)) throw new Error("Requires an embedded bridge");
      const s = await space(owner, { ...required, default_reviewer: n.id });
      await x.mirror(agent("child", { parent_ep: "worker", tree: "worker", depth: 1 }));
      const { id: item } = await issue(owner, s.id, { agent: x.address("worker"), state: "in_progress" });
      const free = await issue(owner, s.id);
      const worker = x.as("worker");
      const { embedded } = world;
      const grant = {
        binding: embedded.binding("x"),
        op_id: `g_${Date.now()}_${"a".repeat(32)}`,
        from: "worker",
        from_holder: "worker",
        child: "child",
        child_holder: "child",
        objective: { item },
        title: "Work",
      };
      const create = { method: "obj_create", params: { space: s.id, kind: "issue", title: "Work" } };
      const ops = [
        { method: "obj_put", params: { item, type: "comment", kind: "handback", body: "Ready" } },
        { method: "obj_update", params: { item, set: { state: "in_review" } } },
        { method: "obj_release", params: { agent: "me", to: "parent" } },
      ];
      const pin = await pins(owner, item);
      const before = embedded.contributors();
      if (loss === "revoked") await world.revoke(x.device);
      else await world.seed({ kind: "unbound", machine: "x" });
      expect(x.closeCode).toBe(loss === "revoked" ? 1008 : undefined);
      expect(embedded.contributors()).toEqual(before);
      for (const call of [
        () => worker.call(create.method, create.params),
        () => worker.batch([create]),
        () => worker.update(free.id, { agent: "me" }),
        () => worker.update(item, { agent: x.address("child") }),
        () => worker.claim(free.id),
        () => worker.release("me", "none"),
        () => worker.reviewRequest(item, n.id, pin),
        () => worker.batch(ops),
        () => worker.call("obj_put", { type: "comment", item, body: "Comment" }),
        async () => result(await x.socket.call("bridge_grant_map", grant)),
      ]) {
        const count = embedded.actions.length;
        if (loss === "revoked") await expect(call()).rejects.toThrow("No response to");
        else await refused(call(), "unauthorized");
        expect(embedded.actions.slice(count)).toMatchObject([{ code: "unauthorized" }]);
        expect(embedded.contributors()).toEqual(before);
      }
      expect(await owner.get(item)).toMatchObject({ state: "in_progress", comments_count: 0 });
      expect(await pins(owner, item)).toEqual(pin);
      await request(owner, item, n.id);
    },
    embeddedOnly,
  );
}

scenario("org", "P16 first successful review seeds legacy holders and retains prior ids", async (world) => {
  const { owner, m, n, t, z, third } = await world.team();
  const prior = await world.device("prior");
  const eligible = await world.device("eligible");
  const item = await issue(third, (await space(owner)).id, { owner: m.id, agent: z.address("root") });
  await world.seed({ kind: "legacy", item: item.id, prior: prior.id });
  await exclude(owner, item.id, t.id, n.id, prior.id);
  await request(owner, item.id, eligible.id);
  await owner.update(item.id, { owner: null, agent: null });
  await world.retire("z", m);
  await exclude(owner, item.id, t.id, n.id, prior.id);
});

scenario("org", "Approval pins material, is consumed once and stays used after reopen", async (world) => {
  const { owner, n, peer } = await world.team();
  const s = await space(owner);
  const { id } = await issue(owner, s.id);
  const url = "https://example.invalid/pr/1";
  await owner.link(id, url, { kind: "pr", meta: { sha: "abc" } });
  const first = await request(owner, id, n.id);
  await peer.reviewDecide(id, first.id, "approved");
  await owner.link(id, url, { kind: "pr", meta: { sha: "def" } });
  expect((await owner.reviews(id)).reviews[0]).toMatchObject({ state: "dismissed", dismissal: "material_changed" });
  await gated(owner, id);
  const r = await request(owner, id, n.id);
  const vote = () => peer.reviewDecide(id, r.id, "approved", { client_id: "vote", comment: "Ready" });
  const decision = await vote();
  await owner.link(id, url, { kind: "pr", meta: { sha: "def", checks: "pass" } });
  const changed = await owner.update(id, { priority: 1 });
  await refused(owner.update(id, { state: "done", priority: 1 }), "invalid_params");
  const close = () => owner.update(id, { state: "done" }, { if_version: changed.version, client_id: "finish" });
  const done = await close();
  expect(done.state_category).toBe("completed");
  expect(await close()).toEqual(done);
  expect((await owner.reviews(id)).reviews[0]).toMatchObject({ id: r.id, state: "approved", used_version: done.version });
  await owner.update(id, { state: "todo" });
  expect(await vote()).toEqual(decision);
  await refused(peer.reviewDecide(id, r.id, "approved"), "scope_refused", "review_stale");
  await gated(owner, id);
  expect((await peer.items({ space: s.id, filter: "review:none reviewer:null" })).items.map((i) => i.id)).toEqual([id]);
  expect((await peer.items({ space: s.id, filter: "reviewer:me" })).items).toEqual([]);
  const events = (await owner.events(s.id, { item: id })).events.filter((e) => e.changes?.review);
  expect(events).toHaveLength(6);
  expect(events.at(-1)).toMatchObject({ type: "updated", record: null, changes: { review: { to: { id: r.id, used_version: done.version } } } });
});

scenario("org", "Replacement, idempotency and newest-first history with reauthorization", async (world) => {
  const { owner, n, t, peer, third } = await world.team();
  const s = await space(owner, required, "private");
  for (const principal of [n.id, t.id]) await owner.spaceMember({ space: s.id, principal, role: "member" });
  const { id } = await issue(owner, s.id);
  const other = await issue(owner, s.id);
  const params = { ...(await pins(owner, id)), client_id: "request", request_note: "First note" };
  const first = await owner.reviewRequest(id, n.id, params);
  await exclude(owner, id, "me");
  expect((await peer.reviews(id)).reviews).toEqual([first.review]);
  const next = await request(owner, id, t.id, "Next note");
  await refused(peer.reviewDecide(id, first.review.id, "approved"), "scope_refused", "review_stale");
  expect(await owner.reviewRequest(id, n.id, params)).toEqual(first);
  await refused(owner.reviewRequest(id, t.id, params), "invalid_params");
  await third.reviewDecide(id, next.id, "approved");
  const head = await peer.reviews(id, { limit: 1 });
  expect(head.reviews).toMatchObject([{ id: next.id, state: "approved", request_note: "Next note" }]);
  expect(head.cursor).toBeString();
  const tail = await peer.reviews(id, { limit: 1, cursor: head.cursor });
  expect(tail).toMatchObject({
    latest_id: next.id,
    cursor: null,
    version: head.version,
    material: head.material,
    reviews: [{ id: first.review.id, state: "dismissed", dismissal: "replaced", request_note: "First note" }],
  });
  await refused(peer.reviews(other.id, { cursor: head.cursor }), "invalid_params");
  expect(await third.reviews(id)).toEqual(await owner.reviews(id));
  await owner.spaceMember({ space: s.id, principal: n.id, remove: true });
  await refused(peer.reviews(id, { cursor: head.cursor }), "not_found");
});

scenario("org", "Peer queue precedes owner decisions, binds paging and uses exact me", async (world) => {
  const { owner, n, z, peer } = await world.team();
  const s = await space(owner);
  for (let i = 0; i < 2; i++) await issue(owner, s.id, { owner: n.id, state: "in_review", priority: 1 });
  const { id } = await issue(owner, s.id);
  await request(owner, id, n.id);
  expect((await peer.inbox()).notifications.find((row) => row.item.id === id)).toMatchObject({ reason: "assigned" });
  await peer.inboxMark({ all: true, archived: true });
  const query = { space: s.id, view: "decisions", reviews: true, limit: 1, count: true };
  const page = await peer.items(query);
  expect(page.total).toBe(3);
  expect(page.items).toMatchObject([{ id, decision_reason: "peer_review" }]);
  expect((await peer.items({ ...query, cursor: page.cursor })).items[0]!.decision_reason).toBe("review");
  await refused(peer.items({ ...query, reviews: false, cursor: page.cursor }), "invalid_params");
  expect((await z.as("root").items(query)).total).toBe(0);
  expect((await peer.items({ space: s.id, filter: "reviewer:me" })).items.map((i) => i.id)).toEqual([id]);
  expect((await z.as("root").items({ space: s.id, filter: "reviewer:me" })).items).toEqual([]);
  expect((await peer.context(id, { reviews: true })).reason).toBe("peer_review");
});

scenario("org", "Concurrent requests and versioned closes each have one winner", async (world) => {
  const { owner, n, t, peer, third, x } = await world.team();
  const s = await space(owner);
  const { id } = await issue(owner, s.id);
  const pin = await pins(owner, id);
  const attempts = await Promise.allSettled([owner.reviewRequest(id, n.id, pin), x.as().reviewRequest(id, t.id, pin)]);
  expect(attempts.filter((a) => a.status === "fulfilled")).toHaveLength(1);
  expect(attempts.find((a) => a.status === "rejected")).toMatchObject({ reason: { data: { code: "scope_refused", reason: "review_stale" } } });
  const { reviews, version } = await owner.reviews(id);
  expect(reviews).toHaveLength(1);
  const r = reviews[0]!;
  await (r.reviewer === n.id ? peer : third).reviewDecide(id, r.id, "approved");
  const closes = await Promise.allSettled([owner, x.as()].map((c) => c.update(id, { state: "done" }, { if_version: version })));
  expect(closes.filter((a) => a.status === "fulfilled")).toHaveLength(1);
  expect(closes.find((a) => a.status === "rejected")).toMatchObject({ reason: { data: { code: "conflict", version: version + 1 } } });
  expect((await owner.reviews(id)).reviews[0]!.used_version).toBe(version + 1);
  expect((await owner.events(s.id, { item: id })).events.filter((e) => e.changes?.review)).toHaveLength(3);
});

for (const excluded of [false, true])
  scenario("org", `Hand-back ${excluded ? "keeps an excluded-default notice" : "pins the default after release"} and replays once`, async (world) => {
    const { owner, m, n, x, peer } = await world.team();
    const s = await space(owner, { ...required, default_reviewer: excluded ? m.id : n.id });
    const item = await issue(owner, s.id, { agent: x.address("worker"), state: "in_progress" });
    const ops = [
      { method: "obj_put", params: { type: "comment", kind: "handback", item: item.id, body: "Ready" } },
      { method: "obj_put", params: { type: "link", item: "$0.item", url: "https://example.invalid/result" } },
      { method: "obj_update", params: { item: "$1.item", set: { state: "in_review" } } },
      { method: "obj_release", params: { agent: item.agent, to: "parent" } },
    ];
    const worker = x.as("worker");
    await refused(worker.batch([...ops, { method: "obj_create", params: { space: s.id, kind: "unknown" } }]), "invalid_params");
    expect(await owner.get(item.id)).toMatchObject({ agent: item.agent, version: item.version, comments_count: 0, links_count: 0 });
    expect((await owner.reviews(item.id)).reviews).toEqual([]);
    const batch = () => worker.batch(ops, "return");
    const answer = await batch();
    const events = await owner.events(s.id);
    expect(await batch()).toEqual(answer);
    expect(await owner.events(s.id)).toEqual(events);
    const body = excluded ? "Ready\n\nA reviewer must be named." : "Ready";
    expect(answer.results[0]).toMatchObject({ body });
    expect((await owner.records("comment", { item: item.id })).records).toMatchObject([{ body }]);
    expect(await owner.get(item.id)).toMatchObject({ agent: null, last_agent: item.agent, state: "in_review", links_count: 1 });
    const { reviews, version, material } = await owner.reviews(item.id);
    if (excluded) expect(reviews).toEqual([]);
    else {
      expect(reviews).toMatchObject([{ reviewer: n.id, requested_by: item.agent, state: "requested", version, material }]);
      expect((await peer.reviewDecide(item.id, reviews[0]!.id, "changes_requested", { comment: "Revise" })).wake).toEqual({
        target: item.agent,
        outcome: "live",
      });
    }
  });

for (const [presence, outcome] of [
  ["online", "live"],
  ["idle", "waking"],
  ["offline", "queued"],
  ["missing", "fresh"],
] as const)
  scenario("hub-only", `Send-back dispatches ${outcome} once and throttles a repeat`, async (world) => {
    const { owner, n, peer, x } = await world.team();
    const s = await space(owner);
    if (presence !== "missing")
      await x.mirror(agent("worker", { presence, last_seen: new Date(Date.now() - (presence === "idle" ? 600000 : 0)).toISOString() }));
    const item = await issue(owner, s.id, {
      state: presence === "online" ? "in_progress" : "in_review",
      agent: presence === "missing" ? null : x.address("worker"),
    });
    const r = await request(owner, item.id, n.id);
    await refused(peer.reviewDecide(item.id, r.id, "changes_requested"), "invalid_params");
    const send = () => peer.reviewDecide(item.id, r.id, "changes_requested", { comment: "Please revise", client_id: "return" });
    const answer = await send();
    expect(answer.wake).toEqual({ target: item.agent, outcome });
    expect(await send()).toEqual(answer);
    expect(await owner.get(item.id)).toMatchObject({ agent: item.agent, owner: item.owner, state: "in_progress" });
    const after = (await owner.events(s.id, { item: item.id, after: r.request_seq })).events;
    expect(after.map((e) => e.type)).toEqual(presence === "online" ? ["updated", "woke"] : ["updated", "state", "woke"]);
    expect(after.at(-1)).toMatchObject({ actor: n.id, changes: { wake: { to: { reason: "sent_back", target: item.agent, outcome } } } });
    const again = await request(owner, item.id, n.id);
    expect((await peer.reviewDecide(item.id, again.id, "changes_requested", { comment: "Again" })).wake).toEqual({ target: item.agent, outcome: "throttled" });
    if (presence !== "missing") {
      const wakes = () => x.deliveries().filter((d) => d.message.obj?.item === item.id && d.message.obj.type === "woke");
      await waitFor(() => wakes().length, "send-back delivery");
      expect(wakes()).toHaveLength(1);
    }
  });

scenario("org", "Send-back skips revoked delivery and chooses the first eligible started state", async (world) => {
  const { owner, n, peer, x } = await world.team();
  const s = await space(owner, required, "private");
  await owner.spaceMember({ space: s.id, principal: n.id, role: "admin" });
  await owner.spaceMember({ space: s.id, principal: x.address("worker"), role: "member" });
  await owner.put("state", { space: s.id, id: "in_progress", needs_human: true });
  const next = await owner.put("state", { space: s.id, name: "Revising", category: "started", needs_human: false });
  const item = await issue(owner, s.id, { state: "in_review", agent: x.address("worker") });
  const r = await request(owner, item.id, n.id);
  const ops = [
    { method: "obj_review_decide", params: { item: item.id, review: r.id, decision: "changes_requested", comment: "Revise", client_id: "skip" } },
    { method: "obj_space_member", params: { space: s.id, principal: item.agent, remove: true } },
  ];
  const batch = await peer.batch(ops, "skip-batch");
  expect(batch.results[0]).toMatchObject({ wake: { target: item.agent, outcome: "skipped" }, review: { state: "changes_requested" } });
  expect(await peer.batch(ops, "skip-batch")).toEqual(batch);
  expect((await owner.get(item.id)).state).toBe(next.id);
  expect(x.deliveries().filter((d) => d.message.obj?.type === "woke")).toEqual([]);
});

scenario("hub-only", "B1 binding survives spoofed inputs and an obsolete bridge cannot vote", async (world) => {
  const { m, n, owner, x, z } = await world.team();
  const item = await issue(owner, (await space(owner)).id, { agent: x.address("worker") });
  const r = await request(owner, item.id, z.address("root"));
  const vote = { item: item.id, review: r.id, decision: "approved" };
  await x.mirror(agent("root", { address: z.address("root") }));
  await refused(x.as("root").call("obj_review_decide", vote));
  await refused(x.as("z/root").call("obj_review_decide", vote), "invalid_params");
  await refused(x.mirror(agent("root", { parent_addr: "other/z/root" })), "invalid_params");
  await x.mirror(agent("root", { parent_addr: "z/root" }));
  await exclude(owner, item.id, x.address("root"));
  const direct = await world.session(m, { machine: "direct", claim: { handle: "lead", harness: "cli" } });
  const human = await world.session(m, { machine: "z", human: true, tty: true });
  for (const c of [direct.client, human.client, owner]) {
    for (const field of ["controller", "principal", "binding", "steward"])
      await refused(c.call("obj_review_decide", { ...vote, [field]: n.id }), "invalid_params");
    await refused(c.call("obj_review_decide", vote));
  }
  await exclude(owner, item.id, `${world.account}/direct/lead`);
  await refused(owner.call("obj_review_request", { item: item.id, reviewer: n.id, ...(await pins(owner, item.id)), controller: n.id }), "invalid_params");
  expect((await owner.reviews(item.id)).reviews).toEqual([r]);
  await world.rebind(z, m, m);
  await waitFor(() => z.closeCode !== undefined, "old bridge closed");
  if (world.adapter === "in-process") {
    await expect(z.as("root").call("obj_review_decide", vote)).rejects.toThrow("No response to obj_forward");
    await expect(z.mirror(agent("obsolete"))).rejects.toThrow("No response to mirror");
  }
  expect((await owner.reviews(item.id)).reviews).toMatchObject([{ id: r.id, state: "dismissed", dismissal: "ineligible", decision: null }]);
  await refused(request(owner, item.id, z.address("obsolete")), "not_found");
});

scenario("hub-only", "B2 revoke before replay and wake, including queued delivery on relink", async (world) => {
  const { owner, n, z, peer } = await world.team();
  const s = await space(owner, required, "private");
  for (const principal of [n.id, z.address("root")]) await owner.spaceMember({ space: s.id, principal, role: "member" });
  const item = await issue(owner, s.id);
  const note = "Private request text";
  const comment = "Private verdict text";
  const r = await request(owner, item.id, n.id, note);
  const approve = () => peer.reviewDecide(item.id, r.id, "approved", { comment, client_id: "decision" });
  expect((await approve()).review.comment).toBe(comment);
  const frames = await world.dashboard(n);
  const publicSpace = await space(owner);
  await z.close();
  const sentinel = await issue(owner, publicSpace.id, { agent: z.address("root") });
  const pending = await request(owner, item.id, z.address("root"), note);
  await waitFor(() => JSON.stringify(frames).includes(pending.id), "request on dashboard");
  hidden(frames, note, comment);
  await owner.spaceMember({ space: s.id, principal: n.id, remove: true });
  await owner.spaceMember({ space: s.id, principal: z.address("root"), remove: true });
  await refused(approve(), "not_found");
  await refused(peer.reviews(item.id), "not_found");
  await refused(peer.context(item.id, { reviews: true }), "not_found");
  await refused(peer.events(s.id), "not_found");
  await refused(peer.call("obj_subscribe", { topic: `${world.account}/#obj.${s.slug}.1`, replay: true }), "not_found");
  const relink = await world.bind(n, "z");
  const agentReader = relink.as("root");
  await refused(agentReader.reviews(item.id), "not_found");
  hidden([await peer.inbox(), await agentReader.inbox(), relink.deliveries()], item.id, note, comment, pending.id);
  expect((await owner.reviews(item.id)).reviews[0]).toMatchObject({ state: "dismissed", dismissal: "ineligible" });

  await waitFor(() => relink.deliveries().some((d) => d.message.obj?.item === sentinel.id), "authorized delivery after relink");
  hidden(z.deliveries(), sentinel.id, pending.id);
  await waitFor(() => JSON.stringify(frames).includes(sentinel.id), "authorized dashboard event");
  hidden(relink.deliveries(), item.id, note, comment);
  hidden(
    frames.filter((f) => f.type === "obj" && Number(f.seq) > pending.request_seq),
    pending.id,
    note,
    comment,
  );
});

scenario("hub-only", "B2 organization removal stops dashboard review events and agent access", async (world) => {
  const { owner, m, n, z } = await world.team();
  const s = await space(owner);
  const item = await issue(owner, s.id);
  const frames = await world.dashboard(n);
  const retained = await world.dashboard(m);
  const r = await request(owner, item.id, z.address("root"), "Restricted request");
  await waitFor(() => JSON.stringify(frames).includes(r.id), "visible request before removal");
  await world.membership(n, null);
  await owner.update(item.id, { title: "After departure" });
  expect((await owner.reviews(item.id)).reviews[0]).toMatchObject({ dismissal: "ineligible" });
  await waitFor(
    () => JSON.stringify(retained).includes("After departure") || retained.some((f) => f.type === "obj" && Number(f.seq) > r.request_seq),
    "event after org removal",
  );
  if (z.closeCode === undefined) await refused(z.as("root").reviews(item.id), "not_found");
  hidden(
    frames.filter((f) => f.type === "obj" && Number(f.seq) > r.request_seq),
    r.id,
    item.id,
    "After departure",
  );
});

scenario("org", "B3 split readers on one bridge get separate relations, notes and events", async (world) => {
  const { owner, m, n, z } = await world.team();
  const s = await space(owner, required, "private");
  const secret = await space(owner, required, "private");
  for (const principal of [n.id, z.address("root"), z.address("peer")]) await owner.spaceMember({ space: s.id, principal, role: "member" });
  await owner.spaceMember({ space: secret.id, principal: z.address("peer"), role: "member" });
  const item = await issue(owner, s.id);
  const other = await issue(owner, secret.id, { title: "Restricted neighbor" });
  const limited = z.as("root");
  const full = z.as("peer");
  const a = await world.dashboard(n);
  const b = await world.dashboard(m);
  await owner.relate(item.id, "blocks", other.id);
  const r = await request(owner, item.id, z.address("root"), "Review note only");
  await limited.reviewDecide(item.id, r.id, "approved", { comment: "Verdict only" });
  const replay = async (c: ObjectivesClient) => {
    const topic = `${world.account}/#obj.${s.slug}.1`;
    const result = await world.subscribeItem(c, topic);
    expect(result.events).toContainEqual(expect.objectContaining({ item: item.id, type: "related" }));
    if (world.adapter === "bridge") expect(result).toMatchObject({ topic, replayed: result.events!.length });
    return result;
  };
  const view = async (c: ObjectivesClient) => [
    await c.get(item.id, ["relations", "events"], { reviews: true }),
    await c.events(s.id, { item: item.id }),
    await replay(c),
    await c.context(item.id, { reviews: true }),
    await c.items({ space: s.id, reviews: true }),
    await c.inbox(),
  ];
  const restricted = await view(limited);
  const permitted = await view(full);
  expect(JSON.stringify(restricted)).toContain('"hidden":true');
  expect(JSON.stringify(restricted)).toContain("an item you can't see");
  expect(JSON.stringify(permitted)).toContain(other.id);
  await waitFor(() => [a, b].every((frames) => JSON.stringify(frames).includes(r.id)), "both rendered dashboards");
  expect(JSON.stringify(b)).toContain(other.id);
  expect(JSON.stringify(a)).toContain('"hidden":true');
  hidden([restricted, a, z.deliveries().filter((d) => d.endpoint === "z/root")], other.id, other.short_id, other.title, other.address);
  hidden([restricted, permitted, a, b, z.deliveries()], "Review note only", "Verdict only", "review_contributors", "reviewer_controller");
  expect((await limited.reviews(item.id)).reviews[0]).toMatchObject({ request_note: "Review note only", comment: "Verdict only" });
  await owner.spaceMember({ space: s.id, principal: z.address("root"), remove: true });
  await refused(limited.reviews(item.id), "not_found");
  expect((await full.reviews(item.id)).reviews[0]!.state).toBe("dismissed");
});

scenario("org", "Host write rollback leaves no round, verdict, wake, consumption or publication", async (world) => {
  const { owner, m, z, x } = await world.team();
  const s = await space(owner);
  const item = await issue(owner, s.id, { agent: x.address("worker"), state: "in_review" });
  const frames = await world.dashboard(m);
  const root = z.as("root");
  const snapshot = async () => [await owner.get(item.id), await owner.reviews(item.id), await owner.events(s.id), await root.inbox(), await owner.inbox()];
  const clean = async (call: () => Promise<unknown>) => {
    const before = await snapshot();
    await refused(call(), "unavailable");
    expect(await snapshot()).toEqual(before);
  };
  await clean(() => request(owner, item.id, z.address("root"), marker));
  const r = await request(owner, item.id, z.address("root"));
  await waitFor(() => z.deliveries().some((d) => d.message.obj?.item === item.id), "request delivery");
  await clean(() => root.reviewDecide(item.id, r.id, "changes_requested", { comment: marker, client_id: "vote" }));
  await root.reviewDecide(item.id, r.id, "approved", { client_id: "vote" });
  await clean(() =>
    owner.batch(
      [
        { method: "obj_update", params: { item: item.id, set: { state: "done" } } },
        { method: "obj_put", params: { type: "comment", item: item.id, body: marker } },
      ],
      "consume",
    ),
  );
  const done = await owner.update(item.id, { state: "done" });
  const events = (await owner.events(s.id, { item: item.id })).events.filter((e) => e.changes?.review);
  expect(events).toHaveLength(3);
  expect(events.at(-1)).toMatchObject({ changes: { review: { to: { used_version: done.version } } } });
  await waitFor(() => frames.some((f) => f.seq === events.at(-1)!.seq), "committed use");
  expect(frames.filter((f) => f.type === "obj" && JSON.stringify(f).includes(r.id))).toHaveLength(3);
  expect(x.deliveries().filter((d) => d.message.obj?.type === "woke")).toEqual([]);
  hidden([frames, x.deliveries(), z.deliveries()], marker);
});

scenario(
  "personal",
  "P15 personal account binds mb_0 and warns before requiring review",
  async (_, another) => {
    const world = another(true);
    try {
      const device = await world.device("0");
      const c = await world.member(device);
      const s = await space(c);
      expect(s.created_by).toBe("mb_0");
      expect((await c.events(s.id)).events[0]!.summary).toContain("second human");
      const bridge = await world.bind(device, "solo");
      const item = await issue(c, s.id, { agent: bridge.address("root") });
      await exclude(c, item.id, "mb_0", bridge.address(), bridge.address("root"));
      await gated(c, item.id);
    } finally {
      await world.close();
    }
  },
  embeddedOnly,
);

scenario(
  "hub-only",
  "B1 holder replacement during a directory read invalidates an in-flight vote",
  async (world) => {
    const { owner, z } = await world.team();
    const item = await issue(owner, (await space(owner)).id);
    const r = await request(owner, item.id, z.address("root"));
    const { waiting, resume } = world.pauseDirectory();
    const vote = z.as("root").reviewDecide(item.id, r.id, "approved");
    await waiting;
    try {
      await z.mirror(agent("root", { incarnation: "new.2" }));
    } finally {
      resume();
    }
    await expect(vote).rejects.toMatchObject({ data: { code: expect.stringMatching(/^(unauthorized|unavailable)$/) } });
    expect((await owner.reviews(item.id)).reviews[0]!.decision).toBeNull();
  },
  embeddedOnly,
);

scenario(
  "hub-only",
  "B2 held dashboard publication rechecks readers before retry",
  async (world) => {
    const { owner, m, n } = await world.team();
    const s = await space(owner, required, "private");
    await world.membership(n, "admin");
    const item = await issue(owner, s.id);
    const retained = await world.dashboard(m);
    const removed = await world.dashboard(n);
    world.holdDashboard(true);
    const r = await request(owner, item.id, n.id, "Unpublished note");
    expect(retained).toEqual([]);
    expect(removed).toEqual([]);
    await world.membership(n, "member");
    world.holdDashboard(false);
    await owner.reviews(item.id);
    expect(retained.filter((frame) => frame.seq === r.request_seq)).toHaveLength(1);
    hidden(removed, r.id, item.id, "Unpublished note");
    hidden(retained, "Unpublished note");
  },
  embeddedOnly,
);
