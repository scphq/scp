import { closeSync, openSync, readSync } from "node:fs"
import { dirname, join, resolve } from "node:path"
import { executable, whichOnPath } from "./path-lookup"

type Env = Record<string, string | undefined>

function readShim(file: string): string | undefined {
  const fd = openSync(file, "r")
  try {
    const buffer = Buffer.alloc(4096)
    const size = readSync(fd, buffer, 0, buffer.length, 0)
    if (size < buffer.length) return buffer.toString("utf8", 0, size)
  } finally {
    closeSync(fd)
  }
}

const TARGET = /"%(?:~dp0|dp0%)\\([^"]+?)"\s+%[*]/
const HEADER = "echo off\ngoto start\n:find_dp0\nset dp0=%~dp0\nexit /b\n:start\nsetlocal\ncall :find_dp0\n"
const TITLE = "endlocal & goto #_undefined_# 2>nul || title %comspec% & "
const NPM = ['if exist "%dp0%\\node.exe" (', 'set "_prog=%dp0%\\node.exe"', ") else (", 'set "_prog=node"', ")", '"%_prog%" <target>'].join("\n")
const PNPM = ['if exist "%~dp0\\node.exe" (', '"%~dp0\\node.exe" <target>', ") else (", "node <target>", ")"].join("\n")

/** Match both branches so interpreter flags, environment settings and different fallback targets cannot be lost. */
function parseShim(text: string): { target: string; node: boolean } | undefined {
  const match = TARGET.exec(text)
  const target = match?.[1]
  if (!match || !target || /[\r\n]/.test(match[0]) || /[%:]/.test(target) || /^[\\/]/.test(target) || /<target>/i.test(text)) return
  const body = text
    .replaceAll(match[0], "<target>")
    .toLowerCase()
    .split(/\r?\n/)
    .map((line) => line.trim().replace(/^@/, "").replace(/[ \t]+/g, " "))
    .filter((line) => line && line !== "set pathext=%pathext:;.js;=;%")
    .join("\n")
  const command = body.startsWith(HEADER) ? body.slice(HEADER.length) : body
  if (command === "<target>" && /\.exe$/i.test(target)) return { target, node: false }
  if (command.replace(TITLE, "") === NPM || command.replace(/^setlocal\n/, "") === PNPM) return { target, node: true }
}

/** Resolve supported Windows batch shims to an executable and literal arguments. */
export function shimArgv(argv: string[], env: Env, platform = process.platform): { argv: string[] } | { problem: string } {
  const bin = argv[0]
  if (platform !== "win32" || !bin || !/\.(cmd|bat)$/i.test(bin)) return { argv }
  const problem = `${bin} is a Windows batch file that swarm cannot run: only npm-style shims (a .cmd that starts a node script or an .exe) are supported`
  if (!/\.cmd$/i.test(bin)) return { problem }
  try {
    const text = readShim(bin)
    const shim = text && parseShim(text)
    if (!shim) return { problem }
    const dir = dirname(bin)
    const target = resolve(dir, ...shim.target.split("\\"))
    if (!executable(target, platform)) return { problem }
    if (!shim.node) return { argv: [target, ...argv.slice(1)] }
    const sibling = join(dir, "node.exe")
    const node = executable(sibling, platform) ? sibling : whichOnPath("node", env, platform)
    if (!node || !/\.(exe|com)$/i.test(node)) return { problem }
    return { argv: [node, target, ...argv.slice(1)] }
  } catch {
    return { problem }
  }
}
