// Changesets leaves workspace: ranges intact, and Bun would load workspace sources from npm.
// Pin the ranges and drop Bun's source conditions only in the release checkout.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const FIELDS = ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"] as const;

export type Target = string | null | Target[] | { [key: string]: Target };
export type Manifest = {
  name: string;
  version: string;
  private?: boolean;
  files?: string[];
  exports?: Target;
  bin?: string | Record<string, string>;
} & Partial<Record<(typeof FIELDS)[number], Record<string, string>>>;

export function workspaceManifests(root = resolve(import.meta.dir, "..")) {
  const workspaces: string[] = JSON.parse(readFileSync(join(root, "package.json"), "utf8")).workspaces;
  return workspaces
    .flatMap((pattern) => [...new Bun.Glob(pattern).scanSync({ cwd: root, onlyFiles: false })])
    .map((dir) => ({ dir, path: join(root, dir, "package.json") }))
    .filter(({ path }) => existsSync(path))
    .map(({ dir, path }) => ({ dir, path, json: JSON.parse(readFileSync(path, "utf8")) as Manifest }));
}

function pin(dep: string, range: string, versions: ReadonlyMap<string, string>): string {
  const version = versions.get(dep);
  if (!version) throw new Error(`${dep} is not a workspace package`);
  const suffix = range.slice("workspace:".length);
  if (suffix === "*" || suffix === "") return version;
  if (suffix === "^" || suffix === "~") return suffix + version;
  return suffix;
}

function stripBun(target: Target): void {
  if (target === null || typeof target === "string") return;
  if (!Array.isArray(target)) delete target.bun;
  for (const child of Object.values(target)) stripBun(child);
}

export function publishManifest(manifest: Manifest, versions: ReadonlyMap<string, string>): Manifest {
  const json = structuredClone(manifest);
  if (json.exports !== undefined) stripBun(json.exports);
  for (const field of FIELDS) {
    const deps = json[field];
    if (!deps) continue;
    for (const [dep, range] of Object.entries(deps)) {
      if (range.startsWith("workspace:")) deps[dep] = pin(dep, range, versions);
    }
  }
  return json;
}

export function publishPackages(workspaces = workspaceManifests()) {
  const packages = workspaces.filter(({ dir }) => dir.startsWith("packages/"));
  const versions = new Map(packages.flatMap(({ json }) => (json.name && json.version ? [[json.name, json.version] as const] : [])));
  return packages.filter(({ json }) => !json.private).map(({ path, json }) => ({ path, json: publishManifest(json, versions) }));
}

if (import.meta.main) {
  const packages = publishPackages();
  for (const { path, json } of packages) writeFileSync(path, `${JSON.stringify(json, null, 2)}\n`);
  console.log(`Prepared ${packages.length} package manifest(s) for publish.`);
}
