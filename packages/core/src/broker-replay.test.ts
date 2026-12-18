import { expect, test } from "bun:test"

test("protocol loads in a fresh process without preloading objectives", () => {
  const result = Bun.spawnSync([process.execPath, "./protocol.ts"], { cwd: import.meta.dir })
  expect(result.exitCode, result.stderr.toString()).toBe(0)
})

test("after a lost reply, objective reads can replay and mutations need a usable key", async () => {
  const { checkBrokerReplay } = await import("./index")
  const lost = new Error("lost reply")
  expect(() => checkBrokerReplay("obj_get", {}, lost)).not.toThrow()
  expect(() => checkBrokerReplay("obj_create", { client_id: "one" }, lost)).not.toThrow()
  expect(() => checkBrokerReplay("obj_create", { client_id: " \u200b " }, lost)).toThrow("outcome is unknown")
})

test("injected with a pending stop can retry a stopping refusal but not a lost reply", async () => {
  const { BROKER_STOPPING, checkBrokerReplay, RelayError } = await import("./index")
  const lost = new Error("lost reply")
  const stopped = new RelayError("unauthorized", BROKER_STOPPING)
  const receipt = { seqs: [1], hold: "h" }
  expect(() => checkBrokerReplay("injected", receipt, lost)).not.toThrow()
  const pending = { session_id: "s", ...receipt }
  for (const pending_stop of [pending, { ...pending, push: true }]) {
    const params = { seqs: [], hold: null, pending_stop }
    expect(() => checkBrokerReplay("injected", params, stopped)).not.toThrow()
    expect(() => checkBrokerReplay("injected", params, lost)).toThrow("outcome is unknown for injected")
  }
})

test("only reads can replay across endpoints", async () => {
  const { checkBrokerReplay, isBrokerRead } = await import("./index")
  const lost = new Error("lost reply")
  for (const method of ["list", "peers", "inbox", "spawn_steers", "decisions", "obj_get"]) {
    expect(isBrokerRead(method, {})).toBe(true)
    expect(() => checkBrokerReplay(method, {}, lost)).not.toThrow()
  }
  const keyed = { client_id: "one" }
  for (const method of ["send", "ask", "publish", "obj_create"]) {
    expect(isBrokerRead(method, keyed)).toBe(false)
    expect(() => checkBrokerReplay(method, keyed, lost)).not.toThrow()
  }
  for (const method of ["ack", "injected", "ask_wait", "peek_set"]) {
    expect(isBrokerRead(method, {})).toBe(false)
    expect(() => checkBrokerReplay(method, {}, lost)).not.toThrow()
  }
  expect(isBrokerRead("inbox", { offer: true })).toBe(false)
  expect(isBrokerRead("spawn_steers", { take: true })).toBe(false)
  expect(isBrokerRead("group", { action: "show" })).toBe(true)
  expect(isBrokerRead("group", { action: "create" })).toBe(false)
  expect(isBrokerRead("admin", { action: "ls" })).toBe(true)
  expect(isBrokerRead("admin", { action: "grant" })).toBe(false)
})
