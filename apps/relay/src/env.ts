import type { OAuthHelpers } from "@cloudflare/workers-oauth-provider";
export interface Env {
  SCP_LIMITS?: string;
  DB: D1Database;
  OAUTH_KV: KVNamespace;
  OAUTH_PROVIDER: OAuthHelpers;
  RELAY_ORIGIN: string;
  HUB: DurableObjectNamespace;
  /** the bearer secret of `POST /v1/admin/rollout`; without it that path is not found and every status is `done` */
  ROLLOUT_SECRET?: string;
  CF_VERSION_METADATA?: WorkerVersionMetadata;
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
