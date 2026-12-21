-- A moved panel password may be a bcrypt hash (CyberPanel keeps its users' that way) or a yescrypt one
-- (HestiaCP keeps the system user's on a current Debian or Ubuntu) too, which the sign-in checks
-- within its cost bounds. SQLite changes a check only by building the table again: the rows move to a
-- table with the wider check, which then takes the old name.
CREATE TABLE new_moved_password_hashes (
  principal_id TEXT PRIMARY KEY REFERENCES principals(id) ON DELETE CASCADE CHECK (length(principal_id) = 36),
  password_hash TEXT NOT NULL CHECK (
    (length(password_hash) BETWEEN 100 AND 140 AND password_hash GLOB '{SHA512-CRYPT}$6$*') OR
    (length(password_hash) = 71 AND password_hash GLOB '{BLF-CRYPT}$2[aby]$[0-9][0-9]$*') OR
    (length(password_hash) BETWEEN 57 AND 167 AND password_hash GLOB '{CRYPT}$y$*')
  ),
  created_at TEXT NOT NULL
) STRICT;

INSERT INTO new_moved_password_hashes (principal_id, password_hash, created_at)
  SELECT principal_id, password_hash, created_at FROM moved_password_hashes;

DROP TABLE moved_password_hashes;

ALTER TABLE new_moved_password_hashes RENAME TO moved_password_hashes;
