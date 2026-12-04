CREATE INDEX machines_token ON machines(token_id);
CREATE INDEX credentials_revoked ON credentials(id) WHERE revoked_at IS NOT NULL;
