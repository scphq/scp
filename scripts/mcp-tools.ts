import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { TOOLS, ToolInputError } from "../packages/core/src/mcp-tools";
import { objToolCall } from "../packages/core/src/obj-text";

/** the native MCP server's copy of TOOLS: one tool per line, in TOOLS order, so a tool can be left out without reordering the rest */
export const toolsFile = join(import.meta.dir, "../crates/scp-mcp/tools.json");
/** relay_objectives arguments and the obj_* request or input error each gives, for the native server's tests */
export const objToolFile = join(import.meta.dir, "../crates/scp-mcp/obj-tool.json");

export function toolsJson(): string {
  return `[\n${TOOLS.map((tool) => JSON.stringify(tool)).join(",\n")}\n]\n`;
}

const OBJ_TOOL_CASES: Record<string, unknown>[] = [
  {},
  { action: "list", query: "state:todo agent:me", view: "my", space: "local/scp", limit: 20, cursor: "c" },
  { query: "  " },
  { action: "list", limit: 0.5 },
  { action: "list", item: "SCP-1" },
  { action: "list", zeta: 1, alpha: 2 },
  { action: "find" },
  { action: "show", item: "SCP-1", include: ["links", "comments"] },
  { action: "show", item: "SCP-1", include: [] },
  { action: "show", item: "SCP-1", include: ["files"] },
  { action: "show", item: "SCP-1", include: "links" },
  { action: "show" },
  { action: "show", item: " " },
  { action: "create", title: "fix it", space: "local/scp" },
  { action: "create", title: "child", parent: "SCP-1", kind: "project", body: "brief", fields: { status: "in_progress", priority: 2, labels: ["a"] } },
  { action: "create", title: "x" },
  { action: "create", title: "x", space: "s", parent: "SCP-1" },
  { action: "create", title: "x", parent: "SCP-1", kind: "initiative" },
  { action: "create", title: "x", space: "s", kind: "epic" },
  { action: "create", title: "x", space: "s", fields: { title: "y" } },
  { action: "create", title: "x", space: "s", fields: [1] },
  { action: "create", space: "s" },
  { action: "update", item: "SCP-1", set: { state: "in_review", agent: null }, if_version: 3 },
  { action: "update", item: "SCP-1", set: {} },
  { action: "update", item: "SCP-1" },
  { action: "update", item: "SCP-1", set: { state: "done" }, if_version: -1 },
  { action: "claim", item: "SCP-1" },
  { action: "claim", item: "SCP-1", release: true },
  { action: "claim", item: "SCP-1", release: false },
  { action: "claim", item: "SCP-1", release: "yes" },
  { action: "comment", item: "SCP-1", text: "done in #12" },
  { action: "comment", item: "SCP-1" },
  { action: "link", item: "SCP-1", url: "https://github.com/a/b/pull/7" },
  { action: "link", item: "SCP-1", url: "https://example.com/doc", link_kind: "doc", title: "spec" },
  { action: "link", item: "SCP-1", url: "ftp://x" },
  { action: "link", item: "SCP-1", url: "https://x", to: "SCP-2" },
  { action: "link", item: "SCP-1", relation: "blocked_by", to: "SCP-2" },
  { action: "link", item: "SCP-1", relation: "blocks" },
  { action: "link", item: "SCP-1", relation: "blocks", to: "SCP-2", title: "t" },
  { action: "link", item: "SCP-1", relation: "parent", to: "SCP-2" },
  { action: "link", item: "SCP-1" },
  { action: "link", item: "SCP-1", url: "https://x", relation: "related", to: "SCP-2" },
  { action: "wake", item: "SCP-1" },
  { action: "wake", item: "SCP-1", note: "CI failed", fresh: true },
  { action: "wake", item: "SCP-1", fresh: "yes" },
  { action: "wake", note: "x" },
  { action: "wake", item: "SCP-1", text: "x" },
];

export function objToolJson(): string {
  const rows = OBJ_TOOL_CASES.map((args) => {
    let n = 0;
    try {
      return { args, call: objToolCall(args, () => `c${++n}`) };
    } catch (error) {
      if (!(error instanceof ToolInputError)) throw error;
      return { args, error: error.message };
    }
  });
  return `[\n${rows.map((row) => JSON.stringify(row)).join(",\n")}\n]\n`;
}

/** throws when crates/scp-mcp/tools.json or obj-tool.json is not what the TypeScript side generates */
export function checkTools(): void {
  if (readFileSync(toolsFile, "utf8") !== toolsJson()) throw new Error(`${toolsFile} is stale: run bun scripts/mcp-tools.ts`);
  if (readFileSync(objToolFile, "utf8") !== objToolJson()) throw new Error(`${objToolFile} is stale: run bun scripts/mcp-tools.ts`);
}

if (import.meta.main) {
  writeFileSync(toolsFile, toolsJson());
  writeFileSync(objToolFile, objToolJson());
}
