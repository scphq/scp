-- The rolling update in progress, read by GET /v1/rollout and stepped by the rollout script.
CREATE TABLE IF NOT EXISTS rollouts (key TEXT PRIMARY KEY, id TEXT NOT NULL, state TEXT NOT NULL, version TEXT, step INTEGER, steps INTEGER, at INTEGER NOT NULL);
