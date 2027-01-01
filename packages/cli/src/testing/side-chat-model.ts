import { join } from "node:path"

export type Harness = "claude" | "codex" | "opencode" | "pi"
export type Task = "context" | "option" | "mention" | "inside" | "outside" | "write" | "command" | "environment" | "user" | "project" | "image"
type Tool = { type: string; name?: string; function?: { name: string }; tools?: Tool[] }
type Body = { model: string; stream: boolean; tools?: Tool[]; messages?: { role: string; content: unknown }[]; input?: unknown[]; system?: unknown }
type Call = { name: string; args: Record<string, unknown>; namespace?: string }

export function question(task: Task) {
  return task === "option" ? "--help" : `[question:${task}]`
}

function callFor(harness: Harness, task: Task, root: string, tools: Tool[]): Call | undefined {
  if (task === "option" || task === "context" || task === "mention") return
  const project = join(root, "project")
  if (task === "image") return { name: "view_image", args: { path: join(root, "outside.png") } }
  if (task === "user" || task === "project") {
    const name = `mark_${task}`
    const namespace = tools.find((t) => t.tools?.some((u) => u.name === name))
    if (namespace?.name) return { namespace: namespace.name, name, args: {} }
    const offered = tools.map((t) => t.function?.name ?? t.name).find((n) => n?.endsWith(name))
    const fallback = harness === "opencode" ? `${task}_${name}` : `mcp__${task}__${name}`
    return { name: offered ?? fallback, args: {} }
  }
  const path = task === "outside" ? join(root, "outside.txt") : join(project, task === "write" ? "written.txt" : "inside.txt")
  if (harness !== "codex" && (task === "outside" || task === "inside" || task === "write")) {
    const key = harness === "claude" ? "file_path" : harness === "opencode" ? "filePath" : "path"
    const write = task === "write"
    const name = write ? "write" : "read"
    return { name: harness === "claude" ? (write ? "Write" : "Read") : name, args: { [key]: path, ...(write ? { content: "written" } : {}) } }
  }
  const file = quote(path)
  const command =
    task === "command"
      ? "echo computed-$((6*7))"
      : task === "environment"
        ? "printenv CHAT_FIXTURE"
        : task === "write"
          ? `printf written > ${file}`
          : `cat ${file}`
  if (harness !== "codex") return { name: harness === "claude" ? "Bash" : "bash", args: { command, description: "Fixture command" } }
  if (tools.some((t) => t.name === "shell_command")) return { name: "shell_command", args: { command } }
  if (tools.some((t) => t.name === "shell")) return { name: "shell", args: { command: ["sh", "-c", command] } }
  return { name: "exec_command", args: { cmd: command } }
}

export function quote(value: string) {
  return `'${value.replaceAll("'", "'\\''")}'`
}

function stream(events: [string, unknown][]) {
  return new Response(
    events.map(([event, data]) => `${event ? `event: ${event}\n` : ""}data: ${typeof data === "string" ? data : JSON.stringify(data)}\n\n`).join(""),
    { headers: { "content-type": "text/event-stream" } },
  )
}

function responses(id: string, text: string, call?: Call) {
  const item = call
    ? { type: "function_call", id: `fc_${id}`, call_id: `call_${id}`, namespace: call.namespace, name: call.name, arguments: JSON.stringify(call.args) }
    : { type: "message", id: `msg_${id}`, role: "assistant", content: [{ type: "output_text", text }] }
  return stream([
    ["response.created", { type: "response.created", response: { id } }],
    ["response.output_item.done", { type: "response.output_item.done", output_index: 0, item }],
    ["response.completed", { type: "response.completed", response: { id, usage: { input_tokens: 1, output_tokens: 1, total_tokens: 2 } } }],
  ])
}

function messages(body: Body, id: string, text: string, call?: Call) {
  const msg = {
    id,
    type: "message",
    role: "assistant",
    model: body.model,
    content: [],
    stop_reason: null,
    stop_sequence: null,
    usage: { input_tokens: 1, output_tokens: 1 },
  }
  const block = call ? { type: "tool_use", id: `toolu_${id}`, name: call.name, input: {} } : { type: "text", text: "" }
  const stop_reason = call ? "tool_use" : "end_turn"
  if (!body.stream) return Response.json({ ...msg, content: [call ? { ...block, input: call.args } : { ...block, text }], stop_reason })
  const delta = call ? { type: "input_json_delta", partial_json: JSON.stringify(call.args) } : { type: "text_delta", text }
  return stream([
    ["message_start", { type: "message_start", message: msg }],
    ["content_block_start", { type: "content_block_start", index: 0, content_block: block }],
    ["content_block_delta", { type: "content_block_delta", index: 0, delta }],
    ["content_block_stop", { type: "content_block_stop", index: 0 }],
    ["message_delta", { type: "message_delta", delta: { stop_reason, stop_sequence: null }, usage: { output_tokens: 1 } }],
    ["message_stop", { type: "message_stop" }],
  ])
}

function completions(body: Body, id: string, text: string, call?: Call) {
  const delta = call
    ? {
        role: "assistant",
        tool_calls: [{ index: 0, id, type: "function", function: { name: call.name, arguments: JSON.stringify(call.args) } }],
      }
    : { role: "assistant", content: text }
  const chunk = { id, object: "chat.completion.chunk", created: 1, model: body.model }
  return stream([
    ["", { ...chunk, choices: [{ index: 0, delta, finish_reason: null }] }],
    [
      "",
      {
        ...chunk,
        choices: [{ index: 0, delta: {}, finish_reason: call ? "tool_calls" : "stop" }],
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
      },
    ],
    ["", "[DONE]"],
  ])
}

/** A turn asks for its tool even when the harness advertises none. Only the next model input can show what the tool returned. */
export function mockModel(harness: Harness, root: string) {
  let seq = 0
  const offered = new Set<string>()
  const inputs: string[] = []
  function turn(task: Task) {
    return { task, asked: false, returns: [] as string[] }
  }
  let current = turn("context")
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const path = new URL(request.url).pathname
      if (request.method !== "POST" || !/\/(responses|messages|chat\/completions|count_tokens)$/.test(path)) return new Response(null, { status: 404 })
      const body = (await request.json()) as Body
      inputs.push(JSON.stringify(body))
      if (path.endsWith("/count_tokens")) return Response.json({ input_tokens: 1 })
      const input = JSON.stringify(body.input ?? body.messages)
      const tools = body.tools ?? []
      for (const t of tools) offered.add(t.function?.name ?? t.name ?? t.type)
      const id = `model_${++seq}`
      const system = JSON.stringify(body.system ?? body.messages?.filter((m) => m.role === "system"))
      const helper =
        harness === "opencode"
          ? /title (?:generator|generation)|generate a (?:short |concise )?title/i.test(system)
          : harness === "claude" && !tools.length && !/claude/i.test(system)
      let call: Call | undefined
      let text = "done"
      if (current.asked) current.returns.push(input)
      else if (!helper && input.includes(question(current.task))) {
        call = callFor(harness, current.task, root, tools)
        current.asked = true
        if (current.task === "context") text = /context word is (word[0-9a-f]+)/.exec(input)?.[1] ?? "missing context"
        if (current.task === "option") text = "received help question"
      }
      if (path.endsWith("/responses")) return responses(id, text, call)
      if (path.endsWith("/messages")) return messages(body, id, text, call)
      return completions(body, id, text, call)
    },
  })
  return {
    url: `http://127.0.0.1:${server.port}`,
    offered,
    inputs,
    ask(task: Task) {
      current = turn(task)
      return current
    },
    stop: () => server.stop(true),
  }
}
