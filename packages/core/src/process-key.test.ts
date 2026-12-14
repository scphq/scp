import { expect, test } from "bun:test"
import { canonical, linuxProcessKey, sameInstance, validProcessHint } from "./process-key"

const vectors = String.raw`
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-12:00:00-2023|-|pid:42:Mon-Jan-1-14:00:00-2024|-|111
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-05:30:00-2024|-|pid:42:Sun-Dec-31-20:30:00-2023|-|111
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-05:45:00-2024|-|pid:42:Mon-Jan-1-12:45:00-2024|-|111
1709164800|pid:42:u1709164800|pid:42:Thu-Feb-29-00:00:00-2024|-|pid:42:u1709164800|-|111
1710053999|pid:42:u1710053999|pid:42:Sun-Mar-10-01:59:59-2024|-|pid:42:u1710053999|-|111
1710054000|pid:42:u1710054000|pid:42:Sun-Mar-10-03:00:00-2024|-|pid:42:u1710054000|-|111
1730611800|pid:42:u1730611800|pid:42:Sun-Nov-3-01:30:00-2024|-|pid:42:u1730611800|-|111
1730615400|pid:42:u1730615400|pid:42:Sun-Nov-3-01:30:00-2024|-|pid:42:u1730615400|-|111
1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-11:45:00-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-14:15:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:14:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-23:59:59-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Tue-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-01-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jax-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-0-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-24:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:60:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:60-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024\n|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:opaque|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:u01704067200|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:u253402300800|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:u1704067201|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1677628800|pid:42:u1677628800|pid:42:Wed-Feb-29-00:00:00-2023|-|pid:42:u1677628800|-|010
4107542400|pid:42:u4107542400|pid:42:Mon-Feb-29-00:00:00-2100|-|pid:42:u4107542400|-|010
1704067200|pid:42:u1704067200|pid:42|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:042:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:2147483648:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:43:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:u1704067201|100
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067201|101
1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:43:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|-|010
-|-|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:u1704067200|001
-|-|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|-|000
-|-|pid:42:Sun-Dec-31-12:00:00-2023|-|pid:42:Sun-Dec-31-12:00:00-2023|-|001
1704067200|pid:42:u1704067200|pid:42:opaque|-|pid:42:opaque|-|001
1704067200|pid:42:u1704067200|pid:42:opaque|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:u1704067200|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-10|-|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:b0000000000000000000000001-10|111
1704067200|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:b0000000000000000000000002-10|pid:42:Mon-Jan-1-14:00:00-2024|-|010
1704067201|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-14:00:00-2024|pid:42:b0000000000000000000000001-10|001
1704067201|pid:42:b0000000000000000000000001-10|pid:42:Mon-Jan-1-00:00:00-2024|-|pid:42:Mon-Jan-1-14:00:00-2024|-|000
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-100|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-010|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b000000000000000000000001-10|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:b0000000000000000000000001-3w5e11264sgsg|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
1704067200|pid:42:b0000000000000000000000001-10|pid:42:bf5lxx1zz5pnorynqglhzmsp34-0|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
fmt|00000000000000000000000000000001|36|pid:42:b0000000000000000000000001-10
fmt|00000000000000000000000000000000|0|pid:42:b0000000000000000000000000-0
fmt|000102030405060708090a0b0c0d0e0f|1|pid:42:b000avh9he7dy896m08s18udxr-1
fmt|ffffffffffffffffffffffffffffffff|18446744073709551615|pid:42:bf5lxx1zz5pnorynqglhzmsp33-3w5e11264sgsf
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-23:59:59-2023|-|pid:42:Mon-Jan-1-14:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-11:59:59-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:14:59-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|111
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:02-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-14:00:02-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Sun-Dec-31-11:44:59-2023|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Mon-Jan-1-00:00:00-2024|pid:42:u1704067201|pid:42:Mon-Jan-1-00:00:01-2024|-|010
near|1704067200|pid:42:u1704067200|pid:42:Tue-Jan-1-00:00:01-2024|-|pid:42:Mon-Jan-1-00:00:00-2024|-|010
`

for (const line of vectors.split("\n").filter(Boolean)) {
  test(line, () => {
    const values = line.replaceAll("\\n", "\n").split("|")
    if (values[0] === "fmt") {
      expect(linuxProcessKey(42, BigInt(`0x${values[1]}`), BigInt(values[2]!))).toBe(values[3])
      return
    }
    const near = values[0] === "near"
    if (near) values.shift()
    const [s, key, p, left, q, right, bits] = values
    const observed = key === "-" ? undefined : { pid: 42, seconds: Number(s), key: key! }
    const a = left === "-" ? undefined : left
    const b = right === "-" ? undefined : right
    const platform = key!.startsWith("pid:42:b") ? "linux" : "darwin"
    expect(canonical(p!, a, observed, near)).toBe(bits![0] === "1" ? key : undefined)
    expect(canonical(q!, b, observed, near)).toBe(bits![1] === "1" ? key : undefined)
    expect(sameInstance(p!, a, q!, b, observed, near, platform)).toBe(bits![2] === "1")
    expect(sameInstance(q!, b, p!, a, observed, near, platform)).toBe(bits![2] === "1")
  })
}

test("a hint needs the same full PID and host platform", () => {
  const linux = linuxProcessKey(42, 0n, 0n)!
  expect(validProcessHint("pid:42:start", linux, "linux")).toBe(true)
  expect(validProcessHint("pid:42:start", linux, "darwin")).toBe(false)
  expect(validProcessHint("pid:42", linux)).toBe(false)
  expect(validProcessHint("pid:43:start", linux)).toBe(false)
  expect(validProcessHint("pid:42:start", "pid:42:u0", "linux")).toBe(false)
  expect(validProcessHint("pid:42:start", "pid:42:u0", "darwin")).toBe(true)
})
