import type { OAuthHelpers } from "@cloudflare/workers-oauth-provider";
export interface Env {
  SCP_LIMITS?: string;
  /** conformance only: a change whose result holds this text fails in the hub's own write */
  /** conformance only: `1` lets the test hooks below take effect */
  SCP_TEST_HOOKS?: string;
  SCP_TEST_HOST_WRITE_FAILS?: string;
  DB: D1Database;
  OAUTH_KV: KVNamespace;
  OAUTH_PROVIDER: OAuthHelpers;
  RELAY_ORIGIN: string;
  /** exact origins, comma separated, a separately hosted objectives app may call `/v1/obj/*` from with a bearer */
  CORS_ORIGINS?: string;
  HUB: DurableObjectNamespace;
  /** the bearer secret of `POST /v1/admin/rollout`; without it that path is not found and every status is `done` */
  ROLLOUT_SECRET?: string;
  CF_VERSION_METADATA?: WorkerVersionMetadata;
  /** the objectives app's built files (apps/objectives/dist) */
  ASSETS?: Fetcher;
  EMAIL?: SendEmail;
  /** `cloudflare` (default), `resend` or `log` */
  MAILER?: string;
  MAIL_FROM?: string;
  RESEND_API_KEY?: string;
  SESSION_SECRET: string;
  TURNSTILE_SITE_KEY: string;
  TURNSTILE_SECRET: string;
  /** the relay judge's model key; OPENROUTER_API_KEY when unset */
  JUDGE_API_KEY?: string;
  OPENROUTER_API_KEY?: string;
  /** the judge model's provider, default `openrouter` */
  JUDGE_PROVIDER?: string;
  /** the model name at JUDGE_PROVIDER; without it, or without a key, no org is judged */
  JUDGE_MODEL?: string;
  /** an OpenAI- or Anthropic-shaped API base in place of JUDGE_PROVIDER's public one: https, or http to a loopback host */
  JUDGE_BASE_URL?: string;
}

export type Role = "owner" | "admin" | "member";

export interface User {
  id: string;
  email: string;
}
