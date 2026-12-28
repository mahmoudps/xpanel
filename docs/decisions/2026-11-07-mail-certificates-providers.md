# Mail campaigns, outbound holds, provider records and scheduled certificates (2026-11-07)

Everything scheduled here runs from one minute timer inside the API service (`apps/api/src/mail-cert-scheduler.ts`),
like the alert schedule: no daemon, no timer unit, never two ticks at once, one writer admission per tick. A failed
part is retried by the next tick and never stops the others. Scheduled work calls the agent as the built-in root
principal, like the administrative command line.

## AutoSSL

The host-derived nightly hour (01:00 to 05:00 UTC) keeps a fleet from reaching the CA at once. A nightly run queues
domains with no certificate and ACME certificates inside `renewDays`; the same scan looks for new domains each tick,
so a new site waits a minute, not a day. One order is placed per tick, so a large host never loads the single vCPU or
the CA. A CAA refusal (RFC 8659 tree climb) skips the name, and a name that does not resolve is deferred, in both
cases with no order: the CA limits failed validations per host name. A failed order waits 1, 2, 4, then 8 days.
Uploaded certificates stay untouched unless replacement is on and they are expired or within 3 days of expiry.
Run state lives in `extended/tls/autossl-state.json` with 30 days of results; the policy is a `sec` kind.

## Outbound spam protection

Counters come from the mail log, which the agent reads once each minute, not from a policy service in the mail path: a failed or slow counter can never delay or refuse mail, and no socket needs an SELinux rule. The price is
that detection follows the log by up to a minute. Recipients delivered to other servers count, including every BCC.
Holding is `check_sender_access` with `HOLD` in `smtpd_data_restrictions`, which every smtpd service reads and master.cf
does not override, plus a `header_checks` rule on the `Received: by ... from userid N` line pickup(8) adds, so a PHP
`mail()` call is held by account UID, which a sender cannot choose. Mail from another server can carry the same line, so
the rule belongs to a cleanup(8) service of its own, `xpanel-programs`, which `cleanup_service_name` gives to pickup(8)
alone. The tables are a mail policy section, so a hold goes through the tested apply path with its rollback. A release
resets the counters of that sender, or it would hold again at once. Campaign mail is identified by its Message-ID and the
UID of root, and does not count: root chose to send it.

The log is read by the fields journald sets itself, the unit of Postfix's daemons (`postfix.service`, or
`postfix@-.service` where the package runs instances) and Postfix's own user, because a program chooses the identifier
and facility of the lines it writes. The UID of a message stays in the usage record until the message leaves the queue,
so mail that waited for hours still counts for its account; the record keeps 20,000 messages, and while it is full, mail
whose sender it does not know counts for nobody. Each line since the last count is read, one at a time and none is
kept. One run reads for at most 20 seconds or 500,000 lines; the next one goes on at the second where it stopped. After a
stop of the agent, counting begins at most one hour back. The pages that show the mail log read its newest 20,000 lines,
at most 16 MB, and say when older ones were left out.

A release takes the messages out of the hold queue and asks the queue manager to look at the waiting queue, so they leave
at once and not at its next look, up to five minutes later.

## Mail of the accounts' programs

A program that runs as an account (a site's PHP, a scheduled task, an application, the terminal) can gain no privileges,
and Postfix's `sendmail` needs the group of the mail queue, so it cannot run there. `xpanel-sendmail` takes its place: PHP
names it in `sendmail_path` of every pool, and in the other units it is mounted over `/usr/sbin/sendmail`. Both are so only
on a server with Postfix: elsewhere `/usr/sbin/sendmail` can be a small relay client, which needs no group and goes on
working. When root installs or removes Postfix, the agent renders the settings again within a minute. It hands the
message to `xpanel-sendmail.service`, which its socket starts and which ends after 30 idle seconds. The service takes the
caller's UID from the kernel, accepts only hosting accounts, becomes the account and runs the server's `sendmail`, so the
`Received` line and the outbound hold see the same UID as before. Only the options of one message pass (`-t`, `-i`, `-f`,
`-r`, `-F`, `-N`, `-V`, `-B`, `-oi` and recipients); any other ends with exit code 64, `-bs` too, so an application set
to `sendmail -bs` is set to `sendmail -t`. A message above `message_size_limit` ends with 69, as does every message on a
server without a mail server. Two messages of an account and eight in all are delivered at once; 256 of
an account and 1024 in all wait, the accounts take turns, and one that waited 30 seconds ends with 75, "try again". The
message waits in the account's own memory. An update of the Postfix package replaces `/usr/sbin/sendmail`, and the kernel
then drops the mount in units that run: PHP and scheduled tasks are not affected, an application that calls
`/usr/sbin/sendmail` itself needs one restart. A message sent in the very moment of that update can wait up to 30 seconds
and end with "try again".

Mail of an account's program counts against the outgoing limit of the account whose UID sent it and of no mailbox or
domain, because the program can name any sender. The account's hold keeps what its programs give to `sendmail` and what is
sent from its domains. Port 25 of the loopback address takes mail without a login, as applications moved from other panels
expect; such a message has no UID, so it counts, and is held, by the domain of its sender. Releasing or deleting what a
hold keeps finds the messages of programs by the UID in the `Received` line Postfix wrote, and leaves those of an account,
domain or mailbox that another hold still names.

## Mail campaigns

Sending stays in the local MTA over loopback at the rate of each campaign, so Postfix limits, DKIM signing and the
queue apply as to any other mail. The sender must be at a hosted domain. The cursor is an address, not an index:
someone unsubscribing mid-send must not shift who comes next. `Message-ID: <xpm-...>` ties log results back to a campaign
or flow. Bounced and expired addresses join the suppression list.

The unsubscribe link is a signed capability for one address in one group. It lives at `/mail/unsubscribe`, outside
`/api/`, because RFC 8058 one-click is a form POST, and it passes before the panel access allowlist, because a recipient is
not a panel user. GET only shows a button, so a link scanner cannot unsubscribe anyone.

Open and click counters are left out on purpose: they would need a tracking pixel and rewritten links in customer mail.

## Notification templates

A saved template replaces the product text for one event. Account notices follow the audit log, so every path that
performs the action sends the notice, and a first run starts at now, so history is never mailed. A quota warning goes
out once a month per account at 90%. Accounts have no language setting, so notices use the English version until they do.

## Provider records and automatic DNS

Every write to Cloudflare is read back, and a difference is reported as unverified. Automatic DNS never fails a site
creation: its outcome is returned beside the created domain. The address must be public, and a record that points
elsewhere is left alone, because replacing it could take a live site away from another server.

## Web Disk TLS

nginx takes `ssl_protocols` of a listener from its default server, so the saved lists render on the account servers and
on the default server of ports 2078 and 2080. TLS 1.2 is the floor: anything lower is refused as VALIDATION.
