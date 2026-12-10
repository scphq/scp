/**
 * a deterministic objectives home for the import goldens: answers the obj_* calls the importer makes with stable ids, so the
 * native CLI replays the same transcript; the importer's behaviour is tested against the reference engine in obj-import.test.ts
 */
type Row = Record<string, unknown> & { id: string; space: string; version: number };

export class ObjMock {
  readonly spaces = new Map<string, { labels: { id: string; name: string }[] }>();
  readonly items: Row[] = [];
  readonly links: { id: string; item: string; url: string; kind: string; meta?: Record<string, unknown> }[] = [];
  readonly updates: { item: string; health: string; body: string }[] = [];
  readonly comments: { item: string; kind: string; body: string }[] = [];
  readonly released: string[] = [];
  readonly calls: string[] = [];
  private next = 0;

  private id(prefix: string): string {
    return `${prefix}_${++this.next}`;
  }

  private find(ref: unknown): Row {
    const row = this.items.find((item) => item.id === ref || item.short_id === ref);
    if (!row) throw Object.assign(new Error(`no item ${String(ref)}`), { code: "not_found" });
    return row;
  }

  async ask(method: string, params: Record<string, unknown>): Promise<unknown> {
    this.calls.push(method);
    switch (method) {
      case "obj_spaces": {
        const space = this.spaces.get(params.space as string);
        if (!space) throw Object.assign(new Error("no such space"), { code: "not_found" });
        return { spaces: [{ address: params.space, labels: space.labels }] };
      }
      case "obj_space_create": {
        const address = `local/${params.slug as string}`;
        this.spaces.set(address, { labels: [] });
        return { address, key: params.key };
      }
      case "obj_put":
        return this.put(params);
      case "obj_items": {
        const filter = params.filter as { field: string; op: string; value: string[] };
        const items = this.items.filter((row) => row.space === params.space && filter.value.includes(row.ext_key as string));
        return { items, cursor: null };
      }
      case "obj_get":
        return this.find(params.item);
      case "obj_update": {
        const row = this.find(params.item);
        if (params.if_version !== undefined && params.if_version !== row.version) throw Object.assign(new Error("changed"), { code: "conflict" });
        Object.assign(row, params.set as object);
        row.version++;
        return row;
      }
      case "obj_batch": {
        const results: unknown[] = [];
        for (const op of params.ops as { method: string; params: Record<string, unknown> }[]) {
          const resolved = Object.fromEntries(Object.entries(op.params).map(([key, value]) => [key, value === "$0" ? (results[0] as Row).id : value]));
          results.push(await this.ask(op.method, resolved));
        }
        return { results };
      }
      case "obj_create": {
        const parent = params.parent === undefined ? undefined : this.find(params.parent);
        const space = parent?.space ?? (params.space as string);
        const row: Row = { ...params, id: this.id("obj"), space, version: 1 };
        delete row.client_id;
        this.items.push(row);
        return row;
      }
      case "obj_records":
        return { records: this.links.filter((link) => link.item === params.item), cursor: null };
      case "obj_rm": {
        const at = this.links.findIndex((link) => link.id === params.id);
        if (at >= 0) this.links.splice(at, 1);
        return { removed: true };
      }
      case "obj_release": {
        const moved = this.items.filter((row) => row.agent === params.agent);
        for (const row of moved) {
          row.last_agent = row.agent;
          row.agent = null;
        }
        this.released.push(params.agent as string);
        return { moved: moved.length };
      }
    }
    throw Object.assign(new Error(`method ${method} not found`), { code: "method_not_found" });
  }

  private put(params: Record<string, unknown>): unknown {
    switch (params.type) {
      case "label": {
        const label = { id: this.id("lbl"), name: params.name as string };
        this.spaces.get(params.space as string)?.labels.push(label);
        return label;
      }
      case "link": {
        const known = this.links.find((link) => link.item === params.item && link.url === params.url);
        if (known) {
          known.kind = params.kind as string;
          if (params.meta) known.meta = params.meta as Record<string, unknown>;
          return { id: known.id };
        }
        const id = this.id("lnk");
        this.links.push({
          id,
          item: params.item as string,
          url: params.url as string,
          kind: params.kind as string,
          ...(params.meta ? { meta: params.meta as Record<string, unknown> } : {}),
        });
        return { id };
      }
      case "update":
        this.updates.push({ item: params.item as string, health: params.health as string, body: params.body as string });
        for (const row of this.items) if (row.id === params.item) row.health = params.health;
        return { id: this.id("upd") };
      case "comment":
        this.comments.push({ item: params.item as string, kind: (params.kind as string) ?? "comment", body: params.body as string });
        return { id: this.id("cmt") };
    }
    return { id: this.id("rec") };
  }
}
