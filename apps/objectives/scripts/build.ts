import { mkdir, rm } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { shell } from "./shell";

export { shell };

/** the built file names the shell points at: content-hashed, so one version's page never loads another's code */
export interface Manifest {
  js: string;
  css: string;
}

export interface Built {
  /** every file of the build by its content-hashed name: the entry, the stylesheet and the chunks */
  files: Record<string, string>;
  manifest: Manifest;
  html: string;
}

/**
 * builds the app: content-hashed files, manifest.json naming the entry and stylesheet, and an HTML shell. They are written
 * to `out` (dist/ by default) after clearing it; `out: null` only returns them, for a caller that writes its own copy.
 */
export async function build(opts: { out?: URL | null } = {}): Promise<Built> {
  const result = await Bun.build({
    entrypoints: [fileURLToPath(new URL("../src/main.tsx", import.meta.url))],
    target: "browser",
    conditions: ["bun"],
    format: "esm",
    minify: true,
    splitting: true,
    naming: { entry: "objectives.[hash].js", chunk: "chunk-[hash].js" },
    sourcemap: "none",
    define: { "process.env.NODE_ENV": JSON.stringify("production") },
  });
  if (!result.success) throw new AggregateError(result.logs, "Objectives build failed");
  const files: Record<string, string> = {};
  let js = "";
  for (const o of result.outputs) {
    const name = o.path.replace(/^.*\//, "");
    files[name] = await o.text();
    if (o.kind === "entry-point") js = name;
  }
  if (!js) throw new Error("No entry bundle");
  const styles = await Bun.file(new URL("../src/ui/styles.css", import.meta.url)).text();
  const css = `objectives.${Bun.hash(styles).toString(36)}.css`;
  files[css] = styles;
  const manifest: Manifest = { js, css };
  const html = shell({ files: manifest });
  const out = opts.out === undefined ? new URL("../dist/", import.meta.url) : opts.out;
  if (!out) return { files, manifest, html };
  await rm(out, { recursive: true, force: true });
  await mkdir(out, { recursive: true });
  for (const [name, text] of Object.entries(files)) await Bun.write(new URL(name, out), text);
  await Bun.write(new URL("manifest.json", out), JSON.stringify(manifest));
  await Bun.write(new URL("index.html", out), html);
  return { files, manifest, html };
}

if (import.meta.main) {
  const { files } = await build();
  for (const [name, text] of Object.entries(files)) console.log(`${name}: ${Buffer.byteLength(text)} bytes, ${Bun.gzipSync(text).length} gzipped`);
}
