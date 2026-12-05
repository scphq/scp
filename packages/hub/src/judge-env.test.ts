import { describe, expect, test } from "bun:test"
import { judgeFromEnv } from "./judge-env"

describe("a relay judge from its operator's settings", () => {
  test("needs a model and a key, and judges with the hosted policy", () => {
    expect(judgeFromEnv({})).toBeNull()
    expect(judgeFromEnv({ JUDGE_MODEL: "m" })).toBeNull()
    expect(judgeFromEnv({ JUDGE_API_KEY: "k" })).toBeNull()
    const setup = judgeFromEnv({ JUDGE_MODEL: "vendor/m", OPENROUTER_API_KEY: "k" })!
    expect(setup.policy).toEqual({
      mode: "enforce",
      fail: "open",
      timeout_s: 12,
      model: { id: "openrouter/vendor/m", effort: "medium", key_env: "JUDGE_API_KEY" },
      budget: { per_minute: Infinity, per_hour: Infinity },
      boundaries: [{ from: "*", to: "*" }],
    })
    expect(setup.options.env).toEqual({ JUDGE_API_KEY: "k" })
  })
  test("stays inert for an unknown provider or a URL it may not call", () => {
    expect(judgeFromEnv({ JUDGE_MODEL: "m", JUDGE_API_KEY: "k", JUDGE_PROVIDER: "acme" })).toBeNull()
    expect(judgeFromEnv({ JUDGE_MODEL: "m", JUDGE_API_KEY: "k", JUDGE_BASE_URL: "http://llm.example.com/v1" })).toBeNull()
  })
  test("asks the operator's API base when one is set", async () => {
    const urls: string[] = []
    const fetcher = (async (url: string | URL | Request) => {
      urls.push(String(url))
      return Response.json({ content: [{ type: "text", text: "ok" }] })
    }) as typeof fetch
    const setup = judgeFromEnv({ JUDGE_MODEL: "m", JUDGE_API_KEY: "k", JUDGE_PROVIDER: "anthropic", JUDGE_BASE_URL: "http://127.0.0.1:9/v1" }, fetcher)!
    const client = setup.options.client!(setup.policy.model!, async () => "k")
    await client.judge("p", { signal: new AbortController().signal })
    expect(urls).toEqual(["http://127.0.0.1:9/v1/messages"])
  })
})
