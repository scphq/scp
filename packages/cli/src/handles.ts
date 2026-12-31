import { relayDir } from "@scp-dev/broker"
import { CLI_NAME } from "@scp-dev/core"
import { lstatSync } from "node:fs"
import { join } from "node:path"
import { configDir, type Env, type HandleMode, setSetupConfig } from "./relay"

type Fresh = "existing" | HandleMode

export function freshHandles({ found, token, ci }: { found: string[]; token: boolean; ci: string | undefined }): Fresh {
  if (found.length) return "existing"
  return token || (ci && ci !== "0" && ci !== "false") ? "folder" : "code"
}

function present(path: string): boolean {
  try {
    lstatSync(path)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code !== "ENOENT"
  }
}

export function initialHandles(env: Env, token: boolean, evidence: string[], policyDir?: string): Fresh {
  if (!env.HOME && !env.XDG_CONFIG_HOME) return "existing"
  const config = configDir(env)
  const paths = [join(config, "config.json"), ...evidence]
  const states = new Set([relayDir(env), relayDir({ HOME: env.HOME, XDG_STATE_HOME: env.XDG_STATE_HOME }), relayDir({ HOME: env.HOME })])
  const policies = new Set([config])
  if (policyDir) policies.add(policyDir)
  else if (env.HOME) policies.add(join(env.HOME, ".config", "scp"))
  for (const dir of states) {
    paths.push(join(dir, "relay.db"), join(dir, "setup.json"), join(dir, "claude-version"))
    policies.add(dir)
  }
  for (const dir of policies) paths.push(join(dir, "policy.json"), join(dir, "wakers.json"), join(dir, "runners.json"))
  if (env.SCP_RUNNERS_FILE) paths.push(env.SCP_RUNNERS_FILE)
  return freshHandles({ found: paths.filter(present), token, ci: env.CI })
}

export function applyFreshHandles(env: Env, fresh: Fresh, out: (line: string) => void): void {
  if (fresh === "code") {
    setSetupConfig(env, undefined, "code")
    out(
      `New sessions get short names like claude-3fa9c2 in Claude Code and Codex. Other harnesses keep folder names. To use folder names for all, run \`${CLI_NAME} setup --handles folder --write\`.`,
    )
  } else if (fresh === "folder") {
    out(
      `To give new Claude Code and Codex sessions short names like claude-3fa9c2, run \`${CLI_NAME} setup --handles code --write\`. Other harnesses keep folder names.`,
    )
  }
}
