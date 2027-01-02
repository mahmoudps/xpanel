# Mail tools: protection, reports, devices, sharing and import

Every setting here is off until it is chosen. The panel adds no program that is always running for any of them: the
agent keeps the policies of other domains, reports are read by the nightly run, the two small programs beside Postfix
are started by their sockets and end when they are idle, and an import is a job.

## Encrypted mail to a domain (MTA-STS)

**Email → Deliverability → Mail protection → Settings**, or `xuapi mail-tls test|check|enforce|disable domain=…`.

- **Testing** publishes the policy; mail still arrives over any connection, and the reports show what would have failed.
- **Enforced** asks other servers to keep mail that cannot reach the domain over a valid certificate. It is offered
  after testing and saved only when the check passes: the DNS record, the policy file, its certificate, and the name and
  the certificate of every mail server. For a zone held elsewhere, other mail servers are saved in testing first.
- **Off** publishes the mode `none` until the time others were told to remember has passed. The file goes after that.
- nginx serves the file at `https://mta-sts.<domain>/.well-known/mta-sts.txt`; automatic certificates ask for that name
  while the policy is published. In a zone held here the records are written with it; for a zone held elsewhere the
  page shows them and the mail servers are typed in.
- The alert rule `mail-tls-policy` names a domain whose published policy no longer matches its mail servers.

## Reports

**Reports** in the same settings, or `xuapi mail-reports enable|disable|show|read domain=…`. Other servers send DMARC and
TLS reports to a hidden address of the domain; the nightly run or **Read new reports** reads and removes them. Kept for
90 days: for each day and sender the number of messages, whether SPF or DKIM proved them, and what the receiver did.

Anybody can send a report, so a number is what somebody claims. A message over 10 MB, more than 8 MB unpacked (1 MB for a TLS report), more
than one file in an archive, a document type declaration and more than 100,000 rows are refused.
A message the mail server cannot hand over stays in the mailbox, and the others are read.

## Message footer

**Message footer** in the same settings, or `xuapi mail-footer set|disable domain=…`. The text goes under every message
sent from this server in the name of the domain, before it is signed with DKIM. HTML messages get it as HTML, with the
direction of its own text. These messages stay as they are: signed or encrypted ones (S/MIME and PGP), delivery and
other reports, calendar invitations, a message that is a single file, and one whose text cannot be decoded. When the
footer program fails or holds more than 64 MB of messages at once, the message is sent without a footer.

## Device passwords

**Webmail → Security → Device passwords**, **Email accounts → … → Device passwords**, or
`xuapi mailbox create-device-password|list-device-passwords|delete-device-password|set-sign-in`. One password for each device, at
most 25, shown once. It opens IMAP, POP3, SMTP, calendars and contacts, never webmail or the panel. Removing one ends the
open connections of the mailbox at once. **Only device passwords for mail programs** keeps the mailbox password for
webmail, where two-step sign-in protects it. A new mailbox password removes all device passwords and ends what is open.

## Shared mailboxes and folders

**Email accounts → … → Mailbox sharing**, or `xuapi mailbox share|unshare|list-shares`. A mailbox shares itself or one
folder with another mailbox of the same account, to read or also to change, and may let it send from its address.
Colleagues find it as `Shared.<name>` in webmail and in mail programs, with no second password. Read marks are common.
Folders cannot be removed by a guest. Messages a guest puts there use the owner's space, and the owner's limit does not
stop the guest.

## Mail from another server

**Import mail** in webmail's folders and in **Email accounts → …**, or `xuapi mailbox check-import|import|show-import|stop-import`.
The panel signs in over IMAP with a verified certificate, shows the folders, then copies them as a job. A second run
brings only what is new, and mail deleted here does not come back. Nothing changes on the other server. The password is
used for the run only: it is in no argument, log, job or state file. Addresses that are not public are refused. An
account has one import at a time and the server four; one that brings nothing for an hour ends and can be run again.

## Google Workspace and Microsoft 365

**Zone editor → Mail provider**, or `xuapi dns-zone compare-mail-provider|use-mail-provider`. The comparison lists each
record as added, replaced or unchanged before anything is saved; other records stay, and an SPF record keeps its other
senders. This server then sends the domain's mail to the provider. Undo puts back the former records and routing. The
mailboxes here and their messages stay. No DMARC record is added.

## Records for another DNS provider

**Zone editor → Records for your DNS provider**, xWHM **DNS zones → Record editor**, or `xuapi dns-zone compare-provider`.
Every zone lists what its DNS provider needs, signing keys and the names of mail programs included, as a text to send to
whoever keeps the domain. When another server answers for the zone, the editor says so and names it, and each record is
compared with the answer of that server:

| Part | Meaning |
|---|---|
| Add now | Missing there; adding it changes nothing that works |
| Change when the website or mail moves here | Something else is there, or mail is still received elsewhere |
| Behind Cloudflare | Cloudflare answers with its own address, so the one behind it cannot be seen |
| Not checked | No answer in time, or beyond the first 200 names |

An SPF record that also names other senders counts as there, and so does any DMARC policy. Nothing is changed at the
provider, and reading the list leaves no audit entry. Nothing is said when the name servers cannot be reached. A
subdomain zone is compared at the provider of its domain.

## Encryption other domains ask for

**xWHM → Mail server → Secure delivery**, or `xwhmapi mail-tls enable|disable|policies|check`. Postfix asks for the
MTA-STS policy of the receiving domain. Only a valid policy in the mode `enforce` changes the delivery; an answer that
cannot be had never holds mail back. Policies are kept for the time the domain names, and count while the agent is away:
`xpanel-mail-tls.socket` stands between Postfix and the agent and answers from
`/var/spool/postfix/xpanel/mail-tls.json`.

## Checks

`node apps/ui/scripts/test-mail-tools.mjs` renders these pages over synthetic replies in English and Arabic, light and
dark, at 320, 390 and 1280 pixels, with axe. `SHOTS=<folder>` writes pictures. It sends no mail and asks no server.
