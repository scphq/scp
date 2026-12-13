import type { Miniflare } from "miniflare";

export async function seedReviewMembers(mf: Miniflare): Promise<void> {
  const db = await mf.getD1Database("DB");
  await db.batch([
    db.prepare("INSERT INTO users (id, email, created_at) VALUES ('m', 'm@example.com', 1), ('n', 'n@example.com', 1)"),
    db.prepare("INSERT INTO orgs (id, handle, name, created_by, created_at) VALUES ('org', 'reviewco', 'Review', 'm', 1)"),
    db.prepare("INSERT INTO memberships (org_id, user_id, role, created_at) VALUES ('org', 'm', 'owner', 1), ('org', 'n', 'member', 2)"),
  ]);
}

export const reviewPolicy = { mode: "required", reviewer: "either" };
export type Answer = {
  error?: { message: string; data: { code: string } };
  result?: { id: string; version: number; state: string; material: string; latest_id: string | null; review: { id: string; state: string } };
};

export async function reviewObject(mf: Miniflare) {
  const ns = await mf.getDurableObjectNamespace("HUB");
  const id = ns.idFromName("hub:org");
  const hub = ns.get(id);
  const rpc = async (method: string, params: Record<string, unknown>, actor = "m"): Promise<Answer> => {
    const caller = { member: `mb_${actor}`, name: `${actor}@example.com`, role: actor === "m" ? "owner" : "member", scoped: false };
    const response = await hub.fetch("https://hub.internal/obj/rpc", {
      method: "POST",
      headers: { "content-type": "application/json", "x-scp-hub-org": "reviewco", "x-scp-obj-caller": JSON.stringify(caller) },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
    });
    if (!response.ok) throw new Error(`${response.status} ${await response.text()}`);
    return (await response.json()) as Answer;
  };
  return { hub, id: id.toString(), rpc };
}
