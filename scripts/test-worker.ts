import { writeFileSync } from "node:fs";
import { join } from "node:path";

// Bun reuses each worker PID, but runs preloads with the new file in argv on every assignment.
const dir = process.env.TEST_WATCHDOG_DIR;
if (dir && process.argv[1]) {
  try {
    writeFileSync(join(dir, String(process.pid)), process.argv[1]);
  } catch {
    // Missing diagnostics must not fail the test file.
  }
}
