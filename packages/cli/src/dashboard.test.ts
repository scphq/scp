import { expect, test } from "bun:test"
import { dashboardCommand } from "./dashboard"

const fakeOpen = (bound: "human" | "lineage", kind: "human" | "agent") =>
  (async () => ({
    client: { request: async () => ({}), onNotification() {}, close() {} },
    me: { id: "ep_1", address: "local/m/me", kind },
    broker: null,
    where: "",
    bound,
  })) as never

test("swarm dashboard refuses an agent's shell, a missing terminal and a non-loopback address", async () => {
  await expect(dashboardCommand(["--listen", "0.0.0.0:9000"], { tty: () => true, env: {} })).rejects.toThrow("loopback only")
  await expect(dashboardCommand([], { tty: () => true, env: { SCP_NAME: "rev" } })).rejects.toThrow("acts as you")
  await expect(dashboardCommand([], { tty: () => false, env: {} })).rejects.toThrow("interactive terminal")
  await expect(dashboardCommand([], { tty: () => true, env: { SCP_TRANSPORT: "cloud" } })).rejects.toThrow("local spaces")
  await expect(dashboardCommand([], { tty: () => true, env: {}, open: fakeOpen("lineage", "agent") })).rejects.toThrow("runs under an agent")
})
