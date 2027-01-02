import table from "./side-chat-limits.json"

export function sideChatProgram(harness: string) {
  return table.find((entry) => entry.names.includes(harness))
}

function supported(version: string, floor: string) {
  const minimum = floor.split(".").map(Number)
  const parts = version.split(".").map(Number)
  if (parts.join(".") !== version || !parts.every(Number.isSafeInteger)) return false
  const at = parts.findIndex((part, i) => part !== minimum[i])
  return at < 0 || parts[at]! > minimum[at]!
}

export function sideChatLimits(harness: string, version: string | null) {
  const entry = sideChatProgram(harness)
  if (!entry) {
    const name = /^[A-Za-z0-9._-]{1,40}$/.test(harness) ? harness : "this harness"
    return `Side chats are not available for ${name} yet. Send the agent a normal message.`
  }
  const output = version?.trim() ?? ""
  const pattern = new RegExp(entry.pattern)
  const number = pattern.exec(output)?.[1]
  if (number && supported(number, entry.floor)) return entry
  const release = output.match(/\d+\.\d+\.\d+([-+][\w.+-]+)/)
  const reported = output.length <= 100 && (number ?? (release && pattern.test(output.replace(release[1]!, "")) && release[0]))
  const reason = reported ? ` (found ${reported})` : ", but its version could not be read"
  return `Side chats need ${entry.label} ${entry.floor} or newer${reason}. Update it or send the agent a normal message.`
}

export function sideChatArgs(argv: string[], flags: string[]) {
  const at = argv[0] === "codex" || argv[0] === "opencode" ? 2 : 1
  return [...argv.slice(1, at), ...flags, ...argv.slice(at)]
}

export async function codexChatFlags(flags: string[], check: (args: string[]) => Promise<string | null>) {
  async function servers(args: string[]) {
    // Only exec accepts --ignore-rules.
    const output = await check([...args.filter((arg) => arg !== "--ignore-rules"), "mcp", "list", "--json"])
    if (!output) return null
    try {
      const list = JSON.parse(output)
      if (!Array.isArray(list) || !list.every((s) => typeof s?.name === "string" && /^[A-Za-z0-9_-]+$/.test(s.name))) return null
      return list as { name: string; enabled?: unknown }[]
    } catch {
      return null
    }
  }
  const list = await servers(flags)
  if (!list) return null
  const limited = [...flags, ...list.flatMap(({ name }) => ["-c", `mcp_servers.${name}.enabled=false`])]
  const verified = await servers(limited)
  if (!verified?.every((server) => server.enabled === false)) return null
  const disabled = new Set(verified.map((server) => server.name))
  return list.every((server) => disabled.has(server.name)) ? limited : null
}
