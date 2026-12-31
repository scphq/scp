import { spawnSync } from "node:child_process";
import { closeSync, mkdirSync, openSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const testTimeout = 30_000;

function fileTimeout(file: string): number {
  // The hook cases alone took 170 seconds on the Windows runner.
  return file === "src/hooks.test.ts" ? 240_000 : 120_000;
}

async function runFile(cwd: string, file: string, output: string, limit: number) {
  const log = openSync(`${output}.log`, "w");
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const args = ["test", `./${file}`, "--timeout", String(testTimeout), "--reporter=junit", `--reporter-outfile=${output}.xml`];
    const child = Bun.spawn([process.execPath, ...args], { cwd, stdin: "ignore", stdout: log, stderr: log });
    const deadline = new Promise<"timeout">((finish) => {
      timer = setTimeout(() => finish("timeout"), limit);
    });
    const result = await Promise.race([child.exited, deadline]);
    if (result !== "timeout") return String(result);

    console.error(`${file} timed out after ${limit}ms`);
    child.unref();
    if (process.platform === "win32") {
      const kill = spawnSync("taskkill.exe", ["/PID", String(child.pid), "/T", "/F"], { timeout: 5000, encoding: "utf8" });
      if (kill.status !== 0 && child.exitCode === null) {
        try {
          child.kill("SIGKILL");
        } catch {
          // The child may have exited before the signal arrived.
        }
        const grace = new Promise<null>((finish) => {
          timer = setTimeout(() => finish(null), 2000);
        });
        if ((await Promise.race([child.exited, grace])) === null) {
          throw kill.error ?? new Error(`taskkill failed: ${kill.stderr}`);
        }
      }
    } else {
      child.kill("SIGKILL");
    }
    return result;
  } finally {
    clearTimeout(timer);
    closeSync(log);
  }
}

export async function runFiles(cwd: string, dir: string, limit = fileTimeout, workers = 1) {
  const glob = new Bun.Glob("src/**/*.{test,spec}.{ts,tsx,js,jsx,mts,mjs,cts,cjs}");
  const files = Array.from(glob.scanSync({ cwd }), (file) => file.replaceAll("\\", "/")).sort();
  mkdirSync(dir, { recursive: true });
  // Record the full queue first so an interrupted step cannot pass with partial results.
  writeFileSync(join(dir, "files.json"), JSON.stringify(files));
  async function worker() {
    for (let file = files.shift(); file; file = files.shift()) {
      const output = join(dir, file);
      mkdirSync(dirname(output), { recursive: true });
      const start = Date.now();
      let status: string;
      try {
        status = await runFile(cwd, file, output, limit(file));
      } catch (error) {
        console.error(file, error);
        status = "runner error";
      }
      writeFileSync(`${output}.status`, status);
      console.log(`${file}: ${status} (${Date.now() - start}ms)`);
    }
  }
  await Promise.all(Array.from({ length: workers }, worker));
}

if (import.meta.main) {
  const dir = process.argv[2];
  if (!dir) throw new Error("Usage: bun scripts/windows-test-files.ts <report-directory>");
  await runFiles(process.cwd(), resolve(dir));
}
