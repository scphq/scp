CREATE TABLE judge_settings (account_id TEXT NOT NULL PRIMARY KEY REFERENCES accounts(id), enabled BIGINT NOT NULL, updated_at BIGINT NOT NULL);
CREATE TABLE judge_holds (account_id TEXT NOT NULL REFERENCES accounts(id), id TEXT NOT NULL, from_ep TEXT NOT NULL, client_id TEXT, params TEXT NOT NULL, origin TEXT NOT NULL, verdict TEXT NOT NULL, created_at BIGINT NOT NULL, expires_at BIGINT NOT NULL, state TEXT NOT NULL CHECK(state IN ('held','releasing','released','refused','expired')), reviewed_by TEXT, resolved_at BIGINT, review TEXT, PRIMARY KEY(account_id,id));
CREATE INDEX judge_holds_listed ON judge_holds(account_id,created_at);
CREATE INDEX judge_holds_client ON judge_holds(account_id,from_ep,client_id);
CREATE INDEX judge_holds_review ON judge_holds(account_id) WHERE review IS NOT NULL;
CREATE TABLE judge_sent (account_id TEXT NOT NULL REFERENCES accounts(id), from_ep TEXT NOT NULL, client_id TEXT NOT NULL, fingerprint TEXT NOT NULL, result TEXT NOT NULL, created_at BIGINT NOT NULL, PRIMARY KEY(account_id,from_ep,client_id));
CREATE TABLE hub_credentials (account_id TEXT NOT NULL REFERENCES accounts(id), credential_id TEXT NOT NULL, at BIGINT NOT NULL, PRIMARY KEY(account_id,credential_id));
