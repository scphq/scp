import { startBroker } from "@scp-dev/broker";

/**
 * the reference broker as an engine that does not stop on SIGTERM: the control for what the fixture's stop reports. It ignores
 * the signal, or with `--exit <code>` exits with that code at once.
 */
const flag = (name: string) => process.argv[process.argv.indexOf(name) + 1]!;
process.on("SIGTERM", () => {
  if (process.argv.includes("--exit")) process.exit(Number(flag("--exit")));
});
await startBroker({ dir: process.env.SCP_DIR!, policyPath: flag("--policy") });
