import { existsSync, mkdirSync, writeFileSync } from "node:fs"
import { createRequire } from "node:module"
import { dirname, join } from "node:path"

/** the OpenCode binary of the opencode-ai devDependency's platform package, which its skipped postinstall would have linked */
export function opencodeBin(): string | undefined {
  try {
    const wrapper = createRequire(import.meta.path).resolve("opencode-ai/package.json")
    const os = process.platform === "win32" ? "windows" : process.platform
    for (const name of [`opencode-${os}-${process.arch}`, `opencode-${os}-${process.arch}-baseline`, `opencode-${os}-${process.arch}-musl`]) {
      try {
        const bin = join(dirname(createRequire(wrapper).resolve(`${name}/package.json`)), "bin", "opencode")
        if (existsSync(bin)) return bin
      } catch {}
    }
  } catch {}
  return undefined
}

/**
 * marks `dir`'s @opencode-ai/plugin as installed: OpenCode otherwise installs it, with its peer dependencies, into a config directory with
 * plugins before the first session can start, in process, taking minutes and gigabytes resident; the scp plugin imports none of it
 */
export function lockPluginDependency(dir: string) {
  const dependencies = { "@opencode-ai/plugin": "*" }
  mkdirSync(join(dir, "node_modules"), { recursive: true })
  writeFileSync(join(dir, "package.json"), JSON.stringify({ dependencies }))
  writeFileSync(join(dir, "package-lock.json"), JSON.stringify({ lockfileVersion: 3, packages: { "": { dependencies } } }))
}
