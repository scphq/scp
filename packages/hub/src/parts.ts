import { RelayError } from "@scp-dev/core"

/** the most views one part of an endpoint list carries, in a mirror frame or an `endpoints` notification */
export const PART_VIEWS = 4096
/** the most bytes one part's views take, a frame less room for its envelope */
export const PART_BYTES = 262_144 - 1024
/** the most parts one sync is sent in */
export const SYNC_PARTS = 4096
/** the most endpoints one sync carries: it bounds what a receiver holds for one machine while the sync is open */
export const SYNC_ENDPOINTS = 65_536

export interface SyncPart {
  id: string
  part: number
  parts: number
}

const encoder = new TextEncoder()

type Refs = { address?: unknown; parent_ep?: unknown; caps?: unknown }

const handleOf = (view: Refs) => {
  const address = String(view.address)
  return address.slice(address.lastIndexOf("/") + 1)
}

/** the handles of its machine a view names: its parent, and the endpoints its caps were granted by or reach through */
function refsOf(view: Refs): string[] {
  const refs = typeof view.parent_ep === "string" ? [view.parent_ep] : []
  const caps = view.caps as { caps?: { by?: unknown; sels?: { via?: unknown }[] }[]; allow?: Record<string, { via?: unknown }[]> } | null | undefined
  const ref = (value: unknown) => {
    if (typeof value === "string" && value.startsWith("ep:")) refs.push(value.slice(3))
  }
  for (const cap of Array.isArray(caps?.caps) ? caps.caps : []) {
    ref(cap?.by)
    for (const entry of Array.isArray(cap?.sels) ? cap.sels : []) ref(entry?.via)
  }
  for (const list of Object.values(caps?.allow ?? {})) for (const entry of Array.isArray(list) ? list : []) ref(entry?.via)
  return refs
}

/** `views` with every view after the views of the same list it names, where no cycle prevents it, so a part never names a row a later part brings */
export function referencedFirst<T>(views: readonly T[]): T[] {
  const byHandle = new Map(views.map((view) => [handleOf(view as Refs), view]))
  const placed = new Set<T>()
  const out: T[] = []
  for (const root of views) {
    if (placed.has(root)) continue
    const stack: { view: T; refs: string[] }[] = [{ view: root, refs: refsOf(root as Refs) }]
    const open = new Set<T>([root])
    while (stack.length) {
      const top = stack.at(-1)!
      const next = top.refs.length ? byHandle.get(top.refs.pop()!) : undefined
      if (next !== undefined && !placed.has(next) && !open.has(next)) {
        open.add(next)
        stack.push({ view: next, refs: refsOf(next as Refs) })
        continue
      }
      if (top.refs.length) continue
      stack.pop()
      open.delete(top.view)
      placed.add(top.view)
      out.push(top.view)
    }
  }
  return out
}

/**
 * a delta's views that must apply in one frame: those that carry `was`, those whose handle a `was` names, and every view of the delta
 * they name, transitively, so the frame never names a row a later frame brings; the rest go after it
 */
export function renameGroup<T>(views: readonly T[]): { together: T[]; rest: T[] } {
  const renamed = new Set(views.flatMap((view) => ((view as { was?: unknown }).was === undefined ? [] : [String((view as { was?: unknown }).was)])))
  const byHandle = new Map(views.map((view) => [handleOf(view as Refs), view]))
  const together = new Set(views.filter((view) => (view as { was?: unknown }).was !== undefined || renamed.has(handleOf(view as Refs))))
  const queue = [...together]
  while (queue.length) {
    for (const ref of refsOf(queue.pop() as Refs)) {
      const view = byHandle.get(ref)
      if (view !== undefined && !together.has(view)) {
        together.add(view)
        queue.push(view)
      }
    }
  }
  return { together: referencedFirst([...together]), rest: views.filter((view) => !together.has(view)) }
}

/**
 * `views` in parts of at most {@link PART_VIEWS} views and {@link PART_BYTES} bytes; a single view over the byte bound is `too_large`. A
 * list that takes more than one part goes out with each view after the views it names
 */
export function endpointParts<T>(views: readonly T[], name: (view: T) => string = (view) => String((view as { address?: unknown }).address)): T[][] {
  const parts = split(views, name)
  return parts.length > 1 ? split(referencedFirst(views), name) : parts
}

function split<T>(views: readonly T[], name: (view: T) => string): T[][] {
  const parts: T[][] = [[]]
  let bytes = 0
  for (const view of views) {
    const size = encoder.encode(JSON.stringify(view)).length + 1
    if (size > PART_BYTES) throw new RelayError("too_large", `${name(view)} mirrors ${size} bytes, over the hub's ${PART_BYTES} byte frame`)
    const last = parts.at(-1)!
    if (last.length && (last.length >= PART_VIEWS || bytes + size > PART_BYTES)) {
      parts.push([view])
      bytes = size
      continue
    }
    last.push(view)
    bytes += size
  }
  return parts
}

/** a frame's place in a list sent in several frames (`part` of `parts` under one `id`), or null for a list of one frame */
export function syncPart(value: unknown): SyncPart | null {
  if (value === undefined || value === null) return null
  const { id, part, parts } = value as { id?: unknown; part?: unknown; parts?: unknown }
  if (
    typeof id !== "string" ||
    !id ||
    id.length > 64 ||
    !Number.isInteger(parts) ||
    (parts as number) < 1 ||
    (parts as number) > SYNC_PARTS ||
    !Number.isInteger(part) ||
    (part as number) < 1 ||
    (part as number) > (parts as number)
  ) {
    throw new RelayError("invalid_params", "sync is { id, part, parts } of a full mirror in several frames")
  }
  return { id, part: part as number, parts: parts as number }
}

/** where a receiver is in the syncs it takes, one open sync per machine */
export class SyncTracker {
  private readonly open = new Map<string, { id: string; parts: number; next: number; seen: Set<string> }>()
  /** the last 256 `<machine>/<sync id>` whose parts came out of order: their later parts, a new part 1 too, apply as deltas */
  private broken: string[] = []

  /**
   * the frame `sync` of `machine`: whether it is intact (in order) and closing (its last part), and the remotes the sync listed so far
   * when intact. `commit` records it once the frame applied; a frame that was refused leaves the sync as it was
   */
  take(machine: string, sync: SyncPart): { intact: boolean; closing: boolean; seen?: Set<string>; commit: () => void } {
    const key = `${machine}/${sync.id}`
    const broken = this.broken.includes(key)
    let state = this.open.get(machine)
    if (sync.part === 1 && !broken && state?.id !== sync.id) state = { id: sync.id, parts: sync.parts, next: 1, seen: new Set() }
    const intact = state !== undefined && state.id === sync.id && state.parts === sync.parts && state.next === sync.part
    const closing = intact && sync.part === sync.parts
    const seen = intact ? new Set(state!.seen) : undefined
    return {
      intact,
      closing,
      ...(seen ? { seen } : {}),
      commit: () => {
        if (intact && !closing) this.open.set(machine, { ...state!, next: state!.next + 1, seen: seen! })
        else this.open.delete(machine)
        if (!intact && !broken) this.broken = [...this.broken.slice(-255), key]
      },
    }
  }

  forget(machine?: string): void {
    if (machine === undefined) this.open.clear()
    else this.open.delete(machine)
  }
}
