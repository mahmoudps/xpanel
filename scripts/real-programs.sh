#!/bin/bash
# The real programs of each supported system read the configuration xPanel renders.
# Usage: scripts/real-programs.sh [image...]    needs docker, zig and cargo-zigbuild
#
# In a container of each system: the installer's own package and system steps; then
# rust/crates/xpanel-agent/examples/real_programs.rs writes the configuration of a server with every
# option set and runs the checks the agent runs before it activates a change; then the programs
# start and answer. A container has no service manager and no disk of its own, so units run by
# systemd, quotas, SELinux and restarts stay with a server.
set -euo pipefail
IMAGES=(ubuntu:22.04 ubuntu:24.04 debian:12 debian:13 almalinux:8 almalinux:9 almalinux:10)
GLIBC_FLOOR=2.28
TARGET=x86_64-unknown-linux-gnu

outside() {
  local root build results image name failed=()
  root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
  build="${CARGO_TARGET_DIR:-$root/target}/$TARGET/debug"
  (cd -- "$root" && cargo zigbuild --locked --target "$TARGET.$GLIBC_FLOOR" -p xpanel-agent --example real_programs \
    && cargo zigbuild --locked --target "$TARGET.$GLIBC_FLOOR" -p xpanel-apache-https \
    && cargo zigbuild --locked --target "$TARGET.$GLIBC_FLOOR" -p xpanel-host-programs --bin xpanel-sendmail \
    && cargo zigbuild --locked --target "$TARGET.$GLIBC_FLOOR" -p xpanel-lifecycle --bin xpanel-ctl)
  results="$(mktemp -d)"
  for image in "${@:-${IMAGES[@]}}"; do
    name="xpanel-real-programs-${image//[^a-z0-9]/-}"
    echo "=== $image"
    # Its own network namespace takes the firewall rules; nothing of this machine is mounted writable.
    # Apache's mpm_itk keeps a set of rights that holds these two, or none at all; it then becomes the account.
    if docker run --rm --name "$name" --cap-add NET_ADMIN --cap-add DAC_READ_SEARCH --cap-add SYS_NICE --tmpfs /run --tmpfs /tmp:exec \
      -v "$root/scripts:/src:ro" -v "$build/examples/real_programs:/programs/real_programs:ro" \
      -v "$build/xpanel-ctl:/programs/xpanel-ctl:ro" -v "$build/xpanel-sendmail:/programs/xpanel-sendmail:ro" \
      -v "$build/libmod_xpanel_https.so:/opt/xpanel/current/rust/bin/mod_xpanel_https.so:ro" "$image" bash /src/real-programs.sh --inside > "$results/$name.log" 2>&1; then
      grep '^ok ' "$results/$name.log"
    else
      failed+=("$image")
      tail -n 40 "$results/$name.log"
    fi
  done
  if ((${#failed[@]})); then
    echo "FAILED: ${failed[*]}; the whole output is in $results" >&2
    exit 1
  fi
  rm -rf -- "$results"
}

# One part of the installer, from the line $1 to before the line $2.
installer_part() { sed -n "/$1/,/$2/p" /src/install.sh | sed '$d'; }

ok() { echo "ok $*"; }

# Runs a check that must succeed and write nothing to its error output.
quiet() {
  local said
  said="$("${@:2}" 2>&1 > /dev/null)" || die "$1: $said"
  [[ -z "$said" ]] || die "$1 said: $said"
  ok "$1"
}

# What a server has and an image leaves out, then the installer's steps up to its own programs.
install_programs() {
  local steps=/opt/installer
  export DEBIAN_FRONTEND=noninteractive
  if command -v apt-get > /dev/null; then
    apt-get -qq update && apt-get -qq install -y --no-install-recommends openssl iproute2 procps curl ca-certificates systemd openssh-server > /dev/null
  else
    # The image's own curl knows neither IMAP nor SMTP.
    dnf -q -y --allowerasing install curl libcurl openssl iproute procps-ng util-linux systemd findutils tar gzip openssh-server openssh-clients > /dev/null
  fi
  ssh-keygen -A > /dev/null
  install -d "$steps" /opt/xpanel/bin
  install -m 0755 /programs/xpanel-ctl /opt/xpanel/bin/xpanel-ctl
  cp /src/el-source-builds.sh "$steps/"
  # The installer's settings and functions end where its first step begins.
  # shellcheck disable=SC2016
  installer_part '^#!' '^if \[\[ -n "\$EL_SOURCE_BUILD" \]\]; then$' > "$steps/functions.sh"
  installer_part '^echo "\[1\/6\]' '^echo "\[2\/6\]' > "$steps/identities.sh"
  installer_part '^echo "\[2\/6\]' '^assert_bootable_kernel_quota_format$' > "$steps/packages.sh"
  # shellcheck disable=SC1091
  source "$steps/functions.sh" --new-install --with-mail --with-dns --with-ftp --management-hostname=srv.example.com \
    "--dns-address=$(hostname -i | cut -d' ' -f1)"
  resolve_ctl_bin
  # No service manager runs here. PostgreSQL's setup on Enterprise Linux 8 asks it for the data folder, from a login shell.
  cat > /usr/local/bin/systemctl << 'STAND_IN'
#!/bin/sh
case "$1 $3" in
  "show NeedDaemonReload") echo NeedDaemonReload=no ;;
  "show Environment") grep ^Environment= "/usr/lib/systemd/system/$4" ;;
esac
STAND_IN
  chmod 0755 /usr/local/bin/systemctl
  systemctl() { /usr/local/bin/systemctl "$@"; }
  # The statistics programs read no configuration of an account.
  optional_el_source_build() { :; }
  # shellcheck disable=SC1091
  source "$steps/identities.sh"
  # shellcheck disable=SC1091
  source "$steps/packages.sh"
  apply_os_configuration
  id nginx > /dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin nginx
  install -d -o root -g root -m 0755 /var/lib/xpanel/acme
  # The product writes it when it activates a release; the Web Disk of an account includes it.
  install -d -m 0700 /etc/nginx/xpanel-management
  echo "proxy_set_header X-XPanel-Ingress-Secret \"$(openssl rand -hex 32)\";" > /etc/nginx/xpanel-management/ingress-secret.conf
  install_local_mail
  # shellcheck disable=SC2034 # read by the installer's DNS step
  FRESH_DNS=1
  provision_fresh_dns
  ensure_default_certificate
  ok "installer steps on $OS_PRETTY_NAME"
}

# One request to a site: its status, and a text its headers or its body hold.
answers() {
  local what="$1" status="$2" text="$3" url="$4" host got
  host="${url#*://}" && host="${host%%/*}" && host="${host#*@}"
  got="$(curl -gksS -i -m 20 --resolve "$host:80:192.0.2.10" --resolve "$host:443:192.0.2.10" "$url")" || die "$what: no answer"
  [[ "$got" == HTTP/*" $status "* && "$got" == *"$text"* ]] || die "$what: not $status with $text: ${got:0:600}"
  ok "$what: $status"
}

check_web() {
  local unit="/etc/systemd/system/xpanel-php-fpm-bob-$PHP_VERSION.service" folder
  ip address add 192.0.2.10/24 dev lo
  install -d -o bob -g bob /home/bob/public_html
  echo '<?php header("Cache-Control: max-age=60"); header("X-Frame-Options: ALLOWALL");
    echo "PHP runs as " . posix_getpwuid(posix_geteuid())["name"];' > /home/bob/public_html/start.php
  cp /home/bob/public_html/start.php /home/bob/public_html/never.php
  # The folder of its sessions after a program asked for the one of the address, or for none.
  # shellcheck disable=SC2016
  echo '<?php if (isset($_GET["at"])) @session_save_path($_GET["at"]);
    session_start(); echo "sessions in " . session_save_path() . ";";' > /home/bob/public_html/sessions.php
  # A site in a folder of the first one, below a password.
  install -d -o bob -g bob /home/bob/public_html/partner{,/site,/site/shut}
  cp /home/bob/public_html/start.php /home/bob/public_html/partner/site/
  cp /home/bob/public_html/start.php /home/bob/public_html/partner/site/shut/
  echo "ann:$(openssl passwd -apr1 word)" > /home/bob/passwd
  printf 'AuthType Basic\nAuthName "Partners"\nAuthUserFile /home/bob/passwd\nRequire valid-user\n' > /home/bob/public_html/partner/.htaccess
  echo 'Require all denied' > /home/bob/public_html/partner/site/shut/.htaccess
  # A folder with the panel's password block, and lines of the account that let everybody in.
  install -d -o bob -g bob /home/bob/public_html/staff{,/open} /home/bob/.htpasswds{,/public_html{,/staff}}
  cp /home/bob/passwd /home/bob/.htpasswds/public_html/staff/passwd
  cp /home/bob/public_html/start.php /home/bob/public_html/staff/
  cp /home/bob/public_html/start.php /home/bob/public_html/staff/open/
  { cat /root/password-block; echo 'Require all granted'; } > /home/bob/public_html/staff/.htaccess
  printf 'Allow from all\nSatisfy Any\nRequire all granted\n' > /home/bob/public_html/staff/open/.htaccess
  chown -R bob:bob /home/bob/public_html /home/bob/.htpasswds /home/bob/passwd
  # As the unit starts it, without the guard of the product that systemd puts before it.
  install -d -m 0755 /run/xpanel-fpm
  install -d -o bob -g bob -m 0750 "/run/xpanel-fpm/bob-$PHP_VERSION"
  # shellcheck disable=SC2046
  runuser -u bob -- $(sed -n 's/^ExecStart=.* -- //p' "$unit") > /var/log/php-check.log 2>&1 &
  if [[ "$OS_FAMILY" == rhel ]]; then httpd -k start; else apachectl -k start; fi
  nginx
  sleep 2
  answers "a PHP site" 200 "PHP runs as bob" http://bob.example.com/
  answers "the header of a site instead of its program's" 200 "X-Frame-Options: DENY" http://bob.example.com/
  answers "a page from the cache" 200 "X-Cache-Status: HIT" http://bob.example.com/
  answers "a path never answered from the cache" 200 "X-Cache-Status: BYPASS" http://bob.example.com/never.php
  answers "a program that names no folder for its sessions" 200 "sessions in /home/bob/tmp;" http://bob.example.com/sessions.php
  answers "a program with a folder of its own for them" 200 "sessions in /home/bob/public_html;" "http://bob.example.com/sessions.php?at=/home/bob/public_html"
  answers "a program that names a folder outside its home" 200 "sessions in /home/bob/tmp;" "http://bob.example.com/sessions.php?at=/var/tmp"
  answers "a site below a folder with a password" 401 'Basic realm="Partners"' http://inner.example.com/
  answers "the same site with a wrong password" 401 "" http://ann:other@inner.example.com/
  answers "the same site with its password" 200 "PHP runs as bob" http://ann:word@inner.example.com/
  answers "the same site without a password, after the page was seen" 401 "" http://inner.example.com/
  answers "a folder it closes itself" 403 "" http://ann:word@inner.example.com/shut/start.php
  answers "a folder with a password and a line that lets everybody in" 401 'Basic realm="Staff"' http://bob.example.com/staff/start.php
  answers "the same folder with its password" 200 "PHP runs as bob" http://ann:word@bob.example.com/staff/start.php
  answers "a folder below it that lets everybody in" 401 'Basic realm="Staff"' http://bob.example.com/staff/open/start.php
  answers "the folder below it with the password" 200 "PHP runs as bob" http://ann:word@bob.example.com/staff/open/start.php
  answers "a file that starts with .ht" 404 "" http://ann:word@inner.example.com/shut/.htaccess
  answers "a site without its folder" 404 "" http://wild.example.com/
  folder="$(printf '/019'; printf '.~%.0s' {1..126})"
  answers "a deny rule" 403 "" "http://alice.example.com$folder/x.0000000000000015"
  answers "a stopped site" 503 "&#38;&#38;&#38;" http://stopped.example.com/
  answers "a redirect" 302 "ocation: https://example.org/?''" http://moved.example.com/any
  answers "a redirect that keeps the path" 301 "/any" http://kept.example.com/any
  answers "a site on HTTPS only" 301 "ocation: https://secure.example.com/" http://secure.example.com/
}

check_dns() {
  install -d -o pdns -g pdns /run/pdns
  pdns_server --daemon=no --guardian=no > /var/log/pdns-check.log 2>&1 &
  timeout 30 bash -c 'until pdns_control rping > /dev/null 2>&1; do sleep 0.2; done' || die "$(tail -n 5 /var/log/pdns-check.log)"
  /programs/real_programs --disposable-host --ask
}

# One command over IMAP: `imap USER PASSWORD PATH [COMMAND]`.
imap() { curl -ksS -m 20 --url "imaps://127.0.0.1/$3" --user "$1@alice.example.com:$2" ${4:+-X "$4"}; }

refused() { ! "${@:2}" > /dev/null 2>&1 || die "$1 was let in"; ok "$1 is refused"; }

# A message a mail program sends: `submit PASSWORD FROM TO [FILE]`, signed in as info.
submit() {
  curl -ksS -m 30 --ssl-reqd --url smtp://127.0.0.1:587 --user "info@alice.example.com:$1" \
    --mail-from "$2@alice.example.com" --mail-rcpt "$3@alice.example.com" -T "${4:-/root/message}"
}

# The newest message of an inbox, once `TEXT` is in it: `arrived USER PASSWORD FOLDER TEXT`.
arrived() {
  for _ in {1..40}; do
    imap "$1" "$2" "$3;UID=*" > /root/arrived 2> /dev/null && grep -q "$4" /root/arrived && return
    sleep 0.5
  done
  tail -n 20 /var/log/mail-check.log /var/log/maillog /var/log/mail.log 2> /dev/null >&2 || true
  mailq >&2
  die "a message for $1 did not arrive"
}

check_mail() {
  local queue=/var/spool/postfix devices=/etc/dovecot/xpanel/app-passwords.passwd hash got
  dovecot
  install -d -o opendkim -g postfix -m 0750 "$queue/opendkim"
  opendkim -x /etc/opendkim.conf
  # As the socket unit starts it. The program ends by itself when nobody asks.
  (exec setsid systemd-socket-activate -l "$queue/xpanel/footers.sock" /programs/xpanel-sendmail --footers) \
    > /var/log/footers-check.log 2>&1 &
  (exec setsid systemd-socket-activate -l "$queue/xpanel/mail-tls.sock" /programs/xpanel-sendmail --mail-tls) \
    > /var/log/mail-tls-check.log 2>&1 &
  postfix start
  timeout 20 bash -c "until [[ -S $queue/xpanel/footers.sock && -S $queue/xpanel/mail-tls.sock && -S $queue/opendkim/opendkim.sock && -S $queue/private/dovecot-lmtp ]]; do sleep 0.2; done" \
    || die "the mail programs do not listen"
  # In place of the modes their socket units give them.
  chmod 0666 "$queue/xpanel/footers.sock" "$queue/xpanel/mail-tls.sock"

  imap info phone-of-info "" > /dev/null || die "the password of a device does not open its mailbox"
  imap team main-of-alice "" > /dev/null || die "the password of a mailbox does not open it"
  imap team phone-of-team "" > /dev/null || die "a mailbox with both passwords takes only one"
  ok "a mailbox opens with its password and with the one of a device"
  refused "a wrong password" imap info phone-of-other ""
  refused "the device of another mailbox" imap info phone-of-team ""
  refused "the main password of a mailbox for devices only" imap info main-of-alice ""
  # Dovecot lets an address wait longer after each refusal, longer than Postfix waits for it, until one sign-in is right.
  imap info phone-of-info "" > /dev/null || die "a right password after wrong ones is refused"

  printf 'From: team@alice.example.com\r\nTo: team@alice.example.com\r\nSubject: One\r\n\r\nHello\r\n' > /root/message
  submit phone-of-info team team || die "a mailbox does not send for the one that lets it"
  refused "sending for a mailbox that did not allow it" submit phone-of-info boss team
  refused "sending with the main password of a mailbox for devices only" submit main-of-alice info team
  arrived team phone-of-team INBOX "^X-Footer:"
  got="$(sed '1,/^\r$/d' /root/arrived | tr -d '\r' | base64 -d)"
  [[ "$got" == "$(printf 'Hello\r\n\r\nAlice <Ltd> & Sons\r\nشركة أليس')"* ]] || die "the footer: $got, in $(cat /root/arrived)"
  hash="$(sed '1,/^\r$/d' /root/arrived | openssl dgst -sha256 -binary | base64)"
  [[ "$(tr -d ' \t\r\n' < /root/arrived)" == *"bh=$hash;"* ]] || die "the signature does not cover the footer"
  ok "a footer under a message, and the signature over both"

  imap info phone-of-info "" LIST\ \"\"\ \* > /root/folders
  grep -q 'Shared.team' /root/folders || die "a shared mailbox is not listed: $(cat /root/folders)"
  arrived info phone-of-info Shared.team "Subject: One"
  curl -ksS -m 20 --url imaps://127.0.0.1/Shared.team --user info@alice.example.com:phone-of-info -T /root/message \
    || die "a message is not put into a folder shared for changes"
  imap boss main-of-alice "" "CREATE Contracts" > /dev/null
  imap boss main-of-alice "" "CREATE Private" > /dev/null
  imap info phone-of-info "" LIST\ \"\"\ \* > /root/folders
  grep -q 'Shared.boss.Contracts' /root/folders || die "a shared folder is not listed: $(cat /root/folders)"
  ! grep -q 'Private' /root/folders || die "a folder that is not shared is listed"
  imap info phone-of-info "" "EXAMINE Shared.boss.Contracts" > /dev/null || die "a folder shared for reading does not open"
  ok "a mailbox and a folder shared with another"
  refused "a message into a folder shared for reading" \
    curl -ksS -m 20 --url imaps://127.0.0.1/Shared.boss.Contracts --user info@alice.example.com:phone-of-info -T /root/message
  refused "a folder that is not shared" imap info phone-of-info "" "EXAMINE Shared.boss.Private"

  # A new file in the place of the old one, as the agent writes it, and no word to Dovecot.
  { grep -v '^info@' "$devices" || true; } > "$devices.new"
  chown --reference="$devices" "$devices.new"; chmod --reference="$devices" "$devices.new"; mv "$devices.new" "$devices"
  sleep 1 # Dovecot looks at the file once a second.
  refused "a password that was taken away" imap info phone-of-info ""

  # Nothing outside is reached from here: no policy is found and Postfix sends as it would without one.
  policy() { runuser -u postfix -- postmap -q "$1" "socketmap:unix:$queue/xpanel/mail-tls.sock:mta-sts" 2>&1; }
  got="$(policy nobody.invalid)" && die "a policy from nowhere: $got"
  [[ -z "$got" ]] || die "Postfix cannot ask for a policy: $got"
  [[ "$(postconf -h smtp_tls_policy_maps)" == *mta-sts* ]] || die "Postfix is not told to ask for policies"
  ok "Postfix asks for the policy of a domain"

  # The agent is gone: its socket stays behind, and what it kept goes on counting.
  kill "$AGENT"; wait "$AGENT" 2> /dev/null || true
  printf '{"kept.example.net":{"id":"1","fetchedAt":%s,"policy":{"mode":"enforce","mx":["mx.example.net"],"maxAge":86400}}}' "$(date +%s)" \
    > "$queue/xpanel/mail-tls.json"
  got="$(policy kept.example.net)" || die "the kept policy is lost with the agent: $got"
  [[ "$got" == "secure match=mx.example.net servername=hostname" ]] || die "another policy than the kept one: $got"
  got="$(policy nobody.invalid)" && die "a policy from nowhere: $got"
  [[ -z "$got" ]] || die "mail waits for an agent that is away: $got"
  ok "mail leaves while the agent is away, by the policies it kept"
}

check_units() {
  local said newer='^$'
  # The systemd of Enterprise Linux 8 does not have these limits yet and leaves them out.
  [[ "$(/usr/bin/systemctl --version)" != "systemd 239 "* ]] \
    || newer="Unknown lvalue '(ProtectClock|ProtectHostname|ProtectKernelLogs|ProtectProc|SocketBindAllow|SocketBindDeny)'"
  # The programs of the product are not installed here; a line of a unit it does not know is what counts.
  said="$(systemd-analyze verify /etc/systemd/system/xpanel-* 2>&1 | grep -iE 'unknown|failed to parse|ignoring|invalid' | grep -vE "$newer" || true)"
  [[ -z "$said" ]] || die "systemd: $said"
  ok "units"
}

# The versions the answers above hold for.
program_versions() {
  local php=("/usr/sbin/php-fpm$PHP_VERSION")
  [[ "$OS_FAMILY" != rhel ]] || php=("/opt/remi/php${PHP_VERSION/./}/root/usr/sbin/php-fpm")
  { nginx -v; if [[ "$OS_FAMILY" == rhel ]]; then httpd -v; else apache2 -v; fi; "${php[@]}" -v; postconf mail_version
    dovecot --version; sudo -V; nft --version; ssh -V; pdnsutil --version; /usr/bin/systemctl --version; } 2>&1 \
    | grep -iE '^(nginx|server) version|^PHP |^mail_version|^[0-9.]+ \(|^sudo|^nftables|^openssh|^pdnsutil|^systemd ' \
    | sed 's/^/ok version: /'
}

check_firewall() {
  local rules=/etc/nftables.conf backend=http://127.0.0.1:8080/ user
  [[ "$OS_FAMILY" != rhel ]] || rules=/etc/sysconfig/nftables.conf
  nft -f "$rules"
  [[ "$(nft list ruleset)" == *198.51.100.7* ]] || die "the loaded firewall does not hold the address of its list"
  ok "the firewall loads and holds its list"
  for user in root nginx; do
    runuser -u "$user" -- curl -s -m 5 -o /dev/null "$backend" || die "$user does not reach the web backend"
  done
  for user in bob nobody; do
    ! runuser -u "$user" -- curl -s -m 5 -o /dev/null "$backend" || die "$user reaches the web backend"
  done
  ok "only root and nginx reach the web backend"
  answers "a PHP site behind the firewall" 200 "PHP runs as bob" http://bob.example.com/never.php
}

inside() {
  install_programs
  # Postfix is told to ask the agent only where the agent listens.
  /programs/real_programs --disposable-host --answer-postfix > /var/log/answers-check.log 2>&1 &
  AGENT=$!
  timeout 20 bash -c 'until [[ -S /var/spool/postfix/xpanel/mail-tls-agent.sock ]]; do sleep 0.2; done' || die "$(cat /var/log/answers-check.log)"
  /programs/real_programs --disposable-host --configure "$PHP_VERSION"
  quiet "postfix check" postfix check
  quiet "postconf -n" postconf -n
  # On Enterprise Linux a service makes Dovecot's first certificate, and no service runs here.
  if [[ -f /etc/pki/dovecot/dovecot-openssl.cnf ]]; then
    SSLDIR=/etc/pki/dovecot/ OPENSSLCONFIG=/etc/pki/dovecot/dovecot-openssl.cnf /usr/libexec/dovecot/mkcert.sh > /dev/null 2>&1
  fi
  quiet "doveconf -n" doveconf -n
  quiet "visudo -c" visudo -c
  quiet "sudo rules of an account" sudo -l -U alice
  check_units
  check_web
  check_dns
  check_mail
  check_firewall
  program_versions
}

if [[ "${1:-}" == --inside ]]; then inside; else outside "$@"; fi
