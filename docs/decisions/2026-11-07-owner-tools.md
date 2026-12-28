# Owner tools (2026-11-07)

Web apps run as one systemd unit per application, not Passenger. Staging and building are transient oneshots as the
account; the app unit starts through `OnSuccess=` and `ConditionPathExists=<root>/.xpanel-deployed`, so a reconcile during
a build cannot start a half-built tree and no agent loop waits for a build. Static sites run on the system Python as one
unit, so stop, restart and logs match server apps and the document root is never overwritten.

Images use Python Pillow in the account sandbox, passed as `python3 -I -c`, not ImageMagick: Pillow is in the base
repositories of the supported profiles while ImageMagick needs EPEL on EL. Pillow and cpanminus are optional
software-center components, because a missing package in the bootstrap list would fail the whole installer. Limits per
run: 50 MiB input, 40 Mpx, 256 MiB memory, 60 s, 200 images. These limits are set by reasoning, not by measurement on a
1 vCPU / 1 GB guest.

Website backups stay in the root-only backup store. The account writes and reads the tree through tar as the account,
and root never walks the document root.

Account tools (2026-12-16). Virus scans by the owner are the root ClamAV scan job (`clamscan`, no symlinks followed,
3600 s) over the verified home, under the kind `security.antivirus.scan:<accountId>`: one queued or running scan per
account, a 15-minute cooldown after every start, the last 10 scans with findings relative to the home. Root's antivirus
page lists them and its quarantine acts on their findings. The panel's signature update fetches ClamAV's own signatures
and, from `cdn.rfxn.com`, those of Linux Malware Detect for harmful website files; without the second source the update
ends as failed and ClamAV's own are still new. A scan names known files only: a file manager or a database tool that
somebody left in a website is not one. Encryption keys are one keyring in `~/.gnupg` (created 0700
through the file helper); gpg runs as the account (`runuser -u`, `--homedir ~/.gnupg --batch`), passphrases and key
blocks on stdin, and only `KEY_CREATED` and `IMPORT_OK` status lines are read. Every change names the keyring revision
and is verified by listing the keyring again. FTP Connections read `pure-ftpwho -s -H`, match the account's exact
logins, signal only pids from a fresh listing with `kill -s TERM`, and read the listing back until they are gone. Site
Publisher writes one of three fixed templates, every value HTML-escaped, as `index.html` through the file helper; the
existing `index.html`, `index.htm` and `index.php` move to the account trash first, and a rollback trashes the page and
restores them from the root-owned journal under `extended/site-publisher/`. A missing gpg, `pure-ftpwho`, `clamscan` or
file helper is a host-gated refusal.
