# Alerting — design

xPanel turns what the server already detects into alerts: security events (sign-ins, lockouts, malware, bans) and
monitoring conditions (health checks, quotas, certificates, backups, failed configuration). An alert has a state the
operator can act on, and it reaches the people responsible for it, inside their permission boundary, by email,
browser notification, ntfy, Telegram, SMS, Slack, Discord or a signed webhook.

This document records what exists, what mature tools do, and the design that replaces the server-only alert rules and
notification channels with one pipeline.

## 1. What the panel already detects

| Source | Where it is recorded | How the pipeline reads it |
|---|---|---|
| Health checks: load, memory, swap, disk space and inodes, failed services, configuration drift, certificates of the server, reboot required, account bandwidth | `xpanel-agent/src/server_health.rs`, computed on demand | Evaluated every 5 minutes, as before |
| SSH sign-ins | `journalctl` of the SSH unit, read after a saved cursor (`ssh_login_alarm.rs`), while the SSH page's login alarm is on | Every minute, each accepted sign-in is one event |
| Failed panel sign-ins (xPanel, xWHM, xMail) | SQLite `login_attempts` (`success = 0`) | Count in the last 15 minutes, grouped by address |
| Lockouts | SQLite `lockouts` (`created_at` is the start of the lock) | New rows after a saved time |
| Audit actions: two-factor sign-in turned off, configuration apply failed or rolled back, upgrade hand-off failed | SQLite `audit_log` (append-only, by id) | Rows after a saved id |
| Background jobs that failed | SQLite `jobs` (`status = failed`) | Jobs finished after a saved time, grouped by kind |
| SSH address bans | `server/security-tools/ssh-autoban-bans.json` | Bans whose `since` is after a saved time |
| Malware scans (ClamAV) | `jobs` of kind `security.antivirus.scan[:<accountId>]`, findings in the job log | Scans finished after a saved time with an infected result |
| Backups | `/var/lib/xpanel/backup-runs.json` (`failed`, `partial`) | Runs finished after a saved time |
| Panel release updates | `/var/lib/xpanel/updater.json` (`available`) | Condition: an update is available |
| Account disk quota | `repquota` per filesystem, limit from the plan (`account_health.rs`) | Condition per account, every 5 minutes |
| Account bandwidth limit | `StoredAccount.bandwidth_limited_month` | Condition per account: sites show the limit page |
| Account certificates | `state/<scope>/certificates/*.json` (`not_after`, `last_error`) | Condition per account: expiring or failing renewal |
| Block lists and domain registrations | `/var/lib/xpanel/svc/reputation.json` (`reputation.rs`, every night) | Condition of the server: a sending address is listed. Condition per account: a registration ends soon |

Not used yet, because nothing records them in a form a reader can trust: the ModSecurity audit log (written, never
parsed), per-site log security analysis (on demand only), OS package updates (simulated on demand) and AutoSSL runs
per account (only the last full run is kept).

What already sends messages, reused here:

- Local mail through the MTA: `schedulers::send_alert` (`/usr/sbin/sendmail`), sender `xpanel@<hostname>`.
- HTTPS through `curl` with a fixed argv, the URL, headers and body on standard input (secrets never in the process
  list), every resolved address checked public and pinned (`alerts::https_request`).
- The webhook signature `t=<unix>,v1=<hex HMAC-SHA256 of "<unix>.<body>">` and the `whsec_` key format.
- Retries on the backoff schedule `0, 30 s, 2 min, 5 min, 15 min, 30 min`, then given up.
- Messages in the panel's default language through the backend catalog.
- Live events: the agent's `emit_event` reaches the API hub; account-scoped events reach root, the owning reseller and
  the account; the UI refetches on the event type.

## 2. What mature tools do

Prometheus Alertmanager, Grafana alerting, PagerDuty, Opsgenie, Zabbix, cPanel's Contact Manager and Plesk
notifications share one shape:

- **Rules with severity.** A rule turns a measured condition or an event into an alert. Severities are few (info,
  warning, critical) and drive routing; the measured value and threshold travel with the alert.
- **Deduplication and grouping.** A stable fingerprint (rule, scope, subject) keeps one alert per problem; repeats
  increase its count and add affected items instead of opening new alerts. Alertmanager groups by labels and waits a
  short interval before the first notice.
- **Flap protection.** A condition must stay clear for a while before it resolves (Alertmanager `resolve_timeout`,
  Zabbix recovery expressions); an alert that returns soon after it resolved reopens instead of starting a new one,
  and its notices are limited.
- **Lifecycle.** Firing, acknowledged (someone owns it; escalation stops), resolved (automatically when the condition
  clears, by hand for events).
- **Routing.** Each recipient chooses channels and the severities and categories each one receives (Grafana
  notification policies, cPanel importance levels per channel). Multi-tenant panels route an account's alerts to its
  owner and its reseller, never to another tenant.
- **Rate limits and digests.** Per-channel caps prevent storms; what is held is summarized in one message.
- **Quiet hours.** Non-critical notices wait until the window ends and arrive as one summary; critical ones may pass.
- **Escalation.** A critical alert not acknowledged in N minutes also goes to escalation channels (PagerDuty
  escalation policies, often SMS).
- **Test send and delivery log.** Every channel has a test; the log records each attempt with its real result, retries
  with backoff, and never reports success on an unknown outcome.

## 3. Design

### 3.1 Rules

One catalog in code (`xpanel_state::monitoring_alerts::RULES`). Each rule has an id, a category (`security` or
`monitoring`), a kind, a scope, a default severity and, where it measures, a threshold with documented bounds.

- **Condition** rules fire while the condition holds and resolve when it has been clear for two evaluations (10
  minutes). An unverified reading changes nothing: it neither fires nor resolves.
- **Event** rules fire on an occurrence. Repeats inside the rule's window join the open alert. An event alert closes
  itself, without a notice, when its window passes without a new occurrence.
- **Server** rules make server alerts; **account** rules make one alert per account.

Root saves which rules run and their thresholds (`server/alerting/rules.json`). The SSH sign-in rule follows the SSH
page's login alarm, which also decides whether the journal is read.

### 3.2 Alerts

Fingerprint `rule | scope | subject`. Health and quota rules group every affected item of one scope into one alert
(subject empty, items in `matches`); SSH sign-ins use the user and address as subject, so a new address is a new
alert. An alert holds its severity (it can rise), value, threshold, matches, evidence, occurrence count, first and
last seen times and its state:

- `firing` → `acknowledged` (by a person; stops escalation and repeats) → `resolved` (`auto` or a person).
- A resolved alert that fires again within 30 minutes reopens; its reopen notice is sent at most once an hour.

The agent keeps every open alert and the last 300 resolved ones, up to 30 days, in `server/alerting/alerts.json`.

### 3.3 Who receives what

| Alert | Inbox | Notified |
|---|---|---|
| Server alert | root | root's channels |
| Account alert | root, the reseller that owns the account, the account owner | the account owner's channels; the reseller's and root's channels that opt in to account alerts |

The agent decides the owner of a request from the authenticated caller, never from the request body. Each owner
(server, reseller, account) has its own policy and channels under its own state folder.

**Policy** (`<scope>/alerting/policy.json`): quiet hours (UTC start and end, critical passes or waits), escalation
delay in minutes, and the rules the owner does not want to hear about.

**Channels** (`<scope>/alerting/channels.json`, at most 10): type, name, enabled, minimum severity, categories,
whether it is an escalation channel, for root and resellers whether it also receives account alerts, and the
type's settings. Secrets live in `<scope>/alerting/secrets.json`, mode 0600, owned by root, written and read only by
the agent; the API never receives a secret back.

### 3.4 Channels

| Type | Settings | Secret | Request |
|---|---|---|---|
| Email | up to 10 addresses | — | local MTA, one message per address, plain text |
| Telegram | chat id | bot token | `POST https://api.telegram.org/bot<token>/sendMessage` |
| SMS, Twilio | account SID, sender, up to 5 numbers (E.164) | auth token | `POST https://api.twilio.com/2010-04-01/Accounts/<sid>/Messages.json`, form body, Basic auth |
| SMS, HTTP gateway | https URL, up to 5 numbers | bearer token | `POST <url>`, JSON `{ "to", "text" }` |
| Webhook | https URL on a public host | signing key, made by the server, shown once | `POST <url>`, JSON, `X-Xpanel-Signature` |
| Slack | — | incoming-webhook URL (`https://hooks.slack.com/services/…`) | `POST <url>`, JSON `{ "text" }`, `&`, `<`, `>` escaped |
| Discord | — | channel webhook URL (`https://discord.com/api/webhooks/…`) | `POST <url>`, JSON `{ "content" }`, mentions off |
| ntfy | https server (`https://ntfy.sh` unless changed), topic | access token, only for a protected topic | `POST <server>/`, JSON `{ topic, title, message, priority, tags, click }`, bearer token when set |
| Browser | up to 10 browsers: name, who added it and when | each browser's push address and keys | `POST` to the browser's push service, body encrypted for that browser, signed with the server's key |

An ntfy message carries the severity as its priority and tag (critical 5, warning 4, information and resolved 3) and
opens the Alerts page when tapped.

**Browser notifications** follow the Web Push standards: the message is encrypted for one browser (RFC 8291, one
`aes128gcm` record of RFC 8188) and signed with the server's own key (VAPID, RFC 8292), so the push service of the
browser's maker carries it without reading it. The server makes its key pair on the first use and keeps it in
`server/alerting/push-key.json` (root, `0600`); only the public half leaves the server. An unreadable key file is an
error, never replaced, because a new key ends every subscription. A browser is added by the person who sits at it, after
the browser asked for permission; its address must be HTTPS on a public host, as a webhook's. When the push service
answers 404 or 410 the subscription is over: that browser leaves the channel and the log says `browser_gone`.
`/alert-worker.js`, served by the panel, shows the notification and opens the Alerts page on a click. It answers no
request of a page and keeps nothing.

A channel without its secret, or a browser channel without a browser, is saved and shown as **not configured**; nothing
is sent to it and the log says so. Every channel has **Send test**, which reports the real outcome. Slack and Discord
addresses are secrets: the API never returns them, only whether one is set.

A saved secret belongs to its field and its receiver: the Twilio account SID, or the host and port of a gateway, webhook
or ntfy server URL. An update that changes either (another SMS provider, account or host) drops the saved secret unless
it sends a new one, so a token never reaches a receiver it was not given for; the form then asks for the new one. A
webhook moved to another host gets a new signing key, shown once.

### 3.5 Delivery

- Notices: `fired`, `worsened` (severity rose), `reopened`, `escalated`, `resolved` (condition rules), `digest`,
  `test`.
- Each notice goes to every matching channel of every recipient. The outbox retries on the backoff schedule.
- **Rate limit:** at most 20 messages an hour per channel (5 for SMS), one for each recipient; the rest are held and sent as one digest when the
  hour allows.
- **Quiet hours:** non-critical notices are held and sent as one digest when the window ends.
- **Log results:** `sent` (the provider answered 2xx, or the local MTA accepted the message), `failed` (will retry),
  `gave_up`, `held` (quiet hours or rate limit), `not_configured`. A timeout or a refused connection is a failure,
  never `sent`. `sent` does not prove that a person read the message.
- **Permanent refusals:** an answer of 400, 401, 403, 404, 410 or 422, or an address the local mail server will not
  take, gives up at once; 429, 5xx and network failures retry on the backoff schedule.
- **The provider's words:** a refusal keeps the provider's own error text (Telegram's `description`, Twilio's and
  Discord's `message`, Slack's plain answer) on one line of at most 200 characters, with the channel's secret masked;
  an HTML page keeps nothing. Each mail recipient has its own result; a refusal by the local mail server is
  `mail_refused`.
- The log keeps the last 500 entries; each owner sees only its own.

### 3.6 Pipeline and budget

One agent scheduler every 60 seconds: event sources each run, condition sources every 5 minutes, then merge, route
and take the due deliveries under one lock, then one live event per changed scope (`alert.changed`). The sends run
without the lock, 5 at a time, and their results are recorded under it again, so a slow provider never holds up a
route or the next pass. A taken delivery stays in the outbox, out of other passes for 5 minutes, until its result is
recorded, so a crash while sending retries it instead of losing it. Send test works the same way, all recipients at
once. Reads are indexed SQLite queries after a saved cursor, small files and one `repquota` per filesystem. At most 20
sends a minute. Files are rewritten only when something changed. Evaluate now and Send test wait up to 180 seconds
for the providers.

### 3.7 Interface, API and CLI

- xWHM **Alerts** (`/whm/monitoring/alerts`, root and resellers): Inbox, Rules, Channels, Delivery log, Quiet hours.
  Resellers see their accounts' alerts and choose which rules notify them.
- xPanel **Alerts** for the account owner: the same five tabs for the account.
- The xWHM Notifications page keeps the message templates; its channels move to Alerts.
- API: `/api/alerting/…` on xWHM (root and resellers; saving rules and Evaluate now are root only) and
  `/api/account/alerting/…` on xPanel. Every change is audited without secrets, also when the host refused it or its
  outcome is unknown. A browser is added with `POST …/channels/{id}/browsers` and removed with `DELETE
  …/browsers/{browser}`; `GET …/push-key` answers the server's public key.
- CLI: `xwhmapi alert list`, `alert acknowledge <id>`, `alert resolve <id>`, `alert evaluate`, `alert-rule list`,
  `alert-rule save`, `alert-channel list`, `alert-channel create`, `alert-channel update <id>`, `alert-channel delete
  <id>`, `alert-channel test <id>`, `alert-browser remove <browser>`, `alert-policy show`, `alert-policy save`,
  `alert-delivery list`; `xuapi` has the same commands for the account except `alert evaluate` and `alert-rule save`.
  Each command prints the API answer as one JSON document.

## 4. Replaced

The root-only rules and channels (`server/monitoring/alerts*.json`, `server/panel/notifications.json`, the single
webhook key) and their pages and routes are replaced by this pipeline; nothing reads them any more. Saved channels
are not carried over: an operator adds them again under Alerts.
