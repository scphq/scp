import { expect, mock, spyOn, test } from "bun:test";
import type { HubDeps } from "@scp-dev/hub";

mock.module("cloudflare:workers", () => ({
  DurableObject: class {
    constructor(public ctx: unknown) {}
  },
}));

const path = "../src/hub/object";

for (const stage of ["visibility", "render"]) {
  test(`a dashboard ${stage} failure is logged and isolated to that socket`, async () => {
    const { OrgHub } = await import(path);
    const received: string[] = [];
    const sockets = ["first", "broken", "last"].map((member) => ({
      deserializeAttachment: () => ({ dash: member, obj: { member, role: "member", unread: 0 } }),
      send: (text: string) => received.push(JSON.parse(text).member),
    }));
    const { hub } = new OrgHub({ storage: {}, getWebSockets: () => sockets }, {}) as { hub: { deps: HubDeps; objUnread: () => number } };
    hub.objUnread = () => 0;
    const log = spyOn(console, "log").mockImplementation(() => {});
    try {
      hub.deps.objDashboard!(
        { type: "obj" },
        ({ member }) => {
          if (member === "broken" && stage === "visibility") throw new Error("visibility");
          return true;
        },
        ({ member }) => {
          if (member === "broken") throw new Error("render");
          return { type: "obj", member };
        },
      );
      expect(received).toEqual(["first", "last"]);
      expect(log).toHaveBeenCalledTimes(1);
      expect(JSON.parse(log.mock.calls[0]![0])).toMatchObject({ event: "relay_obj_dashboard_failed" });
    } finally {
      log.mockRestore();
    }
  });
}

test("an objectives HTTP call arms the hub's retry even without a socket", async () => {
  const { OrgHub, OBJ_CALLER_HEADER } = await import(path);
  const alarms: number[] = [];
  const storage = {
    get: (key: string) => (key === "hub:org" ? "ada" : false),
    getAlarm: () => null,
    setAlarm: (at: number) => alarms.push(at),
  };
  const org = new OrgHub({ storage }, {});
  org.hub.init = () => {};
  org.hub.objRpc = () => ({ result: "committed" });
  org.hub.nextAlarm = () => 1234;
  const response = await org.fetch(
    new Request("https://relay.test/obj/rpc", {
      method: "POST",
      headers: { [OBJ_CALLER_HEADER]: JSON.stringify({ member: "mb_ana", role: "owner" }) },
      body: JSON.stringify({ jsonrpc: "2.0", method: "obj_create", id: 1 }),
    }),
  );
  expect(await response.json()).toEqual({ result: "committed" });
  expect(alarms).toEqual([1234]);
});
