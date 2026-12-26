# SSH, firewall switch and login shell isolation, 2026-11-07

- **SSH lives in `server.json`.** `settings.ssh` holds the sign-in policy and the login alarm switch; the login shell view is `server/security-tools/isolation-policy.json`. An unset block means the policy the host has always rendered: keys only, root by key. Whole-settings writers cannot drop it, and `PUT /api/server/settings` refuses an SSH port change.
- **Nothing locks the operator out.** A policy that leaves no way in is refused before anything is saved: root needs a key or a usable password, or another sudo or wheel member must exist. Facts that cannot be read count as absent. Both methods off is `NO_AUTH_METHOD`.
- **A port moves in three steps.** The firewall opens the new port and sshd listens on both; the agent reads an SSH banner from the new port; only then does the old port close. A silent port restores everything. A failure in the last step leaves both ports open and says so. On EL the agent labels the port `ssh_port_t` first.
- **sshd is reloaded only when its drop-in changed**, so open sessions stay and a daemon the operator stopped stays stopped. A socket-activated sshd restarts its socket, which is the only way a new port listens. The reconciler used to write the drop-in without ever telling sshd.
- **Stop keeps the unit enabled**, so the daemon returns with the next boot. Start and stop are proved by the port, not by the exit code.
- **The login alarm reads the journal once a minute in the API**, with a cursor that starts at the present, and uses the alert outbox. A login notice is named after its journal entry, so a lost cursor write cannot send it twice. It ignores quiet hours; other alerts keep theirs.
- **Off is a real state.** The firewall renders `policy accept` and no operator rule. Bans, flood limits, the loopback-only backends and the database port stay guarded, because those belong to other controls. A first switch-on writes the default rules plus mail, DNS and FTP, which would otherwise go dark. The ping block is a base-chain drop, so it holds with the firewall on or off.
- **Login shells enter their view through one sudo rule.** systemd gives units a namespace; a login shell starts under sshd and holds no privilege to make one. `pam_namespace` needs `allow_polyinstantiation` on EL and an edit of `/etc/pam.d/sshd`, where a mistake locks everyone out. The sudo path fails closed for that account only, never for root. The entry script drops every privilege and sets no-new-privileges before the shell starts. Its passwd and group views are written mode 0644, because jailshell calls sudo under umask 0027 and the account must still read its own name. Linux before 5.8 (Enterprise Linux 8) refuses a second proc on `/proc`: there the system view puts the login in a PID namespace of its own, so what it leaves running ends when it logs out. With every switch off, no rule and no script exist. The switches cover SSH login shells only: PHP-FPM, cron, the browser terminal, Web Disk, calendars and web applications always run in the account's slice with a private `/tmp`, no other home and no foreign process, whatever is saved. The rule ends in `""`, so sudo refuses any argument and root reads nothing the account chose: `SUDO_UID` picks the account, and `ssh host command` crosses on descriptor 3 (`closefrom=4`), which only the unprivileged jailshell reads after the drop. Where a system makes `sudo` a rewrite without `closefrom` and keeps the original as `sudo.ws` (Ubuntu 26.04), the login shell runs `sudo.ws` and `visudo.ws` checks the rule; half a pair is not used. `ALL` stays as the user, because no group holds every account; the script refuses a UID outside 20000..60000.

Not built: an editable skeleton of allowed binaries; removing the SELinux label of an old SSH port; reading a provider firewall in front of the server.

## Reviewing flood limits in xWHM

In **Security → Firewall**, open **Flood protection**. The displayed limits are the server's
effective settings for each source address. Users behind a proxy or NAT may share one
address. Review their combined traffic before setting limits. Adaptive mode fills empty
limits on the server. An explicit burst of zero allows no extra requests. With protection
off, the limits do not apply.

The form starts from saved values. The status and **Current limit** use the
server's effective policy. If a previously saved network limit is inactive and
the server flags it for review, the network section explains why the values
differ. Check the proposed L3/L4 limits even when editing only a web limit.

1. Choose **Review changes** or **Review defaults**. Both request a dry run. Compare
   the current limits with the server's proposed values, including the web request rate.
2. **Apply change** resubmits the reviewed inputs and revision. Verify panel and site
   access before choosing **Confirm connectivity** on the flood protection page.
   Without confirmation the server rolls back at the displayed deadline.
3. If a firewall rule change is already pending, follow the link to review those rules
   first. If a response is missing or fails, refresh and check the pending change
   before retrying. Neither an unverified response nor a preview confirms a change.

## Confirming temporary changes

Keep the xWHM session that applied the change open. Use **Firewall** to confirm
rules and **Flood protection** to confirm traffic limits. Both pages show the UTC
deadline to the second and refresh while a change is pending. A second session,
even for the same operator, can review the pending change but cannot confirm it.
If the original session is unavailable, wait for automatic rollback and check
the current settings before retrying.

The UI only offers confirmation when the latest successful read reports
`pending.canConfirm` as `true` for the relevant change and its deadline is still
in the future. A missing permission keeps the pending state visible and blocks
confirmation. The client sends only the change ID. The server verifies ownership
and expiry again before accepting the confirmation.
