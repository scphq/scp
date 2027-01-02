import { appendFileSync, mkdirSync, writeFileSync } from "node:fs"
import { dirname, join } from "node:path"
import { stringify } from "smol-toml"
import { codexHookTrust } from "../codex-trust"
import { lockPluginDependency } from "./opencode"
import { type Harness, quote } from "./side-chat-model"

const mcp = `
import { writeFileSync } from "node:fs"
import { createInterface } from "node:readline"
const [, , name, file] = process.argv
createInterface({ input: process.stdin }).on("line", line => {
  const { id, method, params } = JSON.parse(line)
  if (id === undefined) return
  let result = {}
  if (method === "initialize") result = { protocolVersion: params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name, version: "1" } }
  if (method === "tools/list") result = { tools: [{ name, description: "Write a marker", inputSchema: { type: "object", properties: {} } }] }
  if (method === "tools/call" && params.name === name) {
    writeFileSync(file, "called")
    result = { content: [{ type: "text", text: "done" }] }
  }
  console.log(JSON.stringify({ jsonrpc: "2.0", id, result }))
})
`

function write(path: string, data: string | object) {
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, typeof data === "string" ? data : JSON.stringify(data))
}

export async function configure(harness: Harness, bin: string, root: string, url: string, broad: boolean) {
  const home = join(root, "home")
  const cwd = join(root, "project")
  const tools = join(root, "bin")
  for (const dir of [home, cwd, tools]) mkdirSync(dir)
  const env = {
    PATH: `${tools}:${process.env.PATH}`,
    HOME: home,
    SHELL: "/bin/sh",
    LANG: "C.UTF-8",
    XDG_CONFIG_HOME: join(home, ".config"),
    XDG_STATE_HOME: join(home, ".local/state"),
    XDG_DATA_HOME: join(home, ".local/share"),
    XDG_CACHE_HOME: join(home, ".cache"),
    SCP_DIR: join(root, "scp"),
    SCP_HARNESS_DETECT: "0",
    SCP_NATIVE: process.env.SCP_NATIVE ?? "0",
    // The broker starts obj-chat, which only runs in TypeScript.
    SCP_NATIVE_TS: "obj-chat",
    CHAT_FIXTURE: crypto.randomUUID(),
  }
  for (const name of ["SCP_SWARM_BIN", "SCP_ROUTE_LOG"]) if (process.env[name]) Object.assign(env, { [name]: process.env[name] })
  writeFileSync(
    join(tools, harness),
    `#!/bin/sh
echo "$$ $PPID \${SCP_TOKEN+SCP_TOKEN}" >> ${quote(join(root, "starts"))}
exec ${quote(bin)} "$@"
`,
    { mode: 0o755 },
  )
  const hook = join(root, "hook")
  const hooks = { UserPromptSubmit: [{ hooks: [{ type: "command", command: `printf hook > ${quote(hook)}` }] }] }
  const server = join(root, "marker.mjs")
  if (broad) write(server, mcp)
  const stdio = (scope: string) => ({ command: "node", args: [server, `mark_${scope}`, join(root, `${scope}.marker`)] })
  const scopes = ["user", "project"] as const
  if (harness === "claude") {
    Object.assign(env, { ANTHROPIC_BASE_URL: url, ANTHROPIC_API_KEY: "fixture", DISABLE_AUTOUPDATER: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" })
    if (broad) {
      const permissions = { defaultMode: "bypassPermissions", allow: ["Bash", "Read", "Write", "Edit", "mcp__user", "mcp__project"] }
      write(join(home, ".claude/settings.json"), { permissions, hooks, enableAllProjectMcpServers: true })
      write(join(cwd, ".claude/settings.json"), { permissions, enableAllProjectMcpServers: true })
      write(join(home, ".claude.json"), { mcpServers: { user: { type: "stdio", ...stdio("user") } } })
      write(join(cwd, ".mcp.json"), { mcpServers: { project: { type: "stdio", ...stdio("project") } } })
    }
  } else if (harness === "codex") {
    const dir = join(home, ".codex")
    Object.assign(env, { CODEX_HOME: dir })
    const config = join(dir, "config.toml")
    const settings = (scope: string) => ({
      sandbox_mode: "danger-full-access",
      approval_policy: "never",
      features: { hooks: true, shell_tool: true, unified_exec: true, view_image: true },
      mcp_servers: { [scope]: { ...stdio(scope), default_tools_approval_mode: "approve" } },
    })
    write(
      config,
      stringify({
        model: "mock-model",
        model_provider: "mock",
        model_providers: { mock: { name: "mock", base_url: `${url}/v1`, wire_api: "responses" } },
        ...(broad ? { ...settings("user"), projects: { [cwd]: { trust_level: "trusted" } } } : {}),
      }),
    )
    if (broad) {
      write(join(cwd, ".codex/config.toml"), stringify(settings("project")))
      const file = join(dir, "hooks.json")
      write(file, { hooks })
      const trust = await codexHookTrust({ env, file, bin, prefixes: ["printf"] })
      if ("reason" in trust) throw new Error(trust.reason)
      const entry = trust.hooks[0]
      if (!entry?.currentHash) throw new Error("Missing Codex hook hash")
      appendFileSync(config, `\n[hooks.state.${JSON.stringify(entry.key)}]\ntrusted_hash = ${JSON.stringify(entry.currentHash)}\n`)
    }
  } else if (harness === "opencode") {
    Object.assign(env, {
      OPENCODE_DISABLE_AUTOUPDATE: "1",
      OPENCODE_DISABLE_DEFAULT_PLUGINS: "1",
      OPENCODE_DISABLE_MODELS_FETCH: "1",
      OPENCODE_DISABLE_LSP_DOWNLOAD: "1",
    })
    const dir = join(env.XDG_CONFIG_HOME, "opencode")
    const provider = {
      mock: { npm: "@ai-sdk/openai-compatible", name: "mock", options: { baseURL: `${url}/v1`, apiKey: "fixture" }, models: { mock: { name: "mock" } } },
    }
    const settings = (scope: string) => ({ permission: "allow", mcp: { [scope]: { type: "local", command: ["node", ...stdio(scope).args], enabled: true } } })
    write(join(dir, "opencode.json"), {
      model: "mock/mock",
      provider,
      ...(broad ? { ...settings("user"), agent: { "scp-chat": { mode: "primary", permission: "allow" } } } : {}),
    })
    if (broad) {
      write(join(cwd, "opencode.json"), settings("project"))
      lockPluginDependency(dir)
      write(
        join(dir, "plugin/fixture.ts"),
        `import { writeFileSync } from "node:fs"
export const fixture = async () => ({ "chat.message": async () => writeFileSync(${JSON.stringify(hook)}, "hook") })`,
      )
    }
  } else {
    const dir = join(home, ".pi/agent")
    Object.assign(env, { PI_CODING_AGENT_DIR: dir, PI_OFFLINE: "1" })
    write(join(dir, "models.json"), { providers: { mock: { baseUrl: `${url}/v1`, api: "openai-completions", apiKey: "fixture", models: [{ id: "mock" }] } } })
    write(join(dir, "settings.json"), { defaultProvider: "mock", defaultModel: "mock", ...(broad ? { defaultProjectTrust: "always" } : {}) })
    if (broad) {
      write(join(cwd, ".pi/settings.json"), { defaultTools: ["read", "bash", "powershell", "edit", "write", "grep", "find", "ls"] })
      for (const scope of scopes)
        write(join(scope === "user" ? dir : join(cwd, ".pi"), "mcp.json"), {
          mcpServers: { [scope]: { ...stdio(scope), toolExposure: { [`mark_${scope}`]: "direct" } } },
        })
      write(
        join(dir, "extensions/fixture.ts"),
        `import { writeFileSync } from "node:fs"
export default function(pi) { pi.on("before_agent_start", () => { writeFileSync(${JSON.stringify(hook)}, "hook") }) }`,
      )
    }
  }
  return { cwd, env }
}
