import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { RelayCore } from "./core"

function core() {
  const db = new Database(":memory:")
  const relay = new RelayCore({ all: <T>(query: string, ...params: (string | number | null)[]) => db.query(query).all(...params) as T[] }, { hash: (v) => v })
  relay.migrate()
  return relay
}

test("a publish refuses a subscriber its judge did not admit and delivers to the others", () => {
  const relay = core()
  const a = relay.claim({ handle: "a" }).endpoint.id
  const b = relay.claim({ handle: "b" }).endpoint.id
  const c = relay.claim({ handle: "c" }).endpoint.id
  relay.topicCreate({ kind: "endpoint", id: a, auth: "session" }, { topic: "local/#t", open: "org" })
  relay.subscribe(b, { topic: "local/#t" })
  relay.subscribe(c, { topic: "local/#t" })
  const sent = relay.publish(a, { to: "local/#t", body: "judged" }, {}, (to) => to !== c)
  expect(sent).toMatchObject({ reached: 1, refused: 1, refusals: [{ address: "local/c", code: "judge_refused" }] })
  expect(relay.inbox(b).map((m) => m.body.text)).toEqual(["judged"])
  expect(relay.inbox(c)).toEqual([])
})

test("a subscribe whose replay fails part way leaves no subscription and no delivery", () => {
  const db = new Database(":memory:")
  let left = Infinity
  const sql = {
    all: <T>(query: string, ...params: (string | number | null)[]) => {
      if (query.startsWith("INSERT INTO deliveries") && left-- <= 0) throw new Error("disk full")
      return db.query(query).all(...params) as T[]
    },
  }
  const relay = new RelayCore(sql, { hash: (v) => v, transaction: (fn) => db.transaction(fn)() })
  relay.migrate()
  const a = relay.claim({ handle: "a" }).endpoint.id
  const b = relay.claim({ handle: "b" }).endpoint.id
  relay.topicCreate({ kind: "endpoint", id: a, auth: "session" }, { topic: "local/#t", open: "org", retain: 2 })
  for (const body of ["one", "two"]) relay.publish(a, { to: "local/#t", body })
  left = 1
  expect(() => relay.subscribe(b, { topic: "local/#t", replay: true })).toThrow("disk full")
  expect(relay.topics(b).topics).toMatchObject([{ subscribers: 1, subscribed: false }])
  expect(relay.inbox(b)).toEqual([])
  left = Infinity
  expect(relay.subscribe(b, { topic: "local/#t", replay: true })).toMatchObject({ replayed: 2 })
})
