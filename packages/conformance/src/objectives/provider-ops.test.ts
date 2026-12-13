import { afterEach, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HttpObjectivesProvider, type ObjProviderCaller } from "@scp-dev/core";
import { objProviderSecret, objProviderUrl, objTargets } from "../environment";
import { startReferenceProvider } from "./reference-provider";

const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup();
});

const system: ObjProviderCaller = { principal: "system", kind: "human", name: "host", steward: true, read_only: false };
type Plan = { op_id: string; expires_at: string; state: string; result: { duplicate?: boolean; ask: { id: string } } };

for (const target of (objTargets ?? "provider").split(",").filter((t) => t === "provider" || t === "provider-url"))
  test(`a lost plan, double finish and replay keep one authorized ask [${target}]`, async () => {
    const own = target === "provider" ? startReferenceProvider({ secret: crypto.randomUUID(), providerOps: true }) : null;
    if (own) cleanups.push(() => own.stop());
    let lost: Plan | undefined;
    const provider = new HttpObjectivesProvider({
      url: own?.url ?? objProviderUrl!,
      secret: () => own?.secret ?? objProviderSecret!,
      fetch: (async (input: string, init: RequestInit) => {
        const response = await fetch(input, init);
        if (!lost && input.endsWith("/rpc") && JSON.parse(String(init.body)).method === "provider_send") {
          lost = ((await response.json()) as { result: Plan }).result;
          throw new Error("plan response lost");
        }
        return response;
      }) as unknown as typeof fetch,
    });
    const suffix = crypto.randomUUID().slice(0, 8);
    const human = { ...system, principal: `ep_owner${suffix}`, name: "owner" };
    const sender = { ...human, principal: `ep_reader${suffix}`, name: "reader", steward: false };
    const agent = `ep_agent${suffix}`;
    await provider.syncPrincipals([
      ...[human, sender].map((c) => ({ id: c.principal, kind: c.kind, name: c.name, steward: c.steward, address: `local/${c.name}` })),
      { id: agent, kind: "agent", name: "worker", address: "local/worker", steward: false },
    ]);
    const home = provider.providerOps()?.home;
    expect(home).toMatch(/^h_[0-9a-f]{32}$/);
    const space = `ops-${suffix}`;
    const call = (method: string, params: Record<string, unknown>) => provider.call(human, method, params);
    await call("obj_space_create", { slug: space, key: `P${suffix.slice(0, 5).toUpperCase()}` });
    for (const principal of [sender.principal, agent]) await call("obj_space_member", { space, principal, role: "member" });
    const { id: item } = (await call("obj_create", { space, kind: "issue", title: "work", agent })) as { id: string };
    const params = { item, text: "ready?", client_id: `ask-${suffix}` };
    const send = (text = params.text) => provider.call(sender, "provider_send", { home, method: "obj_ask", params: { ...params, text } }) as Promise<Plan>;
    await expect(send()).rejects.toMatchObject({ code: "unavailable" });
    expect(lost).toMatchObject({ state: "planned", result: { send: { to: agent } } });
    const plan = await send();
    expect(plan).toMatchObject({ op_id: lost!.op_id, expires_at: lost!.expires_at, state: "planned", result: { duplicate: true, ask: lost!.result.ask } });
    const result = { ask: plan.result.ask, answer: null, message: "msg_1", pending: true };
    const finish = { home, caller: sender.principal, key: params.client_id, expected_op: plan.op_id, result };
    await expect(call("provider_idem_store", finish)).rejects.toMatchObject({ code: "unauthorized" });
    for (let n = 0; n < 2; n++) expect(await provider.call(system, "provider_idem_store", finish)).toEqual({ status: "stored" });
    expect(await send()).toEqual({ op_id: plan.op_id, expires_at: plan.expires_at, state: "stored", result: { ...result, duplicate: true } });
    await expect(send("changed")).rejects.toMatchObject({ code: "invalid_params" });
    expect(await provider.call(sender, "obj_ask", params)).toEqual({ ...result, duplicate: true });
    const comments = (await call("obj_records", { type: "comment", item })) as { records: { id: string }[] };
    expect(comments.records.map((c) => c.id)).toEqual([plan.result.ask.id]);
    if (own) expect(own.db.query("SELECT * FROM obj_events WHERE type='asked'").all()).toHaveLength(1);
    const legacy = { ...params, client_id: `plain-${suffix}` };
    const plain = (await provider.call(sender, "obj_ask", legacy)) as { ask: { id: string } };
    expect(plain).not.toHaveProperty("op_id");
    const wrapped = () => provider.call(sender, "provider_send", { home, method: "obj_ask", params: legacy });
    expect(await wrapped()).toMatchObject({ state: "legacy", op_id: null, result: { ...plain, duplicate: true } });
    const oldResult = { ...result, ask: plain.ask, message: "msg_plain" };
    await provider.call(system, "obj_idem_store", { caller: sender.principal, key: legacy.client_id, result: oldResult });
    expect(await wrapped()).toMatchObject({ state: "legacy", op_id: null, result: { ...oldResult, duplicate: true } });
    await call("obj_space_member", { space, principal: sender.principal, remove: true });
    await expect(send()).rejects.toMatchObject({ code: "not_found" });
  });

test("the reference provider keeps its home across restarts and isolates stores", async () => {
  const dir = mkdtempSync(join(tmpdir(), "provider-home-"));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  const read = async (database: string) => {
    const ref = startReferenceProvider({ database, secret: "test", providerOps: true });
    try {
      const http = new HttpObjectivesProvider({ url: ref.url, secret: () => ref.secret });
      await http.start();
      return http.providerOps()!.home;
    } finally {
      ref.stop();
    }
  };
  const path = join(dir, "one");
  const home = await read(path);
  expect(await read(path)).toBe(home);
  expect(await read(join(dir, "two"))).not.toBe(home);
});
