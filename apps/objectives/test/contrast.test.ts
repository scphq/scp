import { describe, expect, test } from "bun:test";

const css = await Bun.file(new URL("../src/ui/styles.css", import.meta.url)).text();

function tokens(block: string): Record<string, string> {
  return Object.fromEntries([...block.matchAll(/--([a-z0-9-]+):\s*(#[0-9a-f]{6})/gi)].map((m) => [m[1]!, m[2]!]));
}

const light = tokens(css.slice(css.indexOf(":root {"), css.indexOf("}", css.indexOf(":root {"))));
const darkAt = css.indexOf(':root[data-theme="dark"] {');
const dark = { ...light, ...tokens(css.slice(darkAt, css.indexOf("}", darkAt))) };
const media = css.slice(css.indexOf("@media (prefers-color-scheme: dark)"), darkAt);

function lum(hex: string): number {
  const c = [1, 3, 5].map((i) => Number.parseInt(hex.slice(i, i + 2), 16) / 255).map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * c[0]! + 0.7152 * c[1]! + 0.0722 * c[2]!;
}

export function ratio(a: string, b: string): number {
  const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
  return (x! + 0.05) / (y! + 0.05);
}

const TEXT: [string, string][] = [
  ["fg", "bg"],
  ["ink", "bg"],
  ["dim", "bg"],
  ["dim", "bg-side"],
  ["dim", "surface"],
  ["dim", "bg-pop"],
  ["muted", "bg"],
  ["muted", "bg-pop"],
  ["acc", "bg"],
  ["warn", "bg"],
  ["ok", "bg"],
  ["risk", "bg"],
  ["acc-fg", "acc"],
];
const GRAPHICS = ["s-triage", "s-todo", "s-started", "s-review", "s-done", "faint"];

describe.each([
  ["light", light],
  ["dark", dark],
] as const)("contrast, %s theme", (_name, t) => {
  test("text meets 4.5:1", () => {
    for (const [fg, bg] of TEXT) expect({ pair: `${fg} on ${bg}`, ok: ratio(t[fg]!, t[bg]!) >= 4.5 }).toEqual({ pair: `${fg} on ${bg}`, ok: true });
  });
  test("state marks and control borders meet 3:1", () => {
    for (const g of GRAPHICS) expect({ g, ok: ratio(t[g]!, t.bg!) >= 3 }).toEqual({ g, ok: true });
  });
});

test("the system dark theme and the forced one agree", () => {
  expect(tokens(media)).toEqual(tokens(css.slice(darkAt, css.indexOf("}", darkAt))));
});

test("avatar swatches carry white initials at 4.5:1", async () => {
  const kit = await Bun.file(new URL("../src/ui/kit.tsx", import.meta.url)).text();
  const swatch = [...kit.slice(kit.indexOf("const SWATCH")).matchAll(/"(#[0-9a-f]{6})"/gi)].slice(0, 8).map((m) => m[1]!);
  expect(swatch.length).toBe(8);
  for (const c of swatch) expect({ c, ok: ratio("#ffffff", c) >= 4.5 }).toEqual({ c, ok: true });
});
