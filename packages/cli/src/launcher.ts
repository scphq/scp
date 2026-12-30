import { closeSync, openSync, readSync, realpathSync } from "node:fs"
import { basename, dirname, join } from "node:path"
import { executable } from "./path-lookup"
import { shimArgv } from "./win-shim"

type Env = Record<string, string | undefined>

/** how a harness started without the login shell's PATH runs `swarm`: `argv` is the prefix, `node` the interpreter when it needed one */
export interface Launcher {
  argv: string[]
  node?: string
  /** why the launcher could not resolve the script or shim */
  problem?: string
}

function real(path: string): string {
  try {
    return realpathSync(path)
  } catch {
    return path
  }
}

/** the first line of `file` when it starts with `#!` */
function shebang(file: string): string | undefined {
  let fd: number | undefined
  try {
    fd = openSync(file, "r")
    const head = Buffer.alloc(256)
    const read = readSync(fd, head, 0, head.length, 0)
    const text = head.subarray(0, read).toString("utf8")
    return text.startsWith("#!") ? text.slice(2).split("\n")[0]!.trim() : undefined
  } catch {
    return undefined
  } finally {
    if (fd !== undefined) closeSync(fd)
  }
}

/** a per-shell directory that disappears with the shell (fnm's multishells) */
const TRANSIENT = /\/[^/]*multishells?[^/]*\//

/** a path that outlives this shell: kept as found (a version manager's shim or Homebrew's link survives upgrades), resolved when it lives in a per-shell directory */
function lasting(path: string): string {
  return TRANSIENT.test(path) ? real(path) : path
}

/** the node a shebang names: an absolute interpreter as is, `env node` the one next to `bin` or in its install prefix's bin, else on PATH */
function nodeFor(line: string, bin: string, target: string, which: (name: string) => string | undefined): string | undefined {
  const words = line.split(/\s+/).filter(Boolean)
  const program = words[0] ?? ""
  if (basename(program) !== "env" && /^\//.test(program)) return executable(program) ? program : undefined
  for (const dir of [dirname(bin), join(dirname(target), "..", "..", "..", "..", "..", "bin")]) {
    const sibling = join(dir, "node")
    if (executable(sibling)) return sibling
  }
  return which("node")
}

/**
 * the argv prefix a GUI app can run without the login shell's PATH, including the interpreter for node scripts and npm shims
 * a native build or a Volta shim runs as `bin` itself
 */
export function launcher(bin: string, env: Env, which: (name: string) => string | undefined, platform = process.platform): Launcher {
  if (platform === "win32" && /\.(cmd|bat)$/i.test(bin)) {
    const command = shimArgv([bin], env, platform, which)
    if ("problem" in command) return { argv: [bin], problem: command.problem }
    return command.argv.length === 2 ? { argv: command.argv, node: command.argv[0]! } : command
  }
  const target = real(bin)
  const line = shebang(target)
  if (!line || !/(^|[\s/])node(\s|$)/.test(line)) return { argv: [lasting(bin)] }
  const node = nodeFor(line, bin, target, which)
  if (!node) return { argv: [bin], problem: `${bin} is a node script and no node was found next to it or on PATH (${env.PATH ?? ""})` }
  const stable = lasting(node)
  return { argv: [stable, target], node: stable }
}
