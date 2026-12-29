# Independent application entrypoints

The application starts one unprivileged process with one shared SQLite handle,
state store and privileged-agent client. Each immutable application profile has
its own private HTTP listener and independent HTTPS ingress. The public listener
ports are xPanel `2083`, xWHM `2087` and xMail `2096`.

| Profile | HTTPS origin example | Private listener | Interactive role |
| --- | --- | --- | --- |
| xPanel | `https://panel.example.test:2083` | `127.0.0.1:12083` | Account user |
| xWHM | `https://panel.example.test:2087` | `127.0.0.1:12087` | Root or reseller |
| xMail | `https://panel.example.test:2096` | `127.0.0.1:12096` | Mailbox service user |

xMail accepts only the mailbox address and credential through the native mail
login path; owner, reseller and root credentials are refused there. Its sealed
mailbox session is bound to the current service user, account, enabled mail
capabilities and mailbox identity. This source contract does not qualify live
SMTP/IMAP delivery or an installed mail service.

The three panels are separate products. Each listener renders only its own
origin, with no redirect or switcher to another panel; its two plain links to one
are in `docs/ARCHITECTURE.md`. The only crossings
are the one-time handoffs from xWHM to xPanel ("Log in to xPanel") and from
xPanel to xMail ("Open webmail"): the issuing panel returns the configured
target `/login/handoff` action, and the browser posts the single-use secret to
it in a form body, never a URL. The ingress must pass `POST /login/handoff` and
the browser's `Origin` header unchanged to xPanel and xMail; the target listener
refuses any Origin other than the configured issuing panel. Do not add a
`Referrer-Policy` of `no-referrer` or `same-origin` to the xWHM and xPanel
pages: browsers then send `Origin: null` on the cross-origin handoff POST, and
every handoff is refused.

Every document and asset also carries `Permissions-Policy` (camera, geolocation,
microphone, payment and USB off), `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Resource-Policy: same-origin`. The panel opens other origins only
in new tabs it keeps no handle to, so the opener policy breaks none of them.
`form-action` names, besides the page's own address, only the hosts its forms go to, on any port:
the management name for the phpMyAdmin and phpPgAdmin sign-on, and the names of the panels a
handoff leads to. xMail's pages post to themselves alone.

## Required configuration

`xpanel-ctl tls apply`, and every release that is installed, writes the three origins into
`/etc/xpanel/api.env` and leaves its other lines alone:

```dotenv
XPANEL_HOST=127.0.0.1
XPANEL_PANEL_PORT=12083
XPANEL_WHM_PORT=12087
XPANEL_MAIL_PORT=12096
XPANEL_PANEL_PUBLIC_ORIGIN=https://panel.example.test:2083
XPANEL_WHM_PUBLIC_ORIGIN=https://panel.example.test:2087
XPANEL_MAIL_PUBLIC_ORIGIN=https://panel.example.test:2096
XPANEL_SERVER_SECRET_FILE=/etc/xpanel/server.secret
XPANEL_INGRESS_SECRET_FILE=/etc/xpanel/ingress.secret
```

The three panels share the management name, each on its own port, as an administrator
of another control panel expects. A panel can have a name of its own instead (xWHM,
**Panel address**, or `management-access.json`). Origins must be canonical HTTPS
origins, including the port, without credentials, paths, queries, fragments or
trailing slashes, and no two may be equal. A panel's own name belongs under the same
registrable domain: after the cross-host handoff POST, browsers send
`SameSite=Strict` cookies on the redirect only when both hosts are the same site.

Browsers send the cookies of one host to all of its ports. Each panel therefore has
its own `__Host-` cookie names, a stored session belongs to one panel and is refused
at the others, and a change needs the exact `Origin`, port included, and its own CSRF
value. Scripts of one port cannot read the pages of another. Only xPanel's own
services may answer under the management name; no account can take it.

Startup validates the entire
configuration before opening the database. It fails closed when an origin is
missing, two origins are equal, a port collides, the bind is not
explicit loopback, or a production backend does not use its fixed reserved
port. A failure after a listener binds
closes all opened listeners, subscriptions and database resources. It never
falls back to a shared login server.

The installer provisions `ingress.secret` with the same protected credential
contract as the server secret: root-owned, group `xpanel`, mode `0640`, under
root-owned `/etc/xpanel`. Existing credentials are preserved. No secret value belongs
in a source file, environment example, command argument, report or build log.

## TLS ingress

`xpanel-ctl tls` writes the site, `/etc/nginx/conf.d/xpanel-management.conf`
(`render_management_nginx` in `rust/crates/xpanel-lifecycle/src/tls.rs`). Do not
write one by hand beside it. It serves the static SPA bundle from
`/opt/xpanel/current/apps/ui/dist` (`/` and `/assets/`, `/fonts/`) gated by
`auth_request /_xpanel_gate` (`/api/internal/ingress-gate`). Each listener falls
back to its own shell (`index.html`, `xwhm.html`, `xmail.html`: the same page with
the panel's title and colours); a path with a dot names a file, so a missing one
is a 404 and `/robots.txt` refuses indexing. It proxies
`/api/*` (including WebSocket upgrades on `/api/ws` and `/api/terminal/ws`),
`/branding/*`, `/login/handoff`, `/login/temporary/*`, `/share/*`, `/hook/*`,
`/nic/update`, and `/mail/unsubscribe` to `xpanel-api`.

### Which address leads where

| Address | Answer |
| --- | --- |
| `https://NAME:2083`, `:2087`, `:2096` | The panel |
| Any other name of the server, or its address, on these ports | 307 to the same path at `NAME`. The name of a hosted site is answered with that site's own certificate (`conf.d/xpanel-panel-names.conf`, written by the agent), so the browser does not warn; a name no certificate covers gets the panel's, and a warning |
| `http://` on these ports | 307 to `https://` |
| `https://NAME`, `https://whm.NAME`, `https://mail.NAME` | 307 to xPanel, xWHM and xMail |
| `https://NAME/cpanel`, `/xpanel`, `/whm`, `/webmail` | 307 to the panel |
| Any other name on the port of a panel that has a name of its own | 403; the page does not tell the name |

A browser checks the certificate before it hears the 307. An address the certificate
does not cover, such as the bare IP address, therefore shows the browser's own
warning first. The certificate always holds `NAME`; `whm.NAME` and `mail.NAME` join it
when they point to this server, and leave it only when they still do not 20 days
before it ends.

### Pages of the panel's own services

Every answer that nginx gives itself on these ports, and on the Web Disk and calendar
ports, has a page of the panel: 400, 401, 403, 404, 405, 413, 414, 421, 429 and 500 to
504, in English and Arabic by the browser's language. They are plain files in
`apps/ui/public/_pages`, made by `rust/crates/xpanel-os/src/pages.rs`
(`XPANEL_WRITE_PAGES=1 cargo test -p xpanel-os --lib pages`), load nothing else and
work while the panel is closed; 502 and 503 ask again every 10 seconds. JSON answers of
the API and pages of the customers' sites are not touched.

Render-only installer tests, loopback HTTP tests and synthetic browser UI tests
are limited evidence. Public TLS, the live firewall and installed service
lifecycle require their own target-host evidence. These entrypoints do not
change the project's prelaunch readiness decision.

## Management TLS lifecycle

`/opt/xpanel/bin/xpanel-ctl tls` (`rust/crates/xpanel-lifecycle/src/tls.rs`) provides a separate, guarded management-ingress lifecycle. First inspect a plan:

```sh
/opt/xpanel/bin/xpanel-ctl tls plan \
  --management-hostname=panel.example.test \
  --management-address=192.0.2.10 \
  --accept-acme-terms
```

These are documentation values. Review the actual names, address,
network reachability and certificate authority terms before running effects.
Repeat `--management-address` for additional reviewed addresses. `plan` reports
configuration and origins without provisioning them. `apply` accepts the same
arguments; `renew` and `verify` load the protected configuration and accept no
additional options (`access reset` restores default ports and host names). All effect and verification phases require Linux root and trusted files
with zero Node.js dependencies.

Configuration is `/etc/xpanel/management-tls.json`; lifecycle state is
`/var/lib/xpanel-management-tls`, and the dedicated ACME scope is
`/etc/xpanel/management-acme`. The managed ingress and protected secret include
are `/etc/nginx/conf.d/xpanel-management.conf` and
`/etc/nginx/xpanel-management/ingress-secret.conf`.

`apply` can contact the CA, write owned configuration, start or reload nginx,
and enable `xpanel-management-tls.timer`. It still reports application bootstrap
pending: it does not provision an application identity or establish tenant readiness.
`verify` observes the configured ingress; authenticated application behavior,
real firewall policy and native hosting services require separate acceptance.

Treat `active-command.json` and `active-transition.json` in the lifecycle state
directory as durable uncertainty barriers. They can indicate a child or
configuration transition whose effects have not been resolved. Preserve the
files and inspect the corresponding process, owned configuration and recovery
evidence. Removing a barrier, killing a timer, or retrying a command does not
prove quiescence. `xpanel-ctl tls` refuses another transition while these barriers exist.
