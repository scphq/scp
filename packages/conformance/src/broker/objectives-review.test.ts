import { expect } from "bun:test";
import { ObjectivesClient } from "@scp-dev/core";
import { ProcessTarget, waitFor } from "../targets";
import { brokerSuite, test } from "./suite";

async function refused(call: Promise<unknown>, message: string) {
  await expect(call).rejects.toMatchObject({ frame: { error: { message, data: { code: "scope_refused" } } } });
}

brokerSuite("broker objectives review", (start) => {
  test("only the named member can approve hub work and Done consumes the approval once", async () => {
    const hub = new ProcessTarget("ts");
    const account = "team";
    async function link(member: string, machine: string) {
      const { token } = await hub.mint(account, member, { device: true });
      const broker = await start({
        env: { SCP_TOKEN: token, SCP_RELAY: hub.url, SCP_MACHINE: machine },
        files: { "config/scp/cloud.json": JSON.stringify({ bridge: true, machine, private_ok: true }) },
      });
      const observer = await broker.observer();
      await waitFor(async () => {
        const status = await observer.request("cloud_status");
        return status.state === "linked" && status.account === account && status.machine === machine;
      }, `${machine} to link`);
      const human = await broker.human();
      expect(human.hello.capabilities).toContain("objectives.reviews.org");
      return new ObjectivesClient((method, params) => human.request(method, params));
    }

    try {
      await hub.start();
      const author = await link("m", "desk");
      const reviewer = await link("n", "lab");
      const space = await author.spaceCreate({
        org: true,
        slug: "work",
        key: "WK",
        access: "org_write",
        settings: { review: { mode: "required", reviewer: "either" } },
      });
      expect(space.address).toBe("team/work");
      const item = await author.create({ space: space.address, kind: "issue", title: "Work", state: "in_review" });
      const { version, material, latest_id } = await author.reviews(item.address);
      expect(latest_id).toBeNull();
      const { review } = await author.reviewRequest(item.address, "mb_n", { if_version: version, if_material: material, if_review: latest_id });
      expect(review).toMatchObject({ item: item.id, requested_by: "mb_m", reviewer: "mb_n", state: "requested", version, material });

      const approve = (client: ObjectivesClient) => client.reviewDecide(item.address, review.id, "approved");
      const done = () => author.update(item.address, { state: "done" });
      await refused(approve(author), "only the named reviewer can decide");
      await refused(done(), "An independent review is required");
      expect((await approve(reviewer)).review).toMatchObject({ id: review.id, state: "approved", used_version: null });
      await refused(approve(reviewer), "Refresh the review before retrying");
      const closed = await done();
      expect(closed).toMatchObject({ id: item.id, state: "done" });
      const history = await reviewer.reviews(item.address);
      expect(history.reviews).toHaveLength(1);
      expect(history.reviews[0]).toMatchObject({ id: review.id, state: "approved", used_version: closed.version });
      const { events } = await author.events(space.address, { item: item.id });
      expect(events.filter((event) => event.changes?.review).map((event) => event.actor)).toEqual(["mb_m", "mb_n", "mb_m"]);
      for (const client of [author, reviewer]) expect((await client.spaces({ home: "local", include_archived: true })).spaces).toEqual([]);
    } finally {
      await hub.stop();
    }
  });
});
