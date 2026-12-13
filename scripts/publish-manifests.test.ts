import { expect, test } from "bun:test";
import { posix } from "node:path";
import { publishManifest, publishPackages, type Target } from "./publish-manifests";

const pkg = { name: "example", version: "1.0.0" };
const versions = new Map([["dep", "1.2.3"]]);

test("publishing removes nested bun conditions and preserves the order of other conditions", () => {
  const entry = { bun: "./src/index.ts", types: "./dist/index.d.ts", default: "./dist/index.js" };
  const built = { types: entry.types, default: entry.default };
  const manifest = {
    ...pkg,
    exports: {
      ".": entry,
      "./nested": { import: { node: entry, bun: "./src/node.ts", default: [entry, null] } },
      "./package.json": "./package.json",
    },
  };
  const original = structuredClone(manifest);
  const root = publishManifest({ ...pkg, exports: entry }, versions).exports;
  expect(root).toEqual(built);
  expect(Object.keys(root!)).toEqual(["types", "default"]);
  expect(publishManifest(manifest, versions).exports).toEqual({
    ".": built,
    "./nested": { import: { node: built, default: [built, null] } },
    "./package.json": "./package.json",
  });
  expect(manifest).toEqual(original);
});

test("workspace shorthand uses the local version and explicit ranges keep their constraints", () => {
  const manifest = {
    ...pkg,
    dependencies: { dep: "workspace:*", external: "^2.0.0" },
    devDependencies: { dep: "workspace:^" },
    peerDependencies: { dep: "workspace:~" },
    optionalDependencies: { dep: "workspace:>=1 <3" },
  };
  expect(publishManifest(manifest, versions)).toEqual({
    ...pkg,
    dependencies: { dep: "1.2.3", external: "^2.0.0" },
    devDependencies: { dep: "^1.2.3" },
    peerDependencies: { dep: "~1.2.3" },
    optionalDependencies: { dep: ">=1 <3" },
  });
  expect(manifest.dependencies.dep).toBe("workspace:*");
  expect(publishManifest({ ...pkg, dependencies: { dep: "workspace:" } }, versions).dependencies?.dep).toBe("1.2.3");
  expect(() => publishManifest({ ...pkg, dependencies: { missing: "workspace:*" } }, versions)).toThrow("missing is not a workspace package");
});

function checkTarget(target: Target): void {
  if (target === null) return;
  if (typeof target === "string") {
    if (target !== "./package.json") expect(posix.normalize(target)).toStartWith("dist/");
    return;
  }
  expect(target).not.toHaveProperty("bun");
  for (const child of Object.values(target)) checkTarget(child);
}

for (const { json } of publishPackages()) {
  test(`${json.name} publishes only built entry points and package.json`, () => {
    expect(json.files).toEqual(["dist"]);
    if (json.exports) checkTarget(json.exports);
    if (json.bin) checkTarget(json.bin);
  });
}
