/** the close code of a hub that is updating, or too busy to take this bridge now: wait for the rollout, then link again */
export const ROLLOUT_CLOSE = 4012

/** the hub's rollout status, relative to its origin */
export const ROLLOUT_PATH = "/v1/rollout"

/** how long a rollout status answer may be cached */
export const ROLLOUT_CACHE_S = 5

/** a bridge's wait after a 4012 that came without a notification */
export const ROLLOUT_DEFAULTS: RolloutNotice = { id: "", wait_s: 300, poll_s: 15, jitter_s: 10 }

/** forwards one sender may keep in the outbox while the hub is updating */
export const OUTBOX_PER_SENDER = 1000

/** the warning on a forward kept in the outbox */
export const OUTBOX_WARNING = "queued: the hub is updating; sent when the bridge links again"

const BOUNDS = { wait_s: [1, 3600], poll_s: [1, 300], jitter_s: [0, 600] } as const

/** what a hub tells a bridge before closing it with {@link ROLLOUT_CLOSE} */
export interface RolloutNotice {
  /** the rollout, or the hub instance, the bridge waits on */
  id: string
  /** the longest the bridge waits before linking again anyway */
  wait_s: number
  /** how often it reads the rollout status */
  poll_s: number
  /** the window its next link is spread over */
  jitter_s: number
}

export type RolloutState = "updating" | "done" | "aborted"

/** `GET /v1/rollout` */
export interface RolloutStatus extends RolloutNotice {
  state: RolloutState
  version?: string
  step?: number
  steps?: number
}

const seconds = (value: unknown, [min, max]: readonly [number, number]): number | null =>
  typeof value === "number" && Number.isFinite(value) ? Math.min(max, Math.max(min, value)) : null

/** a notification's or status answer's timing, clamped to the bounds, the defaults standing in for what is missing */
function timing(value: Record<string, unknown>): Omit<RolloutNotice, "id"> {
  return {
    wait_s: seconds(value.wait_s, BOUNDS.wait_s) ?? ROLLOUT_DEFAULTS.wait_s,
    poll_s: seconds(value.poll_s, BOUNDS.poll_s) ?? ROLLOUT_DEFAULTS.poll_s,
    jitter_s: seconds(value.jitter_s, BOUNDS.jitter_s) ?? ROLLOUT_DEFAULTS.jitter_s,
  }
}

/** a rollout or hub instance id: ASCII, so every engine counts its length alike */
export const ROLLOUT_ID = /^[A-Za-z0-9._:-]{1,64}$/

const rolloutId = (value: unknown): string | null => (typeof value === "string" && ROLLOUT_ID.test(value) ? value : null)
const counter = (value: unknown): number | undefined => (Number.isSafeInteger(value) && (value as number) >= 0 ? (value as number) : undefined)

/** a `rollout` notification's params, or null when they name no rollout */
export function rolloutNotice(value: unknown): RolloutNotice | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null
  const record = value as Record<string, unknown>
  const id = rolloutId(record.id)
  return id === null ? null : { id, ...timing(record) }
}

/** a `GET /v1/rollout` answer, or null when it is not one, a malformed id included: a bad answer never ends a wait */
export function rolloutStatus(value: unknown): RolloutStatus | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null
  const record = value as Record<string, unknown>
  const state = record.state
  if (state !== "updating" && state !== "done" && state !== "aborted") return null
  const id = rolloutId(record.id)
  if (id === null) return null
  const step = counter(record.step)
  const steps = counter(record.steps)
  return {
    id,
    state,
    ...timing(record),
    ...(typeof record.version === "string" ? { version: record.version } : {}),
    ...(step === undefined ? {} : { step }),
    ...(steps === undefined ? {} : { steps }),
  }
}

/** the rollout status URL of a hub origin */
export function rolloutUrl(origin: string): string {
  return new URL(ROLLOUT_PATH, origin).toString()
}

/** a uniformly random delay of up to `jitter_s`, in ms */
export function jitterMs(jitterS: number, random: number = Math.random()): number {
  return Math.round(Math.max(0, jitterS) * 1000 * random)
}
