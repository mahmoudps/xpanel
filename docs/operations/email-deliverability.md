# Checking email delivery settings in xPanel

Open **Email → Deliverability** at `/email/deliverability`. The first tab, **DNS checks**, is described here; **Mail protection** and **Reports** are described in [mail tools](mail-tools.md). Start with **Check domain** for one domain, select rows and choose **Check selected**, or choose **Check all domains**. The last option includes all hosted domains on the account, even when a filter is active. Opening the page loads the account inventory and any accessible DNS zones. Public DNS checks start only when requested.

## Reading the results

Use **Filter by result** to review failures and warnings first, then incomplete checks and unchecked domains. The result filter survives a reload. Live results stay in the current page and include the server's check time for each domain. They clear when the relevant saved zone revision changes. A new check clears the old results for its targets. If a batch fails, inspect the incomplete and unchecked rows before retrying.

Each row shows the five checks and the highest-priority recommendation. **Details** separates the public observations from the saved TXT records. A check passes only with an explicit positive result. Missing, ambiguous or unavailable measurements never count as a pass. These DNS checks do not measure SMTP TLS, sender reputation or delivery to a recipient's inbox.

| Check | What the agent compares | What to review |
| --- | --- | --- |
| SPF | Published policy and configured sending addresses | Missing or duplicate records, unauthorized senders and inconclusive lookups |
| DKIM | The public key at the signing selector and the host's public key | Missing or different keys. Ask the host to check unavailable signing material |
| DMARC | The published record count and policy value | Missing, duplicate or invalid records. Review reports before changing a monitoring policy |
| PTR | Reverse DNS, forward resolution and the sending server's HELO name | Ask the IP provider or host to verify the address and name mappings |
| MX | Mail exchangers and the local host or addresses | Confirm the intended inbound provider. An external destination can be intentional |

## Reviewing DNS changes

**Review DNS changes** appears for supported failures when the account can read DNS zones. It requires a usable DKIM check and a missing or mismatched DKIM key, or a missing SPF or DMARC record that the local zone also lacks. For a domain covered by a parent zone, review that zone in the editor. Its records are matched by the actual owner name. The account page never follows the agent's server administration links.

The confirmation lists the exact domains eligible for the operation. Read the list before choosing **Apply DNS changes**. The batch replaces the TXT record for the server's DKIM selector. It adds SPF with the primary IPv4 address and a DMARC policy of `p=quarantine` only where those records are missing. Review all sending services before enforcing this policy. The operation can create a local zone. It leaves existing SPF and DMARC policies, MX, PTR and external DNS providers unchanged.

If a response is incomplete or the connection is interrupted, inspect the saved records before attempting another change. A confirmed save still needs a fresh public DNS check after propagation. Use **Open zone editor** to review local records. If another provider hosts your authoritative DNS, update the records in that provider’s control panel.

## Contract and offline checks

The page reads `GET /api/account/mailx/deliverability` and `GET /api/dns/zones`. Read-only inspections use `POST /api/account/mailx/deliverability` in sequential groups bounded by the server's `maxCheck`. Every request lists its target domains. Only an explicit confirmation calls `POST /api/dns/email-auth/batch`, limited to 500 domains. The server verifies ownership and feature access for each change. The UI requires `nativeApplied` and matching `provisioned` entries for all requested domains before reporting a save.

Run `pnpm --filter @xpanel/ui test src/__tests__/email-deliverability.test.ts` for result classification, zone matching and repair eligibility. Run `node apps/ui/scripts/test-email-deliverability.mjs` for an isolated Chromium exercise with intercepted requests. It covers English and Arabic, both color themes, 320, 390 and 1280 pixel widths, axe checks, selection, partial results, cancellation, confirmation and denied DNS access. These tests use synthetic records and do not query or change live DNS.
