import { CLI_NAME, drawHandle } from "@scp-dev/core"
import { readProcessKey, readSessionMarker, relayDir } from "@scp-dev/broker"
import { connectShell, localHandle, PS_UNREAD, RelayUsage, walkNow } from "./common"
import { codeHandles } from "./relay"
import {
  codeLookup,
  CODEX_THREAD_KEY,
  codexShell,
  harnessAt,
  readPsTable,
  initialClaim,
  sessionKey,
  SHELL_PS_TIMEOUT_MS,
  hookFormat,
  joinsOnly,
} from "./identity"

type Values = { harness?: unknown; json?: unknown; under?: unknown }

/**
 * `swarm join [<handle>]`: puts the harness session that runs this shell on the relay, as its hooks would claim it, and takes `handle` when
 * given (renaming it in place when it already joined), and with `--under` links it under that agent. Works for a session started before the
 * hooks were installed too
 */
export async function joinCommand(values: Values, positionals: string[], cwd: string, out: (line: string) => void): Promise<number> {
  if (positionals.length > 1) throw new RelayUsage(`${CLI_NAME} join takes one handle, or none to keep the session's name`)
  const handle = positionals[0] === undefined ? undefined : localHandle(positionals[0])
  const under = typeof values.under === "string" ? values.under : undefined
  const tool = `relay_join${handle || under ? ` {${[handle ? `name: "${handle}"` : "", under ? `under: "${under}"` : ""].filter(Boolean).join(", ")}}` : ""} (MCP)`
  const table = readPsTable(SHELL_PS_TIMEOUT_MS)
  const { keys, self, unread, harness } = walkNow(process.env, process.ppid, table)
  const codex = codexShell(process.env, harness)
  const key = self.at(-1)
  const match = key === undefined ? null : /^pid:(\d+):(.+)$/.exec(key)
  if (!match) {
    if (unread) throw new RelayUsage(`${CLI_NAME} join: ${PS_UNREAD}`)
    if (codex) throw new RelayUsage(`${CLI_NAME} join: the codex sandbox hides the harness; use ${tool} instead`)
    throw new RelayUsage(`${CLI_NAME} join runs in an agent session's shell: no harness process runs this shell`)
  }
  const dir = relayDir()
  const codes = codeHandles(process.env)
  const identify = (known: string | undefined) =>
    initialClaim({
      codes,
      ...(known ? { as: known } : {}),
      ...(typeof values.harness === "string" ? { harness: values.harness } : {}),
      fallbackHarness: "cli",
      readProcessKey,
      cwd,
      env: process.env,
      harnessPid: () => Number(match[1]),
      inferHarness: (pid) => harnessAt(pid, table ?? new Map()),
      psTable: () => table,
      startOf: () => match[2],
      lineageOf: () => keys.slice(Math.max(0, keys.indexOf(key!))),
    })
  const keyed = identify(readSessionMarker(dir, sessionKey(process.env, key!))?.handle)
  const identified = keyed.session.startsWith(CODEX_THREAD_KEY) ? identify(readSessionMarker(dir, keyed.session)?.handle) : keyed
  const initial = joinsOnly(process.env, hookFormat(identified.harness, identified.harness), () => table?.get(Number(match[1]))?.args)
    ? { ...identified, join_only: true }
    : identified
  const client = await connectShell(dir, tool, codex)
  try {
    const claim = initial.handle !== undefined ? initial : handle ? { ...initial, handle: drawHandle(initial.harness) } : await codeLookup(dir)(initial)
    const hello = await client.hello({ transient: true, claim, join: { ...(handle ? { handle } : {}), ...(under ? { under } : {}) } })
    const view = hello.endpoint!
    if (values.json === true) out(JSON.stringify(view, null, 2))
    else
      out(`joined as ${view.address}${view.parent ? ` under ${view.parent}` : ""}: peers can message it, and its hooks hand it new messages at turn boundaries`)
  } finally {
    client.close()
  }
  return 0
}
