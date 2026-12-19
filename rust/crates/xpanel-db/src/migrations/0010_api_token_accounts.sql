-- An API token of root or a reseller may be limited to named accounts (their ids); empty means
-- the issuer's whole reach.
ALTER TABLE api_tokens ADD COLUMN accounts TEXT NOT NULL DEFAULT '[]'
  CHECK (json_valid(accounts) AND json_type(accounts) = 'array');
