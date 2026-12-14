import type { Envelope, SendResult } from "@scp-dev/core";
import type { HubWakeOptions } from "@scp-dev/hub";
import { ProcessTarget, waitFor } from "./targets";
import { Wire } from "./wire";

export const view = (handle: string, extra: object = {}) => ({
  address: `local/${handle}`,
  kind: "agent",
  harness: "cli",
  labels: {},
  presence: "online",
  tree: handle,
  parent_ep: null,
  parent_addr: null,
  depth: 0,
  ...extra,
});
export type Delivered = { seq: number; endpoint: string; message: Envelope };
export const delivered = (wire: Wire, id: string) =>
  waitFor(() => (wire.notifications("deliver") as Delivered[]).find((d) => d.message.id === id), "message delivery");
export const forward = (wire: Wire, to: string, extra: object = {}, from = "source") =>
  wire.result<SendResult>("forward", { from, params: { to, body: "hello", ...extra } });
type Run = (f: {
  target: ProcessTarget;
  connect: (account?: string) => Promise<Wire>;
  bridge: (account: string, machine: string, endpoints?: object[]) => Promise<Wire>;
}) => Promise<void>;

export async function scenario(
  name: string,
  run: Run,
  limits: Record<string, number> = {},
  wake: Partial<HubWakeOptions> = {},
  env: Record<string, string> = {},
) {
  const target = new ProcessTarget(name);
  try {
    await target.start(limits, wake, [], env);
    await scenarioOn(target, run);
  } finally {
    await target.stop();
  }
}

export async function scenarioOn(target: ProcessTarget, run: Run) {
  const sockets: Wire[] = [];
  const tokens = new Map<string, string>();
  const connect = async (account = "acme") => {
    let token = tokens.get(account);
    if (!token) {
      token = (await target.mint(account, "owner", { device: true })).token;
      tokens.set(account, token);
    }
    const wire = await Wire.connect(target.url, token);
    sockets.push(wire);
    return wire;
  };
  const errors: unknown[] = [];
  try {
    await run({
      target,
      connect,
      bridge: async (account, machine, endpoints = []) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      },
    });
  } catch (error) {
    errors.push(error);
  } finally {
    const results = await Promise.allSettled(sockets.map((wire) => wire.close()));
    errors.push(...results.filter((r) => r.status === "rejected").map((r) => r.reason));
  }
  if (errors.length === 1) throw errors[0];
  if (errors.length) throw new AggregateError(errors, "scenario failed");
}
