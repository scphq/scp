import { mkdir, rm } from "node:fs/promises"
import { build } from "../../../apps/objectives/scripts/build"

/** puts the built objectives app beside the bundled CLI, where `swarm dashboard` serves it from */
const { files, manifest } = await build({ out: null })
const out = new URL("../dist/objectives/", import.meta.url)
await rm(out, { recursive: true, force: true })
await mkdir(out, { recursive: true })
for (const [name, text] of Object.entries(files)) await Bun.write(new URL(name, out), text)
await Bun.write(new URL("manifest.json", out), JSON.stringify(manifest))
console.log(`dist/objectives: ${Object.values(files).reduce((n, t) => n + Buffer.byteLength(t), 0)} bytes`)
