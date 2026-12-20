import { accessSync, constants, statSync } from "node:fs"
import { delimiter, join, win32 } from "node:path"

type Env = Record<string, string | undefined>

export function executable(path: string, platform = process.platform): boolean {
  try {
    if (platform !== "win32") accessSync(path, constants.X_OK)
    return statSync(path).isFile()
  } catch {
    return false
  }
}

function variable(env: Env, key: string): string | undefined {
  if (env[key] !== undefined) return env[key]
  const name = Object.keys(env).find((name) => name.toUpperCase() === key)
  return name ? env[name] : undefined
}

export function pathCandidates(name: string, platform: NodeJS.Platform, env: Env = {}): string[] {
  if (platform !== "win32" || win32.extname(name)) return [name]
  const extensions = new Map<string, string>()
  for (const entry of (variable(env, "PATHEXT") ?? "").split(";")) {
    const ext = entry.trim()
    if (!/^\.[^\\/:*?"<>|\s]+$/.test(ext)) continue
    const key = ext.toUpperCase()
    if (!extensions.has(key)) extensions.set(key, ext)
  }
  const suffixes = extensions.size ? [...extensions.values()] : [".COM", ".EXE", ".BAT", ".CMD"]
  return suffixes.map((ext) => name + ext)
}

export function whichOnPath(name: string, env: Env, platform = process.platform): string | undefined {
  const names = pathCandidates(name, platform, env)
  const dirs = platform === "win32" ? variable(env, "PATH") : env.PATH
  for (const dir of (dirs ?? "").split(platform === "win32" ? ";" : delimiter)) {
    if (!dir) continue
    for (const candidate of names) {
      const path = join(dir, candidate)
      if (executable(path, platform)) return path
    }
  }
  return undefined
}

export function defaultProgram(name: string, env: Env, platform = process.platform): string | undefined {
  return platform === "win32" ? whichOnPath(name, env, platform) : name
}
