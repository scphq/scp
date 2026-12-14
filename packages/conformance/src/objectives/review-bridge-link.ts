import type { BridgeConfig } from "@scp-dev/broker";
import { waitFor } from "../targets";
import type { Delivery } from "./review-world";

type Row = {
  address: string;
  incarnation?: string;
  parent_ep: string | null;
  parent_addr: string | null;
  depth: number;
};
type Call = {
  method: string;
  params: { method?: string; endpoints?: Row[]; full?: boolean; sync?: { id: string; part: number; parts: number } };
  acknowledged?: boolean;
};

function synced(calls: Call[]) {
  const mirrors = calls.filter((c) => c.method === "mirror");
  if (mirrors.some((c) => c.acknowledged === false)) throw new Error("Mirror refused");
  return mirrors.every(({ acknowledged, params: { sync } }) => {
    if (!acknowledged) return false;
    if (!sync) return true;
    const parts = mirrors.filter((c) => c.params.sync?.id === sync.id).map((c) => c.params.sync!.part);
    return parts.length === sync.parts && parts.every((part, i) => part === i + 1);
  });
}

export function reviewLink() {
  const forwards: string[] = [];
  const deliveries: Delivery[] = [];
  const held: (() => void)[] = [];
  let heldGeneration: number | undefined;
  let drop: string | undefined;
  let omit: string | undefined;
  let generation = 0;
  let current: Link;

  class Link extends EventTarget {
    readonly socket: WebSocket;
    readonly generation = ++generation;
    readonly calls: Call[] = [];
    readonly pending = new Map<number, Call>();
    closeCode?: number;
    account?: string;
    parts?: string[];

    constructor(url: string, init: { headers: Record<string, string> }) {
      super();
      current = this;
      this.socket = new WebSocket(url, init);
      for (const type of ["open", "error"]) this.socket.addEventListener(type, () => this.dispatchEvent(new Event(type)));
      this.socket.addEventListener("close", (e) => {
        this.closeCode = e.code;
        this.dispatchEvent(new CloseEvent("close", { code: e.code, reason: e.reason }));
      });
      this.socket.addEventListener("message", (e) => {
        const frame = JSON.parse(String(e.data));
        if (frame.method === "deliver") deliveries.push(frame.params);
        const call = this.pending.get(frame.id);
        this.pending.delete(frame.id);
        if (call?.method === "hello" && frame.result) {
          this.account = frame.result.account;
          if (omit) frame.result.capabilities = frame.result.capabilities.filter((part: string) => part !== omit);
          this.parts = frame.result.capabilities;
        }
        const deliver = () => {
          if (call) call.acknowledged = !frame.error && "result" in frame && (call.method !== "mirror" || Number.isInteger(frame.result.changed));
          this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(frame) }));
        };
        if (call?.method === "mirror" && heldGeneration === this.generation && !frame.error) held.push(deliver);
        else if (drop && call?.method === "obj_forward" && call.params.method === drop && !frame.error && frame.result) {
          drop = undefined;
          this.close();
        } else deliver();
      });
    }
    get readyState() {
      return this.socket.readyState;
    }
    close(code?: number, reason?: string) {
      this.socket.close(code, reason);
    }
    send(data: string) {
      const { id, method, params } = JSON.parse(data);
      if (method === "obj_forward") forwards.push(params.method);
      if (["hello", "mirror", "watch", "subscribe", "obj_forward"].includes(method)) {
        const call = { method, params: method === "mirror" ? params : { method: params.method } };
        this.calls.push(call);
        this.pending.set(id, call);
      }
      this.socket.send(data);
    }
  }

  return {
    webSocket: Link as unknown as NonNullable<BridgeConfig["webSocket"]>,
    deliveries,
    forwards,
    get closeCode() {
      return current?.closeCode;
    },
    get generation() {
      return generation;
    },
    get cursor() {
      return current.calls.length;
    },
    async waitLinked(account: string, after = 0) {
      return waitFor(() => {
        if (!current || current.generation <= after || current.readyState !== WebSocket.OPEN) return;
        const { calls, parts } = current;
        if (!parts || current.account !== account || !synced(calls)) return;
        if (!calls.some((c) => c.method === "mirror" && c.params.full)) return;
        if (["hello", "watch", "subscribe"].every((method) => calls.some((c) => c.method === method && c.acknowledged))) return parts;
      }, "linked account, full mirror, watch and subscription");
    },
    waitMirrored(at: number, handle: string, parent: string | null = null, remote: string | null = null, depth = 0) {
      const link = current;
      return waitFor(() => {
        if (link !== current) throw new Error("Link replaced during mirror");
        if (!synced(link.calls)) return;
        const row = link.calls
          .slice(at)
          .flatMap((c) => c.params.endpoints ?? [])
          .findLast((r) => r.address.endsWith(`/${handle}`));
        if (row?.parent_ep === parent && row.parent_addr === remote && row.depth === depth && row.incarnation?.match(/^[^.]+\.\d+$/))
          return row.incarnation.split(".")[0];
      }, `acknowledged placement of ${handle}`);
    },
    hold() {
      heldGeneration = generation;
    },
    waitHeld: () => waitFor(() => held.length, "held mirror reply"),
    release() {
      heldGeneration = undefined;
      for (const send of held.splice(0)) send();
    },
    dropReply(method: string) {
      drop = method;
    },
    disconnect(missing?: string) {
      omit = missing;
      current.close();
    },
  };
}
