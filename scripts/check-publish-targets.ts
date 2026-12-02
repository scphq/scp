// Trusted publishing cannot create a package, so without NPM_TOKEN every public package must already exist on npm.
// Run before the first upload: `changeset publish` uploads each package on its own, and a half-published release
// leaves dependents live on npm that point at a name that 404s.
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { nativeNames, nativeVersion } from "./native-version";
import { relayAnchor } from "./relay-version";

type Manifest = { name: string; version: string; private?: boolean };
const manifest = (path: string) => JSON.parse(readFileSync(path, "utf8")) as Manifest;

// Native packages publish before the non-private workspace members.
function publishManifests(root: string): Manifest[] {
  const anchor = manifest(join(root, relayAnchor));
  if (anchor.private !== true) throw new Error(`${relayAnchor} must stay private: the relay publishes from release-relay.yml`);
  const workspaces: string[] = JSON.parse(readFileSync(join(root, "package.json"), "utf8")).workspaces;
  const version = nativeVersion(root);
  return [
    ...nativeNames.map((name) => ({ name, version })),
    ...workspaces
      .flatMap((pattern) => [...new Bun.Glob(pattern).scanSync({ cwd: root, onlyFiles: false })])
      .map((dir) => join(root, dir, "package.json"))
      .filter((path) => existsSync(path))
      .map(manifest)
      .filter((entry) => entry.private !== true),
  ].sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
}

export function publishTargets(root = resolve(import.meta.dir, "..")): string[] {
  return publishManifests(root).map((entry) => entry.name);
}

const registry = (path: string) => fetch(`https://registry.npmjs.org/${path}`, { headers: { accept: "application/vnd.npm.install-v1+json" } });

/** each `name@version` this checkout would publish that npm does not have yet */
export async function unpublishedVersions(root = resolve(import.meta.dir, "..")): Promise<string[]> {
  const missing: string[] = [];
  for (const { name, version } of publishManifests(root)) {
    const response = await registry(`${name.replace("/", "%2f")}/${version}`);
    if (response.status === 404) missing.push(`${name}@${version}`);
    else if (!response.ok) throw new Error(`npm registry lookup for ${name}@${version} failed: HTTP ${response.status}`);
  }
  return missing;
}

if (import.meta.main && process.argv[2] === "--unpublished") {
  for (const entry of await unpublishedVersions()) console.log(entry);
} else if (import.meta.main) {
  const names = publishTargets();
  const missing: string[] = [];
  for (const name of names) {
    const response = await registry(name.replace("/", "%2f"));
    if (response.status === 404) missing.push(name);
    else if (!response.ok) throw new Error(`npm registry lookup for ${name} failed: HTTP ${response.status}`);
  }
  if (names.length === 0) console.log("No public packages: nothing to publish.");
  else if (missing.length === 0) console.log(`All ${names.length} public package(s) exist on npm.`);
  else if (process.env.NPM_TOKEN) console.log(`Not on npm yet, will be created with NPM_TOKEN: ${missing.join(", ")}`);
  else {
    console.error(`Not on npm yet: ${missing.join(", ")}. Trusted publishing cannot create a package; see docs/RELEASING.md.`);
    process.exit(1);
  }
}
