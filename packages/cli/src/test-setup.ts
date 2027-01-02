import { mkdtempSync, rmSync, statSync, symlinkSync } from "node:fs"
import { tmpdir } from "node:os"
import { isAbsolute, join } from "node:path"

const nativeMcp = process.env.SCP_MCP_BIN
if (process.env.SCP_MCP_REQUIRE === "1") {
  if (!nativeMcp || !isAbsolute(nativeMcp) || !Bun.which(nativeMcp) || !statSync(nativeMcp).isFile())
    throw new Error("SCP_MCP_REQUIRE=1 requires SCP_MCP_BIN to name an executable file by absolute path")
}

// No test may reach the developer's real broker, policy or harness configs.
const home = mkdtempSync(join(tmpdir(), "scp-cli-test-"))
process.env.HOME = home
process.env.XDG_CONFIG_HOME = join(home, ".config")
process.env.XDG_STATE_HOME = join(home, ".local", "state")
process.env.XDG_DATA_HOME = join(home, ".local", "share")
process.env.CLAUDE_CONFIG_DIR = join(home, ".claude")
process.env.CODEX_HOME = join(home, ".codex")
process.env.GEMINI_CLI_HOME = home
/** a native `swarm` for the tests that run it, read before the SCP variables are cleared */
export const swarmBinary = process.env.SCP_SWARM_BIN
export const objNativeReview = process.env.SCP_OBJ_NATIVE_REVIEW
export const codexBinary = process.env.SCP_TEST_CODEX_BIN
export const codexVersion = process.env.SCP_TEST_CODEX_VERSION
export const requireCodex = process.env.SCP_REQUIRE_CODEX_E2E === "1"
export const sideChatBinaries = {
  claude: process.env.SCP_TEST_CLAUDE_BIN,
  codex: codexBinary,
  opencode: process.env.SCP_TEST_OPENCODE_BIN,
  pi: process.env.SCP_TEST_PI_BIN,
}
export const requireSideChat = process.env.SCP_REQUIRE_SIDE_CHAT_E2E === "1"
/** with SCP_CLI_NATIVE=1, every CLI the tests start routes the verbs the native `swarm` registers to it, logging to SCP_ROUTE_LOG */
export const nativeCli = process.env.SCP_CLI_NATIVE === "1" && swarmBinary !== undefined
const routeLog = process.env.SCP_ROUTE_LOG
for (const key of Object.keys(process.env)) if (key.startsWith("SCP_")) delete process.env[key]
process.env.SCP_HARNESS_DETECT = "0"
// A loaded machine's free memory would add warnings to every `swarm claude --bg` a test runs; tests that check them set their own.
process.env.SCP_MEMORY_FREE_PCT = "100"
// Unset runs native wherever a native swarm resolves, so the TypeScript runs say so; tests of the default unset it themselves.
process.env.SCP_NATIVE = "0"
// With a native MCP server binary given, every `swarm mcp` the tests start runs on it.
if (nativeMcp) Object.assign(process.env, { SCP_NATIVE: "1", SCP_MCP_BIN: nativeMcp })
if (nativeCli) Object.assign(process.env, { SCP_NATIVE: "1", SCP_SWARM_BIN: swarmBinary, ...(routeLog ? { SCP_ROUTE_LOG: routeLog } : {}) })
process.on("exit", () => rmSync(home, { recursive: true, force: true }))

export function nativeDir(path: string): string {
  return process.platform === "win32" ? `C:${path.replaceAll("/", "\\")}` : path
}

let tools: string | undefined

/** Only the fixture supplies harnesses, even when one is installed in /usr/bin. */
export function harnessPath(bin?: string): string {
  if (!tools) {
    const dir = mkdtempSync(join(home, "tools-"))
    for (const name of ["sh", "env", "ps", "cat", "grep", "sort", "touch", "sleep"]) {
      const path = Bun.which(name, { PATH: "/usr/bin:/bin" })
      if (!path) throw new Error(`Missing system tool: ${name}`)
      symlinkSync(path, join(dir, name))
    }
    tools = dir
  }
  return bin ? `${bin}:${tools}` : tools
}
