import { type HubConn, type HubGrant, type HubSocket, RelayHub } from "@scp-dev/hub";
import { sha256Hex, type SqlValue } from "@scp-dev/core";
import { DurableObject } from "cloudflare:workers";

export interface RowsCall {
  /** opens a socket under this name */
  connect?: string;
  /** a request on the named socket */
  socket?: string;
  method?: string;
  params?: unknown;
  /** a statement run as is */
  sql?: string;
  /** sets the hub's clock */
  now?: number;
  /** what runs instead of a request */
  run?: "nextAlarm" | "alarm" | "open";
}

export interface RowsCost {
  result: unknown;
  read: number;
  written: number;
  /** rows read and written by statement, the most read first */
  statements: { query: string; runs: number; read: number; written: number }[];
}

const SOCKET = "socket:";

class Socket implements HubSocket {
  frames: { id?: number; result?: unknown; error?: unknown }[] = [];
  constructor(
    readonly name: string,
    public conn: HubConn,
  ) {}
  send(text: string): void {
    this.frames.push(JSON.parse(text));
  }
  close(): void {}
}

/**
 * a hub on Durable Object storage that answers each call with the rows its statements read and wrote. workerd drops an idle object after
 * some seconds, so the clock and the sockets' state are stored, and a fresh object reopens from them as the relay does from its sockets' attachments
 */
export class RowsHub extends DurableObject {
  private hub: RelayHub | null = null;
  private now = Date.now();
  private next = 1;
  private readonly sockets = new Map<string, Socket>();
  private costs = new Map<string, { runs: number; read: number; written: number }>();

  constructor(ctx: DurableObjectState, env: Cloudflare.Env) {
    super(ctx, env);
    const now = ctx.storage.kv.get<number>("now");
    if (now === undefined) return;
    this.now = now;
    for (const [key, conn] of ctx.storage.kv.list<HubConn>({ prefix: SOCKET })) this.add(key.slice(SOCKET.length), conn);
    this.open();
  }

  private add(name: string, conn: HubConn): Socket {
    const socket = new Socket(name, conn);
    this.sockets.set(name, socket);
    return socket;
  }

  private save(socket: Socket): void {
    this.ctx.storage.kv.put(SOCKET + socket.name, socket.conn);
  }

  private all<T>(query: string, ...params: SqlValue[]): T[] {
    const cursor = this.ctx.storage.sql.exec(query, ...params);
    const rows = cursor.toArray() as T[];
    const cost = this.costs.get(query) ?? { runs: 0, read: 0, written: 0 };
    this.costs.set(query, { runs: cost.runs + 1, read: cost.read + cursor.rowsRead, written: cost.written + cursor.rowsWritten });
    return rows;
  }

  private open(): void {
    const { storage } = this.ctx;
    this.hub = new RelayHub({
      sql: {
        all: <T>(query: string, ...params: SqlValue[]) => this.all<T>(query, ...params),
      },
      hash: sha256Hex,
      transaction: (fn) => storage.transactionSync(fn),
      now: () => this.now,
      sockets: () => [...this.sockets.values()],
      save: (socket) => this.save(socket as Socket),
      limits: { machines: Infinity, endpoints: Infinity, sockets: Infinity, frameBytes: Infinity, storedBytes: Infinity },
    });
    this.hub.init({ user: "acme" });
  }

  private async call(call: RowsCall): Promise<unknown> {
    if (call.now !== undefined) {
      this.now = call.now;
      this.ctx.storage.kv.put("now", call.now);
    }
    if (call.sql) return this.all(call.sql);
    if (call.run === "open") return this.open();
    if (call.run === "nextAlarm") return this.hub!.nextAlarm();
    if (call.run === "alarm") return this.hub!.alarm(async () => true);
    if (call.connect) {
      const grant: HubGrant = {
        tokenId: `tok_${call.connect}`,
        userId: "org_1",
        actorId: "usr_1",
        expiresAt: this.now + 365 * 86_400_000,
        scoped: false,
        role: "owner",
      };
      this.save(this.add(call.connect, RelayHub.connection(grant)));
      return null;
    }
    if (!call.method) return null;
    const socket = this.sockets.get(call.socket!)!;
    const id = this.next++;
    socket.frames = [];
    await this.hub!.message(socket, JSON.stringify({ jsonrpc: "2.0", id, method: call.method, params: call.params ?? {} }));
    const frame = socket.frames.find((f) => f.id === id);
    if (!frame || frame.error) throw new Error(`${call.method}: ${JSON.stringify(frame?.error ?? socket.frames)}`);
    return frame.result;
  }

  override async fetch(request: Request): Promise<Response> {
    const calls = (await request.json()) as RowsCall[];
    const out: RowsCost[] = [];
    for (const call of calls) {
      this.costs = new Map();
      const result = await this.call(call);
      const statements = [...this.costs].map(([query, cost]) => ({ query: query.replace(/\s+/g, " ").trim(), ...cost })).sort((a, b) => b.read - a.read);
      out.push({
        result,
        read: statements.reduce((sum, s) => sum + s.read, 0),
        written: statements.reduce((sum, s) => sum + s.written, 0),
        statements,
      });
    }
    return Response.json(out);
  }
}

export default {
  fetch: (request: Request, env: { ROWS: DurableObjectNamespace }) => env.ROWS.get(env.ROWS.idFromName(new URL(request.url).pathname)).fetch(request),
};
