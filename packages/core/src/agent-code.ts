/** the harness in words, by the short name a generated handle starts with */
const HARNESS_WORDS: ReadonlyMap<string, string> = new Map([
  ["agy", "Agy"],
  ["claude", "Claude"],
  ["claude-desktop", "Claude Desktop"],
  ["cli", "CLI"],
  ["codex", "Codex"],
  ["codex-desktop", "Codex Desktop"],
  ["cowork", "Cowork"],
  ["gemini", "Gemini"],
  ["grok", "Grok"],
  ["hook", "Hook"],
  ["kimi", "Kimi"],
  ["mcp", "MCP"],
  ["muse", "Muse"],
  ["opencode", "OpenCode"],
  ["pi", "Pi"],
  ["shell", "Shell"],
  ["t3code", "T3 Code"],
])

/** six lowercase hex digits with a digit and a letter among them, so a folder named `facade` or `202612` is no code, then the broker's `-<n>` */
const CODED = /^(.+)-((?=[a-f]*[0-9])(?=[0-9]*[a-f])[0-9a-f]{6}(?:-(?:[2-9]|[1-9][0-9]{1,2}))?)$/

/** 24 random bits, rejecting codes that look like words or numbers. */
export function drawCode(): string {
  for (;;) {
    const bytes = crypto.getRandomValues(new Uint8Array(3))
    const code = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("")
    if (/[0-9]/.test(code) && /[a-f]/.test(code)) return code
  }
}

export function drawHandle(harness: string): string {
  const short = harness === "claude-code" ? "claude" : harness === "claude-cowork" ? "cowork" : harness
  const prefix =
    short
      .toLowerCase()
      .replace(/[^a-z0-9._-]+/g, "-")
      .replace(/^[^a-z0-9]+/, "")
      .slice(0, 56)
      .replace(/[-.]+$/, "") || "agent"
  return `${prefix}-${drawCode()}`
}

/** "Claude 3fa9c2" for `local/claude-3fa9c2`; null when the handle is not a known harness and a code */
export function codeLabel(address: string | null | undefined): string | null {
  const [, short, code] = CODED.exec(address?.slice(address.lastIndexOf("/") + 1) ?? "") ?? []
  const words = short && HARNESS_WORDS.get(short)
  return words ? `${words} ${code}` : null
}

/** the title of an agent as a reader sees it: its own, else the label of its code. For display only, never stored or sent as a title */
export function shownTitle(e: { address?: string | null; title?: string | null }): string | null {
  return e.title || codeLabel(e.address)
}
