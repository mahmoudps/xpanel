-- A team member shares the owner's principal. A mailbox principal may outlive its service user.
-- Preserve the actual issuer separately, and bind domain restrictions to account and domain ids.
ALTER TABLE api_tokens ADD COLUMN subject TEXT NOT NULL DEFAULT '{"kind":"principal"}'
  CHECK (json_valid(subject) AND json_type(subject) = 'object'
         AND json_extract(subject, '$.kind') IN ('principal', 'team', 'mailbox'));
ALTER TABLE api_tokens ADD COLUMN domains TEXT NOT NULL DEFAULT '[]'
  CHECK (json_valid(domains) AND json_type(domains) = 'array');
