import { type ErrorCode, ObjectivesClient, RelayError } from "@scp-dev/core";
import type { Bootstrap, ObjStreamEvent, RpcError } from "./wire";

export interface Call {
  method: string;
  params: Record<string, unknown>;
}

export type CallResult = { result: unknown } | { error: RpcError };

/**
 * the objectives HTTP surface of SPEC 1.2 (CONTRACT.md section 10), and nothing else:
 * `GET /v1/obj/bootstrap`, `POST /v1/obj/rpc` (single or batch of up to 20) and the `obj=1`
 * event stream. Any implementation of the spec can stand behind it.
 */
export interface Transport {
  bootstrap(): Promise<Bootstrap>;
  batch(calls: Call[]): Promise<CallResult[]>;
  events(listener: (e: ObjStreamEvent | { type: "open" | "closed" }) => void): () => void;
}

/** a refused call: a RelayError with the SCP error code, keeping the JSON-RPC error it came from */
export class RpcFailure extends RelayError {
  constructor(readonly error: RpcError) {
    const { code, error: named, retry_after: retry, ...detail } = error.data ?? {};
    const given = code ?? named;
    const kind = typeof given === "string" ? given : error.code === -32601 ? "method_not_found" : error.code === -32602 ? "invalid_params" : "unavailable";
    super(kind as ErrorCode, error.message, typeof retry === "number" ? retry : undefined, detail);
  }
}

export const RPC_BATCH_MAX = 20;

export async function call<T>(t: Transport, method: string, params: Record<string, unknown> = {}): Promise<T> {
  const [r] = await t.batch([{ method, params }]);
  if (!r) throw new Error("Empty RPC response");
  if ("error" in r) throw new RpcFailure(r.error);
  return r.result as T;
}

/** the core's ObjectivesClient over a transport: calls made in the same tick go out together, packed into RPC batches of 20 sent in parallel */
export function objectivesClient(t: Transport): ObjectivesClient {
  let queue: { call: Call; resolve: (v: unknown) => void; reject: (e: unknown) => void }[] = [];
  const flush = () => {
    const q = queue;
    queue = [];
    for (let i = 0; i < q.length; i += RPC_BATCH_MAX) {
      const chunk = q.slice(i, i + RPC_BATCH_MAX);
      t.batch(chunk.map((c) => c.call)).then(
        (results) => {
          for (const [k, c] of chunk.entries()) {
            const r = results[k];
            if (!r) c.reject(new Error("Empty RPC response"));
            else if ("error" in r) c.reject(new RpcFailure(r.error));
            else c.resolve(r.result);
          }
        },
        (e: unknown) => {
          for (const c of chunk) c.reject(e);
        },
      );
    }
  };
  return new ObjectivesClient(
    (method, params) =>
      new Promise((resolve, reject) => {
        if (!queue.length) queueMicrotask(flush);
        queue.push({ call: { method, params }, resolve, reject });
      }),
  );
}
