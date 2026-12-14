import { HttpObjectivesProvider, ObjectivesClient, type ObjTransport } from "@scp-dev/core";
import { BrokerTarget } from "../broker/target";
import { BrokerWire } from "../broker/wire";
import { objProviderSecret, objProviderUrl, objTargets, objToken, objUrl } from "../environment";
import { type ReferenceProvider, startReferenceProvider } from "./reference-provider";

export const targets = [
  ...new Set(
    (objTargets ?? "broker,broker-provider,provider")
      .split(",")
      .map((name) => name.trim())
      .filter(Boolean),
  ),
];

export const HUMAN = { principal: "ep_conformance_human", kind: "human", name: "human", steward: true, read_only: false } as const;

type Answer = { result?: unknown; error?: { message: string; data?: { code?: string } } };

export function result(frame: Answer) {
  if (frame.error) throw Object.assign(new Error(JSON.stringify(frame.error)), { code: frame.error.data?.code, data: frame.error.data });
  if (!("result" in frame)) throw new Error("Missing RPC result");
  return frame.result;
}

export async function httpTarget(base: string, token: string, provider = false) {
  const url = base.replace(/\/+$/, "") + (provider ? "" : "/v1/obj");
  const headers = { authorization: `Bearer ${token}` };
  const response = await fetch(url + (provider ? "/capabilities" : "/bootstrap"), { headers });
  if (!response.ok) throw new Error(`Capability probe failed (${response.status})`);
  const { capabilities: parts } = (await response.json()) as { capabilities: string[] };
  if (!Array.isArray(parts)) throw new Error("Missing capabilities");
  let id = 0;
  const raw: ObjTransport = async (method, params) => {
    const want = ++id;
    const res = await fetch(`${url}/rpc`, {
      method: "POST",
      headers: { ...headers, "content-type": "application/json", ...(provider ? { "x-scp-obj-caller": JSON.stringify(HUMAN) } : {}) },
      body: JSON.stringify({ jsonrpc: "2.0", id: want, method, params }),
    });
    if (!res.ok) throw new Error(`RPC failed (${res.status})`);
    const body = (await res.json()) as Answer & { jsonrpc: string; id: number };
    if (body.jsonrpc !== "2.0" || body.id !== want || "result" in body === "error" in body) throw new Error("Invalid RPC response");
    return result(body);
  };
  return {
    parts,
    raw,
    client: new ObjectivesClient(raw),
    ...(provider ? { host: () => new HttpObjectivesProvider({ url, secret: () => token }) } : {}),
  };
}

export type Connection = Awaited<ReturnType<typeof httpTarget>> & {
  db?: ReferenceProvider["db"];
  close(): Promise<void>;
};

export async function connectTarget(target: string, checked = false, now = Date.now): Promise<Connection> {
  const cleanups: (() => void | Promise<void>)[] = [];
  const close = async () => {
    for (const cleanup of cleanups.splice(0).reverse()) await cleanup();
  };
  const [kind, engine = "ts"] = target.split(":");
  try {
    if (kind === "url" || kind === "provider-url") {
      const [url, token] = kind === "url" ? [objUrl, objToken] : [objProviderUrl, objProviderSecret];
      if (!url || !token) throw new Error(`Missing URL or credential for ${kind}`);
      return { ...(await httpTarget(url, token, kind === "provider-url")), close };
    }
    const provider = kind === "provider" || kind === "broker-provider" ? startReferenceProvider({ secret: `ref-${crypto.randomUUID()}`, now }) : null;
    if (provider) cleanups.push(() => provider.stop());
    if (kind === "provider" && provider) return { ...(await httpTarget(provider.url, provider.secret, true)), db: provider.db, close };
    if (kind !== "broker" && kind !== "broker-provider") throw new Error(`Unknown objectives target ${target}`);
    const broker = new BrokerTarget(engine);
    cleanups.push(() => broker.dispose());
    if (provider) {
      broker.env.SCP_OBJECTIVES_URL = provider.url;
      broker.env.SCP_OBJECTIVES_REF_SECRET = provider.secret;
      broker.env.SCP_OBJECTIVES_SECRET_ENV = "SCP_OBJECTIVES_REF_SECRET";
    }
    await broker.start();
    const wire = await BrokerWire.connect(broker.socket);
    cleanups.push(() => wire.close());
    const { capabilities: parts } = await wire.hello({ human: true, tty: true });
    const raw: ObjTransport = (method, params) => wire.request(method, params, { unchecked: true });
    return { parts, raw, client: new ObjectivesClient(checked ? (method, params) => wire.request(method, params) : raw), close };
  } catch (error) {
    await close();
    throw error;
  }
}
