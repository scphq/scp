import { type HubJudgeOptions, judgeFromEnv } from "@scp-dev/hub";
import type { JudgePolicy } from "@scp-dev/core";
import type { Env } from "../env";

/** the Worker tells the hub whether its org turned the judge on: `1` or `0`, set by the Worker only */
export const JUDGE_HEADER = "x-scp-hub-judge";

/** the hosted relay's judge from its env, or null when a model, a key, a known provider or a valid URL is missing: then nothing is judged */
export function judgeSetup(env: Env): { policy: JudgePolicy; options: HubJudgeOptions } | null {
  // a bound fetch: the Workers runtime refuses one called as another object's method
  return judgeFromEnv(env, (input, init) => fetch(input, init));
}
