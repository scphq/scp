import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { basename, dirname, join, sep } from "node:path";
import ts from "typescript";
import { type Manifest, publishPackages, type Target, workspaceManifests } from "./publish-manifests";

const BUN_ONLY = new Set(["@scp-dev/broker/testing"]);
const RELEASE_RELAY_PACKAGES = new Set(["@scp-dev/dashboard"]);
const root = mkdtempSync(join(tmpdir(), "scp-packed-"));

function directory(name: string) {
  const path = join(root, name);
  mkdirSync(path);
  return path;
}

function run(cwd: string, command: string, ...args: string[]) {
  const env = {
    PATH: process.env.PATH,
    HOME: join(root, "home"),
    XDG_CONFIG_HOME: join(root, "config"),
    SCP_DIR: join(root, "scp"),
    SCP_NATIVE: "0",
  };
  return execute(cwd, env, command, args);
}

function execute(cwd: string, env: NodeJS.ProcessEnv, command: string, args: string[]) {
  const result = spawnSync(command, args, { cwd, env, encoding: "utf8", timeout: 60_000 });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr.trim() || result.stdout.trim() || `exit ${result.signal ?? result.status}`);
  return result.stdout.trim();
}

function fail(label: string, error: unknown) {
  const message = error instanceof Error ? error.message : String(error);
  console.error(`FAIL ${label}: ${message.split("\n").slice(0, 6).join(" ")}`);
  process.exitCode = 1;
}

function check(label: string, action: () => void) {
  try {
    action();
    console.log(`ok ${label}`);
  } catch (error) {
    fail(label, error);
  }
}

function imports(file: string) {
  const source = ts.createSourceFile(file, readFileSync(file, "utf8"), ts.ScriptTarget.Latest);
  const names = new Set<string>();
  function visit(node: ts.Node) {
    let specifier: ts.Node | undefined;
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) specifier = node.moduleSpecifier;
    else if (ts.isExternalModuleReference(node)) specifier = node.expression;
    else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) specifier = node.argument.literal;
    else if (ts.isCallExpression(node)) {
      const callee = node.expression;
      if (callee.kind === ts.SyntaxKind.ImportKeyword || (ts.isIdentifier(callee) && callee.text === "require")) specifier = node.arguments[0];
    }
    if (specifier && ts.isStringLiteralLike(specifier)) names.add(specifier.text);
    ts.forEachChild(node, visit);
  }
  visit(source);
  return names;
}

function resolvesInside(pkg: string, file: string, specifier: string) {
  try {
    return realpathSync(createRequire(file).resolve(specifier)).startsWith(pkg + sep);
  } catch {
    return false;
  }
}

function checkContents(name: string, pkg: string, privateNames: Set<string>) {
  const files = new Bun.Glob("**/*.{js,mjs,cjs,ts,mts,cts}").scanSync({ cwd: pkg, dot: true });
  let ok = true;
  for (const path of files) {
    const file = join(pkg, path);
    for (const specifier of imports(file)) {
      const relative = /^\.{1,2}(?:\/|$)/.test(specifier);
      const isPrivate = specifier.startsWith("@scp-dev/") && privateNames.has(specifier.split("/", 2).join("/"));
      if (isPrivate || (relative && !resolvesInside(pkg, file, specifier))) {
        console.error(`FAIL ${name}: ${path} -> ${specifier}`);
        ok = false;
      }
    }
  }
  if (ok) console.log(`ok contents ${name}`);
  else process.exitCode = 1;
}

function hasJS(target: Target): boolean {
  if (typeof target === "string") return /\.[cm]?js$/.test(target);
  return target !== null && Object.values(target).some(hasJS);
}

function entries({ name, exports, main }: Manifest & { main?: string }) {
  if (!exports) return main ? [name] : [];
  const paths = typeof exports === "object" && Object.keys(exports).some((key) => key.startsWith(".")) ? exports : { ".": exports };
  const names: string[] = [];
  for (const [path, target] of Object.entries(paths)) {
    if (path.includes("*")) throw new Error(`${name}: cannot enumerate exports pattern ${path}`);
    if (path !== "./package.json" && hasJS(target)) names.push(name + path.slice(1));
  }
  return names;
}

function pack() {
  const staging = directory("staging");
  const tarballs = directory("tarballs");
  const workspaces = workspaceManifests();
  const privateNames = new Set(workspaces.filter(({ json }) => json.private).map(({ json }) => json.name));
  const packages = publishPackages(workspaces);
  const archives: string[] = [];
  if (!packages.length) throw new Error("No packages to publish");
  for (const name of RELEASE_RELAY_PACKAGES) {
    const workspace = workspaces.find(({ json }) => json.name === name);
    if (!workspace?.json.private) throw new Error(`${name}: expected a private workspace for release-relay.yml`);
    privateNames.delete(name);
    packages.push(workspace);
  }
  for (const { path, json } of packages) {
    const src = dirname(path);
    if (!statSync(join(src, "dist"), { throwIfNoEntry: false })?.isDirectory()) throw new Error(`${json.name}: missing dist, run bun run build:packages`);
    const copy = join(staging, basename(src));
    if (RELEASE_RELAY_PACKAGES.has(json.name)) {
      mkdirSync(copy);
      for (const file of ["package.json", "README.md", "dist"]) cpSync(join(src, file), join(copy, file), { recursive: true });
      run(copy, "npm", "pkg", "delete", "private", "devDependencies", "scripts");
    } else {
      cpSync(src, copy, { recursive: true, filter: (file) => basename(file) !== "node_modules" });
      writeFileSync(join(copy, "package.json"), JSON.stringify(json, null, 2));
    }
    const packed = JSON.parse(run(copy, "npm", "pack", "--json", "--pack-destination", tarballs));
    const archive = join(tarballs, packed[0].filename);
    archives.push(archive);
    const unpacked = directory(`${basename(src)}-unpacked`);
    run(unpacked, "tar", "-xzf", archive);
    checkContents(json.name, realpathSync(join(unpacked, "package")), privateNames);
  }
  return { packages, archives };
}

function checkHandles(project: string, ci: boolean) {
  const home = directory(ci ? "ci" : "fresh");
  const cwd = join(home, "fern");
  mkdirSync(join(cwd, ".git"), { recursive: true });
  const bin = join(project, "node_modules", ".bin");
  const tools = join(home, "bin");
  mkdirSync(tools);
  for (const name of ["node", "ps"]) symlinkSync(Bun.which(name)!, join(tools, name));
  const env = {
    PATH: `${bin}:${tools}`,
    HOME: home,
    SCP_NATIVE: "0",
    SCP_HARNESS_DETECT: "0",
    ...(ci ? { CI: "1" } : {}),
  };
  const swarm = (...args: string[]) => execute(cwd, env, join(bin, "swarm"), args);
  swarm("setup", "--write");
  swarm("hooks", "install", "--harness", "claude", "--scope", "user", "--write");
  const hooks = JSON.parse(readFileSync(join(home, ".claude", "settings.json"), "utf8")).hooks;
  if (!hooks.SessionStart[0].hooks[0].command.includes(" hook claude")) throw new Error("no installed SessionStart hook");
  const file = join(home, ".config", "scp", "config.json");
  const handles = existsSync(file) ? JSON.parse(readFileSync(file, "utf8")).handles : undefined;
  if (handles !== (ci ? undefined : "code")) throw new Error(`unexpected handles setting: ${handles}`);
  try {
    const nudge = swarm("hook", "claude", "SessionStart", "--no-inject");
    if (!nudge.includes("relay_set_title")) throw new Error("no SessionStart nudge");
    const { endpoints } = JSON.parse(swarm("list", "--json")) as { endpoints: { kind: string; address: string }[] };
    const agents = endpoints.filter((e) => e.kind === "agent");
    const expected = ci ? /^local\/claude-fern$/ : /^local\/claude-(?=[a-f]*[0-9])(?=[0-9]*[a-f])[a-f0-9]{6}$/;
    if (agents.length !== 1 || !expected.test(agents[0]!.address)) throw new Error(`unexpected agents: ${JSON.stringify(agents)}`);
  } finally {
    swarm("daemon", "stop");
  }
}

function smoke() {
  const project = directory("project");
  for (let dir = dirname(realpathSync(project)); ; dir = dirname(dir)) {
    if (existsSync(join(dir, "package.json")) || existsSync(join(dir, "node_modules"))) throw new Error(`Project is not isolated from ${dir}`);
    if (dir === dirname(dir)) break;
  }
  for (const dir of ["home", "config", "scp"]) directory(dir);
  const { packages, archives } = pack();
  writeFileSync(join(project, "package.json"), JSON.stringify({ private: true, type: "module" }));
  run(project, "npm", "install", "--omit=optional", "--no-audit", "--no-fund", "--ignore-scripts", ...archives);
  console.log(`ok npm install ${archives.length} tarballs`);
  check("installed swarm fresh code", () => checkHandles(project, false));
  check("installed swarm CI folder", () => checkHandles(project, true));
  writeFileSync(join(project, "import.mjs"), "await import(process.argv[2]);\n");
  for (const { json } of packages) {
    const { name, bin } = json;
    const bins = typeof bin === "string" ? { [basename(name)]: bin } : bin;
    for (const runtime of ["node", "bun"]) {
      for (const entry of entries(json)) {
        if (runtime === "node" && BUN_ONLY.has(entry)) continue;
        check(`${runtime} import ${entry}`, () => {
          if (runtime === "node") run(project, runtime, "--input-type=module", "-e", `await import(${JSON.stringify(entry)})`);
          else run(project, runtime, "import.mjs", entry);
        });
      }
      for (const [command, path] of Object.entries(bins ?? {})) {
        for (const flag of ["--version", "--help"]) {
          check(`${runtime} bin ${name} ${command} ${flag}`, () => run(project, runtime, join("node_modules", name, path), flag));
        }
      }
    }
  }
}

try {
  smoke();
} catch (error) {
  fail("packed packages", error);
} finally {
  rmSync(root, { recursive: true, force: true });
}
