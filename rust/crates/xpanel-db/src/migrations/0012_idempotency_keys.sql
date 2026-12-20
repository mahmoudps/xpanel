-- A change an API token sent with an Idempotency-Key, kept for a day so the same change never runs
-- twice. `status` is NULL while the change runs, and stays NULL when a restart cut it off.
CREATE TABLE idempotency_keys (
  token_id TEXT NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
  key TEXT NOT NULL CHECK (length(key) BETWEEN 1 AND 128),
  request_hash TEXT NOT NULL CHECK (length(request_hash) = 64),
  status INTEGER CHECK (status BETWEEN 100 AND 599),
  created_at TEXT NOT NULL,
  PRIMARY KEY (token_id, key)
) STRICT, WITHOUT ROWID;

CREATE INDEX idx_idempotency_keys_created ON idempotency_keys(created_at);
