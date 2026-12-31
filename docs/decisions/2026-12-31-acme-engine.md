# One ACME engine instead of certbot

Date: 2026-12-31. Scope: every certificate xPanel orders, those of the sites and the one of the panel.

## Decision

xPanel orders its certificates itself, with the crate `xpanel-acme` on top of `instant-acme` 0.8.6 (Apache-2.0). Certbot leaves the code, the installer and the documentation; no second engine stays beside it. The supported systems carry certbot 1.22 to 5.5, and wildcards, IP addresses and certificate profiles need a different version, a plugin or a workaround on each. One engine behaves the same on all of them.

`instant-acme` was chosen after reading its source: it has `Identifier::Ip`, `NewOrder::profile` and the DNS-01 value. It brings no HTTP stack of its own here (`default-features = false`): requests go through the system's `curl`, which the agent already uses for every other call.

## Where certbot was used

| Place | What it did | Now |
|---|---|---|
| `xpanel-agent/src/autossl.rs` | Orders of sites over HTTP-01, store `/etc/xpanel/certbot` | `xpanel-acme`, account in `/etc/xpanel/acme/sites` |
| `xpanel-lifecycle/src/tls.rs` | Order and renewal of the panel's certificate, store `/etc/xpanel/management-acme`, key kept with `--reuse-key` | `xpanel-acme`, account and pair in `/etc/xpanel/acme/panel`, the key kept by the lifecycle itself |
| `xpanel-os/src/profiles.rs`, `scripts/install.sh` | The package on every system | Gone; the package stays on servers that have it |
| `xpanel-agent/src/host_info.rs` | Probe for a certbot program | The probe checks the challenge folder only |
| Documentation and test fixtures | Named certbot and its folders | Rewritten |

The name `certbot` stays in three lists on purpose: account names nobody may take (`xpanel-core`, `xpanel-state`, `xpanel-os`), and the folders an in-place conversion cleans up. `xpanel-acme` and the two callers still read certbot's folders, to take over its account.

## Behaviour

- **HTTP-01** for the names of a site and of the panel, through the challenge folders nginx already serves.
- **DNS-01** for wildcards. The TXT record goes into the zone this server hosts, or into the zone of a connected Cloudflare account. The authority is asked only after every authoritative name server answers with the record, 2 minutes at most. The record is written down before it is placed (`server/security-tools/acme-records.json`), removed after the order however it ends, and removed by the hourly ticker when the agent stopped in between. A zone anywhere else is refused before the authority is asked, and the refusal names its name servers.
- **Names of a wildcard order** are exactly `example.com` and `*.example.com`: Let's Encrypt refuses `www.example.com` beside the wildcard that covers it.
- **An IPv4 address** as the panel's name gets a certificate with the profile `shortlived`. An IPv6 address as the only name is refused; it serves beside a name or an IPv4 address as before.
- **Renewal** in the last third of a certificate's life, or the last half when the whole life is 10 days or less. The panel's timer runs twice a day.
- **A failed order never removes a working certificate.** Files of a certificate are replaced only after a complete, readable chain for the right key came back. When the panel moves to another name or address, a refused order puts every file back.
- **No service** runs for any of it.

## Existing servers

- The certificates in place stay where they are and serve until their renewal.
- The account at Let's Encrypt stays. Certbot signed with an RSA key, so the first order passes the account to a new ECDSA key with the key change of RFC 8555 (7.3.5), signed by both. Then certbot's folder `accounts` becomes `accounts-taken-over`. When the authority no longer knows the account, a new one is registered.
- The panel keeps its private key, which linked DNS cluster members pin.

## Rollback to 0.1.284

A rollback needs no step for certificates, and no saved field stops it:

- **Sites.** The certificates lie in `/etc/xpanel/ssl/<id>/`, which both releases read, and 0.1.284 knows the challenge type `dns-01` in the record. It renews with certbot, whose package is still installed. Its account folder is gone by name, so certbot registers a new account by itself.
- **Wildcards.** A wildcard certificate serves until its end. In its renewal window 0.1.284 orders the domain's own names (`example.com`, `www`, `mail`) instead, so subdomains without a certificate of their own lose HTTPS then, not at the rollback.
- **The panel.** nginx names a folder in `/etc/xpanel/management-certificates/`, which both releases keep, and certbot's own store still holds its lineage with the same key.
- **A panel on an IP address** is the one exception. Its certificate serves until its end, six days at most, and 0.1.284 neither renews it nor accepts an address as the name. Move the panel to a name before the rollback, or within those days with `xpanel-ctl tls apply`.

A server installed first with this release has no older release to return to, so it never needs the package.
