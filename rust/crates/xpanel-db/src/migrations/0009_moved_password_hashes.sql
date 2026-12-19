-- A panel password kept from the hosting panel an account moved from: its SHA-512-crypt hash is
-- checked only when the argon2id one does not match, and the first login that matches it stores
-- the password as argon2id and removes this row. Any password set here removes it too.
CREATE TABLE moved_password_hashes (
  principal_id TEXT PRIMARY KEY REFERENCES principals(id) ON DELETE CASCADE CHECK (length(principal_id) = 36),
  password_hash TEXT NOT NULL CHECK (
    length(password_hash) BETWEEN 100 AND 140 AND
    password_hash GLOB '{SHA512-CRYPT}$6$*'
  ),
  created_at TEXT NOT NULL
) STRICT;
