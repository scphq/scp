import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { shortHostname } from "@scp-dev/broker";
import { type FakeHubServer, startFakeHubServer } from "@scp-dev/broker/testing";
import { waitFor } from "../targets";
import { Wire } from "../wire";
import { type BrokerFixture, brokerSuite, test } from "./suite";

const host = shortHostname();
/** a machine name that is not this computer's own */
const other = (name: string) => (name === host ? `${name}-2` : name);
const desk = other("desk");
const bench = other("bench");
const workshop = other("workshop");
const cloudFile = "config/scp/cloud.json";
type Row = { address: string; kind: string; labels: Record<string, string> };
type Human = Awaited<ReturnType<BrokerFixture["human"]>>;

const hubServer = () => startFakeHubServer({ tokens: { t: { tokenId: "tok", user: "team" } } });
const linkEnv = (hub: FakeHubServer, machine: string) => ({ SCP_TOKEN: "t", SCP_RELAY: hub.url, SCP_MACHINE: machine });
const linkFile = (machine: string, mirror?: string[]) => JSON.stringify({ bridge: true, machine, private_ok: true, mirror });
const claimed = (broker: BrokerFixture, handle: string, labels: Record<string, string>) =>
  broker.agent(handle, "claude-code", {}, { labels, session: `env:${handle}` });
const byHandle = (rows: Row[], prefix: string) =>
  Object.fromEntries(rows.filter((row) => row.kind === "agent" && row.address.startsWith(prefix)).map((row) => [row.address.slice(prefix.length), row.labels]));
const localLabels = async (human: Human) => byHandle((await human.request<{ endpoints: Row[] }>("list", { all: true })).endpoints, "local/");

/** the labels the hub holds of a machine's agents, once it lists `handle` */
async function hubLabels(hub: FakeHubServer, machine: string, handle: string) {
  const wire = await Wire.connect(hub.url, "t");
  try {
    await wire.hello({ observe: true });
    let held: Record<string, Record<string, string>> = {};
    await waitFor(async () => {
      held = byHandle((await wire.result<{ endpoints: Row[] }>("list", { all: true })).endpoints, `team/${machine}/`);
      return handle in held;
    }, `${machine}/${handle} on the hub`);
    return held;
  } finally {
    await wire.close();
  }
}

brokerSuite("machine label of a linked broker", (start) => {
  test("a claim's hostname becomes the machine's name on the hub, any other label is kept, and the hub holds the same", async () => {
    const hub = hubServer();
    try {
      const broker = await start({ env: linkEnv(hub, desk), files: { [cloudFile]: linkFile(desk) } });
      await claimed(broker, "alpha", { machine: host, lane: "x" });
      await claimed(broker, "custom", { machine: workshop });
      await claimed(broker, "bare", {});
      const labels = { alpha: { machine: desk, lane: "x" }, custom: { machine: workshop }, bare: {} };
      expect(await localLabels(await broker.human())).toEqual(labels);
      expect(await hubLabels(hub, desk, "bare")).toEqual(labels);
    } finally {
      await hub.stop();
    }
  });

  test("linking and a rename relabel at the start, and unlinking keeps the name until the session claims again", async () => {
    const hub = hubServer();
    try {
      const broker = await start();
      const cloud = join(broker.target.home, cloudFile);
      mkdirSync(dirname(cloud), { recursive: true });
      const link = async (machine: string) => {
        Object.assign(broker.target.env, linkEnv(hub, machine));
        writeFileSync(cloud, linkFile(machine));
        await broker.restart();
        return broker.human();
      };
      await claimed(broker, "alpha", { machine: host });
      await claimed(broker, "custom", { machine: workshop });
      await claimed(broker, "bare", {});
      expect(await localLabels(await broker.human())).toEqual({ alpha: { machine: host }, custom: { machine: workshop }, bare: {} });

      const linked = await link(desk);
      const onDesk = { alpha: { machine: desk }, custom: { machine: desk }, bare: {} };
      expect(await localLabels(linked)).toEqual(onDesk);
      expect(await hubLabels(hub, desk, "alpha")).toEqual(onDesk);
      await claimed(broker, "alpha", { machine: host });
      await claimed(broker, "custom", { machine: workshop });
      expect(await localLabels(linked)).toEqual({ ...onDesk, custom: { machine: workshop } });

      const renamed = await link(bench);
      const onBench = { alpha: { machine: bench }, custom: { machine: bench }, bare: {} };
      expect(await localLabels(renamed)).toEqual(onBench);
      expect(await hubLabels(hub, bench, "alpha")).toEqual(onBench);

      for (const key of Object.keys(linkEnv(hub, bench))) delete broker.target.env[key];
      rmSync(cloud);
      await broker.restart();
      const unlinked = await broker.human();
      expect(await localLabels(unlinked)).toEqual(onBench);
      await claimed(broker, "alpha", { machine: host });
      expect(await localLabels(unlinked)).toEqual({ ...onBench, alpha: { machine: host } });
    } finally {
      await hub.stop();
    }
  });

  test("label:machine selects by the name on the hub, not by the hostname, in the policy and in the mirror list", async () => {
    const hub = hubServer();
    try {
      const groups = [
        { name: "by-hub-name", members: [`label:machine=${desk}`] },
        { name: "by-hostname", members: [`label:machine=${host}`] },
      ];
      const byName = await start({
        policy: { groups, rules: [] },
        env: linkEnv(hub, desk),
        files: { [cloudFile]: linkFile(desk, [`label:machine=${desk}`]) },
      });
      await claimed(byName, "alpha", { machine: host });
      const human = await byName.human();
      expect((await human.request<{ groups: string[] }>("rules", { endpoint: "alpha" })).groups).toEqual(["by-hub-name"]);
      expect(await hubLabels(hub, desk, "alpha")).toEqual({ alpha: { machine: desk } });

      const byHost = await start({
        env: linkEnv(hub, bench),
        files: { [cloudFile]: linkFile(bench, [`label:machine=${host}`, "handle:marker"]) },
      });
      await claimed(byHost, "beta", { machine: host });
      await claimed(byHost, "marker", { machine: host });
      expect(await hubLabels(hub, bench, "marker")).toEqual({ marker: { machine: bench } });
    } finally {
      await hub.stop();
    }
  });
});

brokerSuite(
  "machine name of a linked broker's wake hook",
  (start) => {
    test("the payload names the machine as the hub does", async () => {
      const hub = hubServer();
      try {
        const wakers = JSON.stringify({ vm: { command: ["sh", "-c", 'cat > "$HOME/wake.json"'], timeout_s: 2 } });
        const broker = await start({ env: linkEnv(hub, desk), files: { [cloudFile]: linkFile(desk), "config/scp/wakers.json": wakers } });
        const peer = await broker.agent("peer");
        const lane = await broker.agent("lane");
        await lane.request("hibernate", { wake: "vm", ref: "box" });
        await lane.close();
        await peer.request("send", { to: "lane", body: "wake up" });
        const path = join(broker.target.home, "wake.json");
        await waitFor(() => existsSync(path) && readFileSync(path, "utf8").length > 0, "the wake hook to run", 3000);
        expect(JSON.parse(readFileSync(path, "utf8"))).toMatchObject({ endpoint: "local/lane", machine: desk });
      } finally {
        await hub.stop();
      }
    });
  },
  { referenceWakers: true },
);
