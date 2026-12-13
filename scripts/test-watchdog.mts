// Diagnose and stop a silent parallel test run even when a blocked Bun worker cannot run its own timeout.
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";

// Allow for a slow test running alone under load. CI's slowest observed test took 24.2 s, with up to 10.3 s between results.
const seconds = Number(process.env.TEST_IDLE_SECONDS ?? 300);
if (!Number.isFinite(seconds) || seconds <= 0 || seconds * 1000 > 2 ** 31 - 1) throw new Error("Invalid TEST_IDLE_SECONDS");
const dir = mkdtempSync(join(tmpdir(), "test-workers-"));
process.on("exit", () => rmSync(dir, { recursive: true, force: true }));

const child = spawn("bun", ["run", "test:parallel", "--preload", "./scripts/test-worker.ts", ...process.argv.slice(2)], {
  env: { ...process.env, TEST_WATCHDOG_DIR: dir },
  stdio: ["inherit", "pipe", "pipe"],
  detached: true,
});
const timer = setTimeout(() => {
  console.error(`Test watchdog: no output for ${seconds}s`);
  stop(124, true);
}, seconds * 1000);
child.stdout.on("data", () => timer.refresh()).pipe(process.stdout);
child.stderr.on("data", () => timer.refresh()).pipe(process.stderr);
child.on("error", (error) => console.error(error));
child.on("close", (code) => {
  clearTimeout(timer);
  process.exitCode = code === null || code < 0 ? 1 : code;
});
process.on("SIGINT", () => stop(130, false));
process.on("SIGTERM", () => stop(143, false));

function stop(status: number, diagnose: boolean) {
  const root = child.pid;
  if (!root) process.exit(status);
  const pids = new Set([root]);
  const groups = new Set([root]);
  try {
    const table = spawnSync("ps", ["-axo", "pid=,ppid=,pgid="], { encoding: "utf8", timeout: 5000, killSignal: "SIGKILL" });
    if (table.status !== 0) throw table.error ?? new Error(table.stderr);
    const rows = table.stdout
      .trim()
      .split("\n")
      .map((row) => row.trim().split(/\s+/).map(Number));
    // Workers have their own process groups. A background relay can outlive the shell that started it.
    for (const parent of pids) {
      for (const [pid, ppid, pgid] of rows) {
        if (!pid || (ppid !== parent && pgid !== parent)) continue;
        pids.add(pid);
        if (pgid === pid) groups.add(pgid);
      }
    }
    if (diagnose) inspect(pids);
  } catch (error) {
    console.error(error);
  } finally {
    // Kill whole worker groups too, including children started while collecting diagnostics.
    for (const pid of [...Array.from(groups, (group) => -group), ...pids]) {
      try {
        process.kill(pid, "SIGKILL");
      } catch {
        // A parent exiting can take its children with it.
      }
    }
    process.exit(status);
  }
}

function inspect(pids: Set<number>) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (!entry.isFile() || !pids.has(Number(entry.name))) continue;
    try {
      const file = readFileSync(join(dir, entry.name), "utf8");
      if (file) console.error(`Worker ${entry.name} last loaded ${relative(process.cwd(), file)}`);
    } catch {
      // Keep the process and descriptor dumps even if a worker record is unreadable.
    }
  }
  const list = [...pids].join(",");
  const fields = process.platform === "linux" ? "pid,ppid,pgid,stat,etime,wchan:28,args" : "pid,ppid,pgid,stat,etime,args";
  dump("ps", ["-ww", "-p", list, "-o", fields]);
  if (!dump("lsof", ["-nP", "-a", "-p", list, "-d", "^mem,^txt,^cwd,^rtd"]) && process.platform === "linux") {
    dump("ls", ["-l", ...[...pids].map((pid) => `/proc/${pid}/fd`)]);
  }
}

function dump(command: string, args: string[]) {
  const result = spawnSync(command, args, { stdio: ["ignore", 2, 2], timeout: 10000, killSignal: "SIGKILL" });
  if (result.error) console.error(result.error);
  return result.status === 0;
}
