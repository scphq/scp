import { expect, spyOn, test } from "bun:test"
import { BROKER_STOPPING, brokerStopping, parseFrame, RelayError } from "./protocol"

const nested = (levels: number, id: number | string = 9) =>
  `{"jsonrpc":"2.0","id":${JSON.stringify(id)},"method":"obj_create","params":{"title":${"[".repeat(levels - 2)}"x"${"]".repeat(levels - 2)}}}`
const refused = (id: string | number | null, message: string) => ({
  refusal: { jsonrpc: "2.0" as const, id, error: { code: -32602, message, data: { code: "invalid_params" as const } } },
})
const parseError = { refusal: { jsonrpc: "2.0" as const, id: null, error: { code: -32700, message: "parse error" } } }

test("127 levels parse and 128 are refused under the request's id", () => {
  expect("value" in parseFrame(nested(127))).toBe(true)
  expect(parseFrame(nested(128))).toEqual(refused(9, "a request nests at most 127 deep"))
  expect(parseFrame(nested(5000, "deep"))).toEqual(refused("deep", "a request nests at most 127 deep"))
  expect("value" in parseFrame(`{"id":1,"t":"${"[".repeat(500)}"}`)).toBe(true)
})

test("a number past the double range is refused, one that underflows is not", () => {
  expect(parseFrame(`{"jsonrpc":"2.0","id":"n","method":"obj_create","params":{"estimate":1e309}}`)).toEqual(refused("n", "a number is out of range"))
  expect(parseFrame(`{"jsonrpc":"2.0","method":"obj_create","params":{"estimate":-1e400},"id":4}`)).toEqual(refused(4, "a number is out of range"))
  expect(parseFrame(`[{"jsonrpc":"2.0","id":1,"params":[1e309]}]`)).toEqual(refused(null, "a number is out of range"))
  expect(parseFrame(`{"id":{"x":1},"params":[1E309]}`)).toEqual(refused(null, "a number is out of range"))
  expect(parseFrame(`{"id":1,"params":[1e-400,"1e309",1.7976931348623157e308]}`)).toEqual({ value: { id: 1, params: [0, "1e309", 1.7976931348623157e308] } })
})

test("the first fault in the text decides the message", () => {
  expect(parseFrame(`{"id":1,"a":1e309,"b":${"[".repeat(200)}${"]".repeat(200)}}`)).toEqual(refused(1, "a number is out of range"))
  expect(parseFrame(`{"id":1,"b":${"[".repeat(200)}${"]".repeat(200)},"a":1e309}`)).toEqual(refused(1, "a request nests at most 127 deep"))
})

test("anything else that is not JSON is a parse error", () => {
  for (const text of [`{"id":1,"params":[1e309`, "{not json", `${nested(128)}x`]) expect(parseFrame(text)).toEqual(parseError)
})

test("a text too deep for the runtime's parser is still refused under its id", () => {
  const original = JSON.parse
  const parse = spyOn(JSON, "parse").mockImplementation((text: string) => {
    if (text.length > 1000) throw new RangeError("Maximum call stack size exceeded.")
    return original(text)
  })
  try {
    expect(parseFrame(nested(5000, 3))).toEqual(refused(3, "a request nests at most 127 deep"))
    expect(parseFrame(`{"id":3,"x":${"[".repeat(5000)}`)).toEqual(parseError)
    expect(parseFrame(`{"id":3,"x":"${"a".repeat(2000)}"}`)).toEqual(parseError)
  } finally {
    parse.mockRestore()
  }
})

test("only an unauthorized refusal with the stopping broker's exact text is its refusal", () => {
  expect(BROKER_STOPPING).toBe("the relay broker is stopping")
  expect(brokerStopping(new RelayError("unauthorized", BROKER_STOPPING))).toBe(true)
  expect(brokerStopping(new RelayError("unauthorized", "the wake ticket is unknown or spent"))).toBe(false)
  expect(brokerStopping(new RelayError("unauthorized", `${BROKER_STOPPING}.`))).toBe(false)
  expect(brokerStopping(new RelayError("unavailable", BROKER_STOPPING))).toBe(false)
  expect(brokerStopping(new Error(BROKER_STOPPING))).toBe(false)
})
