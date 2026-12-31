import { afterEach, beforeEach, expect, test } from "bun:test"
import { spawnSync } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, relative } from "node:path"
import { CLI_NAME } from "@scp-dev/core"
import { launcher } from "./launcher"
import { whichOnPath } from "./path-lookup"
import { shimArgv } from "./win-shim"

const head = ["@ECHO off", "GOTO start", ":find_dp0", "SET dp0=%~dp0", "EXIT /b", ":start", "SETLOCAL", "CALL :find_dp0"]
const title = "endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "
const script = "node_modules\\fixture\\echo.js"
const npm = [
  ...head,
  "",
  'IF EXIST "%dp0%\\node.exe" (',
  '  SET "_prog=%dp0%\\node.exe"',
  ") ELSE (",
  '  SET "_prog=node"',
  "  SET PATHEXT=%PATHEXT:;.JS;=;%",
  ")",
  "",
  `${title}"%_prog%"  "%dp0%\\${script}" %*`,
  "",
].join("\r\n")
const pnpm = [
  "@SETLOCAL",
  '@IF EXIST "%~dp0\\node.exe" (',
  `  "%~dp0\\node.exe"  "%~dp0\\${script}" %*`,
  ") ELSE (",
  "  @SET PATHEXT=%PATHEXT:;.JS;=;%",
  `  node  "%~dp0\\${script}" %*`,
  ")",
  "",
].join("\r\n")
const native = [...head, '"%dp0%\\node_modules\\fixture\\tool.exe"   %*', ""].join("\r\n")

let root: string
let bin: string
let node: string
let target: string

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "scp shim-"))
  bin = join(root, "fixture.cmd")
  node = join(root, "node.exe")
  const dir = join(root, "node_modules", "fixture")
  mkdirSync(dir, { recursive: true })
  target = join(dir, "echo.js")
})

afterEach(() => rmSync(root, { recursive: true, force: true }))

const problem = (file: string) =>
  `${file} is a Windows batch file that ${CLI_NAME} cannot run: only npm-style shims (a .cmd that starts a node script or an .exe) are supported`

test("npm cmd-shim 8 runs the script with the adjacent node and preserves arguments", () => {
  writeFileSync(bin, npm)
  writeFileSync(node, "")
  writeFileSync(target, "")
  const tools = join(root, "tools")
  mkdirSync(tools)
  writeFileSync(join(tools, "node.EXE"), "")
  expect(shimArgv([bin, "a b", ""], { PATH: tools }, "win32")).toEqual({ argv: [node, target, "a b", ""] })
  expect(launcher(bin, {}, () => undefined, "win32")).toEqual({ argv: [node, target], node })
})

test("launcher uses its node lookup when a shim has no sibling node", () => {
  writeFileSync(bin, npm)
  writeFileSync(target, "")
  const program = join(root, "tools", "node.exe")
  const which = (name: string) => (name === "node" ? program : undefined)
  expect(launcher(bin, {}, which, "win32")).toEqual({ argv: [program, target], node: program })
})

test("a relative shim path resolves both the sibling node and script to absolute paths", () => {
  writeFileSync(bin, npm)
  writeFileSync(node, "")
  writeFileSync(target, "")
  expect(shimArgv([relative(process.cwd(), bin)], {}, "win32")).toEqual({ argv: [node, target] })
})

test("the shim skips .JS when looking up node on PATH", () => {
  writeFileSync(bin, npm)
  writeFileSync(target, "")
  const dir = join(root, "tools")
  mkdirSync(dir)
  const program = join(dir, "node.EXE")
  writeFileSync(join(dir, "node.Js"), "")
  writeFileSync(program, "")
  const env = { Path: dir, PathExt: ".COM;.Js;.EXE" }
  expect(shimArgv([bin], env, "win32")).toEqual({ argv: [program, target] })
})

test("pnpm's cmd-shim uses node from PATH when there is no sibling", () => {
  const shims = join(root, "node_modules", ".bin")
  mkdirSync(shims)
  const cmd = join(shims, "fixture.CMD")
  writeFileSync(cmd, pnpm.replaceAll(script, "..\\fixture\\echo.js"))
  writeFileSync(target, "")
  const dir = join(root, "tools")
  mkdirSync(dir)
  const program = join(dir, "node.EXE")
  writeFileSync(program, "")
  expect(shimArgv([cmd, "--version"], { PATH: dir }, "win32")).toEqual({ argv: [program, target, "--version"] })
})

test("accepts a pnpm shim without SETLOCAL", () => {
  writeFileSync(bin, pnpm.replace("@SETLOCAL\r\n", ""))
  writeFileSync(node, "")
  writeFileSync(target, "")
  expect(shimArgv([bin], {}, "win32")).toEqual({ argv: [node, target] })
})

test("an npm native shim runs its exe directly", () => {
  writeFileSync(bin, native)
  const exe = join(root, "node_modules", "fixture", "tool.exe")
  writeFileSync(exe, "")
  expect(shimArgv([bin, "run"], {}, "win32")).toEqual({ argv: [exe, "run"] })
  expect(launcher(bin, {}, () => undefined, "win32")).toEqual({ argv: [exe] })
})

test("a missing shim, missing script or directory in its place is refused", () => {
  expect(shimArgv([bin], {}, "win32")).toEqual({ problem: problem(bin) })
  writeFileSync(bin, npm)
  writeFileSync(node, "")
  expect(shimArgv([bin], {}, "win32")).toEqual({ problem: problem(bin) })
  mkdirSync(target)
  expect(shimArgv([bin], {}, "win32")).toEqual({ problem: problem(bin) })
})

test("a missing node or a batch file in its place is refused", () => {
  writeFileSync(bin, npm)
  writeFileSync(target, "")
  expect(shimArgv([bin], {}, "win32")).toEqual({ problem: problem(bin) })
  writeFileSync(join(root, "node.CMD"), npm)
  expect(shimArgv([bin], { PATH: root }, "win32")).toEqual({ problem: problem(bin) })
  expect(launcher(bin, {}, () => undefined, "win32")).toEqual({ argv: [bin], problem: problem(bin) })
})

test("a hand-written batch file is refused", () => {
  const bat = join(root, "plain.BAT")
  writeFileSync(bat, "@echo hello\r\n")
  expect(shimArgv([bat], {}, "win32")).toEqual({ problem: problem(bat) })
})

test("refuses a valid npm shim with a .bat extension", () => {
  const bat = join(root, "fixture.bat")
  writeFileSync(bat, npm)
  writeFileSync(node, "")
  writeFileSync(target, "")
  expect(shimArgv([bat], {}, "win32")).toEqual({ problem: problem(bat) })
})

test("non-Windows arguments and Windows executables pass through unchanged", () => {
  const argv = [bin, "--flag"]
  expect(shimArgv(argv, {}, "darwin")).toEqual({ argv })
  expect(shimArgv(argv, {}, "linux")).toEqual({ argv })
  expect(shimArgv([node], {}, "win32")).toEqual({ argv: [node] })
})

const unsupported = {
  "a pnpm shim that sets NODE_PATH": pnpm.replace(
    "@SETLOCAL",
    [
      "@SETLOCAL",
      "@IF NOT DEFINED NODE_PATH (",
      '  @SET "NODE_PATH=C:\\x\\node_modules"',
      ") ELSE (",
      '  @SET "NODE_PATH=C:\\x\\node_modules;%NODE_PATH%"',
      ")",
    ].join("\r\n"),
  ),
  "% in the target": npm.replace(script, `%VAR%\\..\\${script}`),
  ": in the target": npm.replace(script, `dir:stream\\..\\${script}`),
  "a leading slash in the target": npm.replace(script, `/${script}`),
  "a leading backslash in the target": npm.replace(script, `\\${script}`),
  "a literal <target> in the file": pnpm.replace(`"%~dp0\\${script}" %*`, "<target>"),
  "! in the target": npm.replace(script, `!VAR!\\..\\${script}`),
  "^ in the target": npm.replace(script, `dir^name\\..\\${script}`),
  "a NBSP-only line": npm.replace("\r\n\r\n", "\r\n\u00a0\r\n"),
  "trailing NBSP after %*": npm.replace("%*", "%*\u00a0"),
  "a trailing space on SET dp0": npm.replace("SET dp0=%~dp0", "SET dp0=%~dp0 "),
  "a vertical tab before %*": npm.replace(" %*", "\v%*"),
  "a trailing tab on SET dp0": npm.replace("SET dp0=%~dp0", "SET dp0=%~dp0\t"),
  "an extra blank line in the header": npm.replace("GOTO start", "\r\nGOTO start"),
  "extra spaces in SET dp0": npm.replace("SET dp0", "SET  dp0"),
  "extra spaces after the script": npm.replace(" %*", "  %*"),
  "an npm node shim without the dp0 header": npm.slice(head.join("\r\n").length),
  "an npm native shim without the dp0 header": native.slice(head.join("\r\n").length),
  "the npm title prefix on the IF EXIST line": npm.replace(title, "").replace("IF EXIST", `${title}IF EXIST`),
  "an npm node shim without the title prefix": npm.replace(title, ""),
  "/bin/sh": npm.replaceAll("node.exe", "/bin/sh.exe").replace("_prog=node", "_prog=/bin/sh"),
  "another fallback program": npm.replace("_prog=node", "_prog=pwsh"),
  "arguments after the target": npm.replace(" %*", " --extra %*"),
  "shebang flags": npm.replace('"%_prog%"  ', '"%_prog%" --flag '),
  "shebang variables": npm.replace("IF EXIST", "@SET FOO=1\r\nIF EXIST"),
  "a different fallback target": pnpm.replace(`node  "%~dp0\\${script}"`, 'node  "%~dp0\\other.js"'),
  "an extra fallback flag": pnpm.replace("node  ", "node --extra  "),
  "a script without an interpreter": native.replace("tool.exe", "echo.js"),
  "a plain cmd file": "@echo hello\r\n",
  "an oversized shim": npm + " ".repeat(4096),
}
for (const [name, text] of Object.entries(unsupported)) {
  test(`refuses ${name}`, () => {
    writeFileSync(bin, text)
    writeFileSync(join(root, "other.js"), "")
    writeFileSync(join(root, "node_modules", "fixture", "tool.exe"), "")
    writeFileSync(node, "")
    writeFileSync(target, "")
    expect(shimArgv([bin], {}, "win32")).toEqual({ problem: problem(bin) })
  })
}

test.skipIf(process.platform !== "win32")("win32: npm shim runs node with arguments unchanged", () => {
  writeFileSync(bin, npm)
  writeFileSync(target, 'require("node:fs").writeFileSync(process.env.ARGV_FILE, JSON.stringify(process.argv.slice(2)))')
  const args = ["a b", 'q"uote', "amp&amp", "100%", "%PATH%", "car^et", "", "trailing\\", "new\nline"]
  const file = join(root, "args.json")
  const command = shimArgv([bin, ...args], process.env)
  if ("problem" in command) throw new Error(command.problem)
  const run = spawnSync(command.argv[0]!, command.argv.slice(1), { env: { ...process.env, ARGV_FILE: file }, encoding: "utf8", timeout: 10_000 })
  expect(run.status).toBe(0)
  expect(JSON.parse(readFileSync(file, "utf8"))).toEqual(args)
})

test.skipIf(process.platform !== "win32")("win32: setup refuses a plain .bat without running it", async () => {
  const { runCommand } = await import("./setup")
  const bat = join(root, "plain.bat")
  const file = join(root, "ran")
  writeFileSync(bat, `@echo ran > "${file}"\r\n`)
  expect(runCommand([bat], process.env)).toEqual({ code: 127, output: problem(bat), timedOut: false })
  expect(existsSync(file)).toBe(false)
})

test.skipIf(process.platform !== "win32")("win32: a durable ref refuses a batch file found through PATH", async () => {
  const { durableRef } = await import("./spawn")
  const cmd = join(root, "codex.cmd")
  const base = ["env", "A=1", "codex", "exec", "resume", "s1"]
  const env = { PATH: root, PATHEXT: ".cmd" }
  writeFileSync(cmd, "@echo hello\r\n")
  expect(() => durableRef("codex", "s1", root, base, 600, "local/lead", env)).toThrow(problem(cmd))
  expect(base[2]).toBe("codex")
})

test.skipIf(process.platform !== "win32")("win32: real PATHEXT finds fixture.cmd by its bare name", () => {
  writeFileSync(bin, npm)
  expect(whichOnPath("fixture", { PATH: root, PATHEXT: process.env.PATHEXT })?.toLowerCase()).toBe(bin.toLowerCase())
})
