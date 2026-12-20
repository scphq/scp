import { closeSync, openSync, readSync } from "node:fs"
import { dirname, join, resolve } from "node:path"
import { CLI_NAME } from "@scp-dev/core"
import { executable, whichOnPath } from "./path-lookup"

type Env = Record<string, string | undefined>

function readShim(file: string): string | undefined {
  const fd = openSync(file, "r")
  try {
    const buffer = Buffer.alloc(4096)
    const size = readSync(fd, buffer, 0, buffer.length, 0)
    if (size < buffer.length) return buffer.toString("latin1", 0, size)
  } finally {
    closeSync(fd)
  }
}

const TARGET = /"%(?:~dp0|dp0%)\\([^"\r\n]+?)"[ \t]+%[*]/
const HEADER = "echo off\ngoto start\n:find_dp0\nset dp0=%~dp0\nexit /b\n:start\nsetlocal\ncall :find_dp0\n"
const PATHEXT = "set pathext=%pathext:;.js;=;%"
const NPM = [
  "",
  'if exist "%dp0%\\node.exe" (',
  'set "_prog=%dp0%\\node.exe"',
  ") else (",
  'set "_prog=node"',
  PATHEXT,
  ")",
  "",
  'endlocal & goto #_undefined_# 2>nul || title %comspec% & "%_prog%" <target>',
  "",
].join("\n")
const PNPM = ['if exist "%~dp0\\node.exe" (', '"%~dp0\\node.exe" <target>', ") else (", PATHEXT, "node <target>", ")", ""].join("\n")
const PNPM_NO_PATHEXT = PNPM.replace(`${PATHEXT}\n`, "")

/** both branches must agree on the interpreter, target and arguments */
function parseShim(text: string): { target: string; node: boolean } | undefined {
  const lines = text.replaceAll("\r\n", "\n")
  if (/[^\t\n\x20-\x7e]|[ \t]$|<target>/im.test(lines)) return
  const match = TARGET.exec(lines)
  const target = match?.[1]
  if (!match || !target || /[%:!^]/.test(target) || /^[\\/]/.test(target)) return
  const body = lines
    .replaceAll(match[0], "<target>")
    .toLowerCase()
    .replace(/^[ \t]*@?(?=.)/gm, "")
    .replace(/[ \t]+<target>/g, " <target>")
  const npm = match[0].startsWith('"%dp0%')
  if (npm && !body.startsWith(HEADER)) return
  const command = npm ? body.slice(HEADER.length) : body.replace(/^setlocal\n/, "")
  if (command === "<target>\n" && /\.exe$/i.test(target)) return { target, node: false }
  if (!match[0].endsWith('" %*')) return
  if (npm ? command === NPM : command === PNPM || command === PNPM_NO_PATHEXT) return { target, node: true }
}

/** the executable and literal arguments behind a supported Windows shim */
export function shimArgv(
  argv: string[],
  env: Env,
  platform = process.platform,
  which: (name: string) => string | undefined = (name) => whichOnPath(name, env, platform, ".JS"),
): { argv: string[] } | { problem: string } {
  const bin = argv[0]
  if (platform !== "win32" || !bin || !/\.(cmd|bat)$/i.test(bin)) return { argv }
  const problem = `${bin} is a Windows batch file that ${CLI_NAME} cannot run: only npm-style shims (a .cmd that starts a node script or an .exe) are supported`
  if (!/\.cmd$/i.test(bin)) return { problem }
  try {
    const text = readShim(bin)
    const shim = text && parseShim(text)
    if (!shim) return { problem }
    const dir = resolve(dirname(bin))
    const target = resolve(dir, ...shim.target.split("\\"))
    if (!executable(target, platform)) return { problem }
    if (!shim.node) return { argv: [target, ...argv.slice(1)] }
    const sibling = join(dir, "node.exe")
    const node = executable(sibling, platform) ? sibling : which("node")
    if (!node || !/\.(exe|com)$/i.test(node)) return { problem }
    return { argv: [node, target, ...argv.slice(1)] }
  } catch {
    return { problem }
  }
}
