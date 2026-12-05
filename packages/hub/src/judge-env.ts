import { HttpJudgeClient, JUDGE_PROVIDERS, type JudgePolicy, type JudgeProvider, judgeModel, judgeProvidersAt } from "@scp-dev/core"
import type { HubJudgeOptions } from "./hub"

/** a relay operator's judge settings: the model at its provider, an optional API base in place of the provider's, and the key */
export interface JudgeEnv {
  JUDGE_MODEL?: string | undefined
  /** `openrouter` (default), `openai` or `anthropic` */
  JUDGE_PROVIDER?: string | undefined
  /** an OpenAI- or Anthropic-shaped API base (`.../v1`): https, or http to a loopback host */
  JUDGE_BASE_URL?: string | undefined
  JUDGE_API_KEY?: string | undefined
  /** the key when JUDGE_API_KEY is unset */
  OPENROUTER_API_KEY?: string | undefined
}

const KEY_ENV = "JUDGE_API_KEY"

/**
 * a relay's judge of each account's own sends from its operator's settings: enforce, fail open after 12 s, effort medium, every
 * send between the account's machines, no budget and no cap on held messages. Null when the model, the key, a known provider or a
 * valid URL is missing: then nothing is judged
 */
export function judgeFromEnv(env: JudgeEnv, fetcher?: typeof fetch): { policy: JudgePolicy; options: HubJudgeOptions } | null {
  const model = env.JUDGE_MODEL?.trim()
  const key = env.JUDGE_API_KEY?.trim() || env.OPENROUTER_API_KEY?.trim()
  if (!model || !key) return null
  const id = `${env.JUDGE_PROVIDER?.trim() || "openrouter"}/${model}`
  let providers: Readonly<Record<string, JudgeProvider>> = JUDGE_PROVIDERS
  try {
    const base = env.JUDGE_BASE_URL?.trim()
    if (base) providers = judgeProvidersAt(base)
    judgeModel(id, providers)
  } catch {
    return null
  }
  return {
    policy: {
      mode: "enforce",
      fail: "open",
      timeout_s: 12,
      model: { id, effort: "medium", key_env: KEY_ENV },
      budget: { per_minute: Infinity, per_hour: Infinity },
      boundaries: [{ from: "*", to: "*" }],
    },
    options: {
      env: { [KEY_ENV]: key },
      client: (m, k) => new HttpJudgeClient({ model: m.id, effort: m.effort, key: k, providers, ...(fetcher ? { fetch: fetcher } : {}) }),
      limits: { heldPerSender: Infinity },
    },
  }
}
