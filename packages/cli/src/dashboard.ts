import { fileURLToPath } from "node:url"
import { existsSync } from "node:fs"
import { RelayUsage, open, terminalAttached } from "./common"

export const DASHBOARD_HELP = `swarm dashboard [--listen 127.0.0.1:8790]
  serves the objectives app for this machine's local spaces, on loopback only, as you at this terminal.
  It prints a one-time address: the browser that opens it is the only one let in.`

/** the built app: beside the bundled CLI in a release, else the workspace's build */
function appDir(): URL {
  const shipped = new URL("./objectives/", import.meta.url)
  if (existsSync(fileURLToPath(new URL("manifest.json", shipped)))) return shipped
  return new URL("../../../apps/objectives/dist/", import.meta.url)
}

export interface DashboardDeps {
  open: typeof open
  tty: () => boolean
  env: Record<string, string | undefined>
  print: (line: string) => void
}

/** `swarm dashboard`: the objectives app on this machine's broker, for the person at this terminal and nobody else */
export async function dashboardCommand(argv: string[], deps: Partial<DashboardDeps> = {}): Promise<number> {
  const d: DashboardDeps = {
    open,
    tty: () => terminalAttached(process, false) && process.stdin.isTTY === true,
    env: process.env,
    print: (line) => console.log(line),
    ...deps,
  }
  if (argv.includes("--help") || argv.includes("-h")) {
    d.print(DASHBOARD_HELP)
    return 0
  }
  let listen = "127.0.0.1:8790"
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--listen" && argv[i + 1] && !argv[i + 1]!.startsWith("--")) listen = argv[++i]!
    else throw new RelayUsage(`swarm dashboard takes only --listen host:port (got ${argv[i]})`)
  }
  const m = /^(127\.0\.0\.1|localhost|\[::1\]):(\d{1,5})$/.exec(listen)
  if (!m) throw new RelayUsage("swarm dashboard listens on loopback only: --listen 127.0.0.1:PORT")
  if (d.env.SCP_NAME || d.env.SCP_GRANT) throw new RelayUsage("swarm dashboard acts as you, the person at this terminal: unset $SCP_NAME and $SCP_GRANT")
  if (d.env.SCP_TRANSPORT === "cloud") throw new RelayUsage("swarm dashboard serves this machine's local spaces from its broker: unset SCP_TRANSPORT=cloud")
  if (!d.tty()) throw new RelayUsage("swarm dashboard acts as you, so it runs only from your interactive terminal")
  const opened = await d.open("dashboard", { human: true }, process.cwd(), false)
  if (opened.bound !== "human" || opened.me?.kind !== "human") {
    opened.client.close()
    throw new RelayUsage("this shell runs under an agent, so swarm dashboard will not act as you here; run it from your own terminal")
  }
  const { createLocalDashboard } = await import("./objectives-local")
  const dashboard = createLocalDashboard({
    link: opened.client,
    me: { id: opened.me.id, address: opened.me.address, name: "You" },
    capabilities: opened.capabilities ?? [],
    limits: opened.limits,
    appDir: appDir(),
  })
  const host = m[1] === "[::1]" ? "::1" : m[1]!
  await dashboard.listen(host, Number(m[2]))
  d.print(`Objectives for this machine's local spaces. Open this address once, in your browser:\n  ${dashboard.launchUrl(host)}`)
  await new Promise<void>((resolve) => {
    for (const signal of ["SIGTERM", "SIGINT"] as const) process.once(signal, () => resolve())
  })
  await dashboard.close()
  return 0
}
