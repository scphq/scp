import { existsSync, readFileSync } from "node:fs"
import { basename, dirname, join } from "node:path"
import { CLI_NAME, handbackOutput, LIMITS, runnerReply, type RunnerReply, stripLocal, validHandle, withoutLocal } from "@scp-dev/core"
import { connectBroker, policyPath, relayDir, parseRunnerConfig, runRunner as executeRunner, type Runner } from "@scp-dev/broker"
import { type Identity, localClient, type Option, open, RelayUsage, startDaemon, type Values } from "./common"
import { labelsFor, normalizeHarness, parseLabels } from "./identity"
import {
  agentShell,
  closedStdin,
  type HarnessRun,
  harnessArgv,
  harnessOutput,
  harnessStdin,
  programAt,
  runHarness,
  STDIN_WAIT_MS,
  spawnEnvironment,
  spawnTitle,
  stderrOutput,
  workerName,
} from "./spawn"
import { note } from "./term"

type Env = Record<string, string | undefined>

export type { Runner } from "@scp-dev/broker"
export const RUNNER_TIMEOUT_S = 60
export { RUNNER_NAME } from "@scp-dev/core"
export { runnerReply } from "@scp-dev/core"

/** what a runner reads on stdin: one JSON line */
export interface SpawnRequest {
  scp: 1
  event: "spawn"
  name: string
  title: string | null
  cmd: string[]
  cwd: string
  parent: string
  labels: Record<string, string>
  join: { under: string; name: string; mode: "account" }
}

const TITLE_CHARS = 64
const MACHINE = "[a-z0-9][a-z0-9-]{0,31}"
/** an agent on a named machine of this account: `<org>/<machine>/<handle>`, or `local/` or `me/` in place of `<org>/` */
const MACHINE_ADDRESS = new RegExp(`^[a-z0-9][a-z0-9-]{0,63}/(${MACHINE})/([^/]+)$`)
const STDERR_LABEL = `stderr (last ${LIMITS.stderrBytes / 1024} KB):`

/** the flags `spawn --via` takes */
const VIA_FLAGS: Option[] = ["as", "harness", "name", "title", "labels", "bg", "json", "via"]
/** the flags of a grant, which a worker linked under an agent on another machine runs without */
const GRANT_FLAGS: Option[] = [
  "scope",
  "rules",
  "in",
  "out",
  "allow",
  "group",
  "ttl",
  "peek",
  "no-push",
  "idle",
  "durable",
  "no-durable",
  "as",
  "human",
  "harness",
  "obj",
  "obj-kind",
]

/** `$SCP_RUNNERS_FILE`, else runners.json beside the policy file */
export function runnersPath(env: Env = process.env): string {
  return env.SCP_RUNNERS_FILE || join(dirname(policyPath()), "runners.json")
}

export function parseRunners(text: string, path: string): Record<string, Runner> {
  try {
    return parseRunnerConfig(text, path)
  } catch (error) {
    throw new RelayUsage(error instanceof Error ? error.message : String(error))
  }
}

export function runRunner(runner: Runner, request: SpawnRequest, env: Record<string, string>) {
  return executeRunner(runner, request, env, request.cwd)
}

/** the configured runners, none when the file is missing */
export function readRunners(path: string = runnersPath()): Record<string, Runner> {
  return existsSync(path) ? parseRunners(readFileSync(path, "utf8"), path) : {}
}

export function runnerFor(name: string, runners: Record<string, Runner>, path: string): Runner {
  const runner = Object.hasOwn(runners, name) ? runners[name] : undefined
  if (runner) return runner
  const known = Object.keys(runners)
  throw new RelayUsage(`no runner ${JSON.stringify(name)} in ${path}: ${known.length ? `configured: ${known.join(", ")}` : "none is configured"}`)
}

export function spawnRequest(o: {
  name: string
  title: string | null
  command: string[]
  cwd: string
  parent: string
  labels: Record<string, string>
}): SpawnRequest {
  return {
    scp: 1,
    event: "spawn",
    name: o.name,
    title: o.title,
    cmd: o.command,
    cwd: o.cwd,
    parent: o.parent,
    labels: o.labels,
    join: { under: o.parent, name: o.name, mode: "account" },
  }
}

/** what `spawn --via` prints once the runner started the worker */
export function viaStarted(o: {
  name: string
  runner: string
  parent: string
  reply: RunnerReply | undefined
  json: boolean
  account?: string | null
}): string[] {
  const org = o.account || "me"
  const reply = o.reply && { ...o.reply, address: `${org}/${o.reply.machine}/${o.name}` }
  const parent = `${org}/${withoutLocal(o.parent)}`
  if (o.json) return [JSON.stringify({ name: o.name, runner: o.runner, parent, ...reply })]
  const where = reply
    ? `on machine ${reply.machine} and shows under you as ${reply.address}`
    : `on another machine and shows under you as ${org}/<machine>/${o.name}`
  return [
    `${o.name} handed to runner ${o.runner}: it starts ${where}; its result arrives as a relay message by itself`,
    ...(o.reply?.attach ? [`attach: ${o.reply.attach}`] : []),
  ]
}

/** `--name`, else the default worker name, as a valid handle */
export function spawnName(values: Values, command: string[], env: Env = process.env): string {
  const name = typeof values.name === "string" ? withoutLocal(values.name) : workerName(command, undefined, env)
  if (!validHandle(name)) throw new RelayUsage(`--name ${JSON.stringify(name)} is not a valid agent handle: lowercase letters, digits, . _ -`)
  return name
}

/** this broker's machine on the hub and the account handle it reported, refusing when the broker is not linked to one */
async function hubLink(client: { request<T>(method: string, params?: object): Promise<T> }, why: string): Promise<{ machine: string; account: string | null }> {
  const bridge = await client.request<{ enabled: boolean; machine?: string; account?: string | null }>("cloud_status")
  if (!bridge.enabled || !bridge.machine)
    throw new RelayUsage(`${why}, but this relay broker is not linked to a hub (${CLI_NAME} login, then ${CLI_NAME} cloud enable)`)
  return { machine: bridge.machine, account: bridge.account ?? null }
}

/** `swarm spawn --via <runner>`: hand the spawn to a runner that starts the worker on another machine, linked under the caller */
export async function viaSpawn(
  values: Values,
  command: string[],
  cwd: string,
  out: (line: string) => void = (line) => process.stdout.write(`${line}\n`),
): Promise<number> {
  const via = values.via as string
  const extra = (Object.keys(values) as Option[]).find((key) => !VIA_FLAGS.includes(key))
  if (extra)
    throw new RelayUsage(
      `--via starts the worker on another machine under you, without a local grant: it takes --name, --title, --labels and --json, not --${extra}`,
    )
  const path = runnersPath()
  const runner = runnerFor(via, readRunners(path), path)
  const name = spawnName(values, command)
  const title = typeof values.title === "string" ? values.title : (spawnTitle(command) ?? null)
  if (title !== null && title.length > TITLE_CHARS) throw new RelayUsage(`--title is longer than ${TITLE_CHARS} characters`)
  const opened = await open("spawn", values as Identity, cwd, false)
  const client = localClient(opened.client, opened.broker, "spawn")
  try {
    const me = opened.me
    const handle = me?.kind === "agent" ? stripLocal(me.address) : null
    if (!handle) throw new RelayUsage(`${CLI_NAME} spawn --via starts a worker under you: run it from an agent's session, or name the agent with --as`)
    const link = await hubLink(client, `${CLI_NAME} spawn --via shows the worker under you through the hub`)
    const parent = `me/${link.machine}/${handle}`
    const request = spawnRequest({ name, title, command, cwd, parent, labels: parseLabels(values.labels as string | undefined) })
    const result = await runRunner(runner, request, spawnEnvironment(process.env, {}))
    if (result.code === 0) {
      const reply = runnerReply(result.stdout, name)
      try {
        await client.request("spawn_via", { name, runner: via, ...reply })
      } catch (error) {
        const reason = error instanceof Error ? error.message : String(error)
        process.stderr.write(`${name} started, but the broker did not record it: swarm end cannot stop it through the runner (${reason})\n`)
      }
      for (const line of viaStarted({ name, runner: via, parent, reply, json: values.json === true, account: link.account })) out(line)
      return 0
    }
    const failed = result.timedOut ? `did not finish within ${runner.timeout_s} s` : `failed (exit ${result.code})`
    note(`${CLI_NAME} spawn: runner ${via} ${failed}${result.stderr ? `:\n${result.stderr}` : ""}`)
    return result.code
  } finally {
    client.close()
  }
}

export interface LinkedPlan {
  parent: string
  machine: string
  /** the account handle the hub reported, null before the first hello */
  account: string | null
  name: string
  title?: string
  labels?: string
}

/** `--under <org>/<machine>/<handle>` naming an agent on another machine: the linked spawn's plan; null for an agent of this machine */
export async function linkedPlan(values: Values, command: string[]): Promise<LinkedPlan | null> {
  const under = typeof values.under === "string" ? values.under : undefined
  const remote = under === undefined ? null : MACHINE_ADDRESS.exec(under)
  if (!under || !remote) return null
  const dir = relayDir()
  const client = await connectBroker(dir, () => startDaemon(dir))
  let link: { machine: string; account: string | null }
  try {
    await client.hello({ observe: true })
    link = await hubLink(client, `--under ${under} names an agent on machine ${remote[1]}`)
  } finally {
    client.close()
  }
  if (link.machine === remote[1]) return null
  if (values.via !== undefined) throw new RelayUsage("--via and --under an agent on another machine: the runner already starts this spawn there")
  const granted = (Object.keys(values) as Option[]).find((key) => GRANT_FLAGS.includes(key))
  if (granted) throw new RelayUsage(`a worker under an agent on another machine runs without a grant: --${granted} does not apply`)
  return {
    parent: under,
    machine: link.machine,
    account: link.account,
    name: spawnName(values, command),
    ...(typeof values.title === "string" ? { title: values.title } : {}),
    ...(typeof values.labels === "string" ? { labels: values.labels } : {}),
  }
}

/** the handback a linked worker sends its parent, as section 9.3 words it */
export function linkedHandbackBody(address: string, code: number, output: string, stderr: string): string {
  const tail = stderr && (code !== 0 || !output) ? `${STDERR_LABEL}\n${stderr}` : ""
  const kept = tail && output ? handbackOutput(output, false, LIMITS.handbackBytes - Buffer.byteLength(tail) - 2) : output
  const head = kept ? `worker ${address} finished (exit ${code})` : `worker ${address} exited without replying (exit ${code})`
  return [head, kept, tail].filter(Boolean).join("\n\n")
}

/** Run the harness as `plan.name` linked under its parent on another machine, then hand its result back as the worker. */
export async function linkedSpawn(
  plan: LinkedPlan,
  command: string[],
  cwd: string,
  options: { group: boolean; started?: (failed?: { message: string; code: number }) => void; bytes?: number },
): Promise<number> {
  const env = spawnEnvironment(process.env, { SCP_NAME: plan.name, SCP_UNDER: plan.parent }, plan.labels)
  const argv = harnessArgv(command, env)
  const stdin = closedStdin(command) ? await harnessStdin(agentShell(process.env) ? STDIN_WAIT_MS : undefined) : undefined
  const run = await runHarness(argv, env, {
    group: options.group,
    ...(closedStdin(argv) ? { stdin: "ignore" as const } : {}),
    ...(options.started ? { started: options.started } : {}),
    ...(stdin ? { stdin } : {}),
  })
  if (run.started) await linkedHandback(plan, command, cwd, env, run, options.bytes)
  return run.code
}

async function linkedHandback(plan: LinkedPlan, command: string[], cwd: string, env: Env, run: HarnessRun, bytes?: number): Promise<void> {
  const harness = normalizeHarness(basename(command[programAt(command)] ?? ""), "cli")
  const dir = relayDir()
  try {
    const client = await connectBroker(dir, () => startDaemon(dir))
    try {
      const hello = await client.hello({ claim: { handle: plan.name, exact: true, harness, cwd, under: plan.parent, labels: labelsFor(env) } })
      const me = hello.endpoint!
      const address = `${plan.account || "me"}/${plan.machine}/${withoutLocal(me.address)}`
      if (plan.title && !me.title) await client.request("title", { text: plan.title })
      const code = Math.min(run.code, 255)
      await client.request("send", { to: plan.parent, kind: "message", body: linkedHandbackBody(address, code, harnessOutput(run, bytes), stderrOutput(run)) })
      await client.request("status", { state: "done", note: `exited ${code}` })
    } finally {
      client.close()
    }
  } catch (error) {
    note(`${CLI_NAME} spawn: could not hand ${plan.name}'s result back to ${plan.parent}: ${error instanceof Error ? error.message : String(error)}`)
  }
}
