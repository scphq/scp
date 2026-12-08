import { expect, test } from "bun:test"
import { hasTopic, legacyAddresses, stripLocal, withoutLocal } from "./protocol"

test("a connection without local_addresses reads local addresses as me/, other addresses and free text as written", () => {
  expect(
    legacyAddresses({
      endpoint: { address: "local/lead", parent: "local/", remote: "acme/box/a" },
      members: ["local/a", "local/_gone_x", "box/a"],
      body: { text: "local/lead" },
      note: "local/x",
      peek: "local",
      relay: "local/relay",
      unread: { "local/lead": 1 },
      id: "local/x",
    }),
  ).toEqual({
    endpoint: { address: "me/lead", parent: "me/", remote: "acme/box/a" },
    members: ["me/a", "me/_gone_x", "box/a"],
    body: { text: "local/lead" },
    note: "local/x",
    peek: "local",
    relay: "me/relay",
    unread: { "me/lead": 1 },
    id: "local/x",
  })
})

test("local/ and me/ strip alike, and a # segment is a topic", () => {
  expect([stripLocal("local/a"), stripLocal("me/a"), stripLocal("me/"), stripLocal("acme/a"), stripLocal("locally/a")]).toEqual(["a", "a", "", null, null])
  expect([withoutLocal("me/a"), withoutLocal("box/a")]).toEqual(["a", "box/a"])
  expect([hasTopic("local/#news"), hasTopic("acme/#x"), hasTopic("local/news")]).toEqual([true, true, false])
})
