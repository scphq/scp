import { describe, expect, test } from "bun:test";
import { ReviewWorld } from "./objectives/review-world";
import { result } from "./objectives/targets";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";

for (const name of targetNames.filter((n) => n !== "docker")) {
  describe(`${name} objectives carry`, () => {
    if (!enabled(name)) {
      test.skip("requires SCP_RELAY_BIN");
      return;
    }
    for (const path of ["judge-held", "deferred", "legacy held", "unchanged legacy"] as const) {
      const unchanged = path === "unchanged legacy";
      const title = unchanged ? "delivers a legacy held ask to the unchanged recipient" : `drops a ${path} ask when another member takes the address`;
      test(title, async () => {
        const held = path !== "deferred";
        const resume = Promise.withResolvers<void>();
        let judging = false;
        const model = Bun.serve({
          hostname: "127.0.0.1",
          port: 0,
          async fetch() {
            judging = true;
            if (!held) await resume.promise;
            const content = JSON.stringify({ verdict: held ? "hold" : "pass", categories: held ? ["private"] : [], reason: "review", redactions: [] });
            return Response.json({ choices: [{ message: { content } }] });
          },
        });
        const target = new ProcessTarget(name);
        const world = new ReviewWorld(name === "hosted" ? "hosted" : "hub", target);
        try {
          await target.start({}, {}, [], {
            SCP_TEST_HOOKS: "1",
            JUDGE_PROVIDER: "openai",
            JUDGE_MODEL: "stub-judge",
            JUDGE_BASE_URL: `http://127.0.0.1:${model.port}/v1`,
            JUDGE_API_KEY: "conformance-judge-key",
          });
          const owner = await world.device("owner");
          const member = await world.device("n");
          const claim = { machine: "desk", claim: { handle: "lead", harness: "cli" } };
          const { socket: direct, client: agent } = await world.session(member, claim);
          const { id } = result(await direct.call("whoami")) as { id: string };
          const { client, socket: sender } = await world.session(owner, { machine: "source", human: true, tty: true });
          const { socket: observer } = await world.session(owner, { observe: true });
          const address = `${world.account}/desk/lead`;
          const space = await client.spaceCreate({ slug: "work", key: "WORK", access: "private" });
          await client.spaceMember({ space: space.id, principal: address, role: "member" });
          const item = await client.create({ space: space.id, kind: "issue", title: "Work" });
          // The actor receives no assignment message, so only the pending ask can be dropped.
          await agent.claim(item.id);
          expect(await target.judge(world.account, true)).toMatchObject({ status: 200, body: { enabled: true, configured: true } });
          const asking = client.ask(item.id, "Private question");
          await waitFor(() => judging, "the judge to receive the ask");
          const drops = async () => {
            const { rows } = result(await observer.call("log")) as { rows: { event: string; endpoint: string; detail: unknown }[] };
            return rows.filter((row) => row.event === "objectives_mail_dropped").map(({ endpoint, detail }) => ({ endpoint, detail }));
          };
          const notices = async () => {
            const { messages } = result(await sender.call("inbox")) as { messages: { kind: string; body: { text: string } }[] };
            return messages.filter((m) => m.kind === "status" && m.body.text.includes("your message")).map((m) => m.body.text);
          };
          let hold = "";
          if (held) {
            expect(await asking).toMatchObject({ held: true });
            const holds = await target.holds(world.account, "held");
            expect(holds).toHaveLength(1);
            hold = String(holds[0]!.id);
            if (path !== "judge-held") await target.seedReview(world.account, { kind: "legacy-hold", id: hold });
          }
          if (unchanged) {
            const released = await target.review(world.account, "release", hold);
            expect(released.status).toBe(200);
            expect(result(await direct.call("inbox"))).toMatchObject({ messages: [{ id: released.body.id, obj: { type: "asked", item: item.id } }] });
            expect(await drops()).toEqual([]);
            expect(await notices()).toEqual([expect.stringContaining(`held for review as ${hold} was released`)]);
            return;
          }

          await world.revoke(member);
          await waitFor(async () => {
            const { machines } = result(await observer.call("machines")) as { machines: { name: string; kind: string }[] };
            return machines.some((m) => m.name === "desk" && m.kind === "revoked");
          }, "desk revocation");
          const next = await world.session(owner, claim);
          expect(result(await next.socket.call("whoami"))).toMatchObject({ id });
          expect((await next.client.get(item.id)).id).toBe(item.id);
          expect(await drops()).toEqual([]);
          if (held) {
            const released = await target.review(world.account, "release", hold);
            expect(released.status).toBe(404);
            expect(released.body).toMatchObject({ error: "not_found", message: "message not delivered because the objectives recipient changed" });
          } else {
            resume.resolve();
            await asking;
          }
          expect(result(await next.socket.call("inbox"))).toMatchObject({ messages: [] });
          expect(await drops()).toEqual([{ endpoint: address, detail: { deliveries: 1, reason: "carry" } }]);
          const message = held ? `your message held for review as ${hold}` : "your message";
          expect(await notices()).toEqual([expect.stringContaining(`${message} was not delivered because the objectives recipient changed`)]);
          if (held) expect(await target.holds(world.account)).toMatchObject([{ state: "refused" }]);
          else expect(await asking).toMatchObject({ message: null, pending: false, error: "not_found" });
        } finally {
          resume.resolve();
          model.stop(true);
          await world.close();
          await target.stop();
        }
      }, 30000);
    }
  });
}
