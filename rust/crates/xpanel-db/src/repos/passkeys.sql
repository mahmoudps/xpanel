-- Passkeys (WebAuthn). `credential` holds the public key and its counter; the private key never leaves the user's device.
-- A mailbox's passkey also names the mailbox user and a digest of its password hash at that time: it opens nothing once
-- the password was changed or the mailbox was made anew.
CREATE TABLE IF NOT EXISTS passkeys (
  id TEXT PRIMARY KEY CHECK (length(id) = 36),
  principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE CHECK (length(principal_id) = 36),
  credential_id TEXT NOT NULL UNIQUE CHECK (length(credential_id) BETWEEN 16 AND 1366),
  credential TEXT NOT NULL CHECK (length(credential) <= 16384 AND json_valid(credential)),
  host TEXT NOT NULL CHECK (length(host) BETWEEN 1 AND 253),
  name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
  mailbox TEXT CHECK (mailbox IS NULL OR length(mailbox) BETWEEN 3 AND 254),
  service_user_id TEXT CHECK (service_user_id IS NULL OR length(service_user_id) = 36),
  password_digest TEXT CHECK (password_digest IS NULL OR length(password_digest) = 64),
  created_at TEXT NOT NULL,
  last_used_at TEXT,
  CHECK ((mailbox IS NULL) = (service_user_id IS NULL) AND (mailbox IS NULL) = (password_digest IS NULL))
) STRICT;

CREATE INDEX IF NOT EXISTS passkeys_principal_idx ON passkeys (principal_id);
