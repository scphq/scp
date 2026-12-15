import { OBJ_METHODS, OBJ_MUTATING } from "./objectives"
import { brokerStopping, RelayError, stripControl } from "./protocol"

const READS = new Set([
  "agents",
  "cloud_status",
  "decisions",
  "hold_show",
  "holds",
  "list",
  "log",
  "message",
  "peek_who",
  "peers",
  "policy",
  "policy_check",
  "receipts",
  "rules",
  "snapshot",
  "topics",
  "whoami",
  "why",
])

// ask_wait acknowledges the reply when it arrives.
const IDEMPOTENT_WRITES = new Set(["ack", "ask_wait", "peek_set"])
const KEYED = new Set(["send", "ask", "publish"])

/** Only reads can follow a reconnect to a different endpoint. */
export function isBrokerRead(method: string, params: object): boolean {
  const { action, offer, take } = params as Record<string, unknown>
  if (method === "inbox") return offer !== true
  if (method === "spawn_steers") return take !== true
  if (method === "group") return action === "ls" || action === "show"
  if (method === "admin") return action === "ls"
  return READS.has(method) || (OBJ_METHODS.has(method) && !OBJ_MUTATING.has(method))
}

/** Throws the final error unless this request can be sent again on a new connection. */
export function checkBrokerReplay(method: string, params: object, error: unknown, last = false): void {
  const { client_id, id, push, stop } = params as Record<string, unknown>
  const keyed = (KEYED.has(method) || OBJ_MUTATING.has(method)) && typeof client_id === "string" && stripControl(client_id).trim() !== ""
  if (brokerStopping(error)) {
    // The reference brokers can interrupt a pending ask after its send.
    if ((method === "ask" && (!keyed || last)) || (method === "ask_wait" && last)) {
      const sent = method === "ask_wait" && typeof id === "string" ? `message ${id} was sent` : "the message may have been sent"
      throw new Error(`${sent}, but the wait was interrupted because the relay broker is stopping`, { cause: error })
    }
    return
  }
  if (error instanceof RelayError) throw error
  if (keyed || IDEMPOTENT_WRITES.has(method) || isBrokerRead(method, params)) return
  if (method === "injected" && stop !== true && push !== true && !("pending_stop" in params)) return
  throw new Error(`the outcome is unknown for ${method} because the broker reply was lost`, { cause: error })
}
