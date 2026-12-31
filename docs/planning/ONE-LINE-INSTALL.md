# One-line install and the install command generator

Study and design of 2026-12-21: install xPanel with one short command fetched from GitHub, and build that command
from the options an operator picks. Section 6 lists what the release publisher still has to do on GitHub.

## 1. How xPanel installs today

- **The installer.** `scripts/install.sh` runs as root from an extracted release. Its option loop is the one source of
  its options: `--new-install` or `--resume-prepared` (live provisioning), `--migrate-in-place` with
  `--cleanup-after-verify` and `--no-auto-rollback` (the in-place engine, `SERVER-MIGRATION.md` section 18),
  `--dry-run`, `--engine=apache` and `--apache-mpm=itk` (the only accepted pair), `--php=` (one version for the default
  pool; 5.6 to 8.6 on Ubuntu and Debian, 7.4 to 8.6 on Enterprise Linux, default 8.3), `--with-mail`, `--with-dns --dns-address=`,
  `--with-ftp`, `--with-mariadb`, `--with-modsecurity`, the management TLS options (`--management-hostname=`,
  `--management-address=` repeated, `--accept-acme-terms`), the release inputs (`--artifact=`,
  `--artifact-sha256=`, `--release-keys-file=`, `--release-trust-file=`, `--signing-key=`, `--key-id=`) and the
  internal ones (`--kernel-snapshot=`, `--os-release=`, `--el-source-build=`, `--add-php-repository`, and the in-place
  engine's `--packages-ahead`, `--packages-download`, `--sites-php=`, `--packages-gone=`, `--sources-gone=`, `--paths-gone=`, `--packages-fetched` and
  `--closing-note=`).
- **Systems.** Ubuntu 22.04, 24.04 and 26.04; Debian 12 and 13; AlmaLinux, Rocky Linux and CentOS Stream 9 and 10. Releases are built for
  x86_64 only (`linux-x64`, glibc 2.34 floor, `scripts/build-release-binaries.sh`).
- **A release** (`xpanel-ctl release package`, `rust/crates/xpanel-lifecycle/src/release.rs`) is two files:
  `xpanel-release-X.Y.Z.tar.gz`, which holds `rust/bin/*`, `apps/ui/dist/`, `deploy/systemd/`, the
  `INSTALLER_SCRIPTS`, the `LICENSE_FILES` and `release-manifest.json`; and the publisher manifest `xpanel-release-X.Y.Z.manifest.json`.
- **Two keys authenticate it.** The publisher manifest carries an Ed25519 signature over
  `xpanel-release-v1:<version>:<schema>:<archive sha256>:<unpacked bytes>`, checked against the public keys in
  `release-keys.json`. Inside the archive, `release-manifest.json` lists every file with its digest and mode and is
  authenticated with HMAC-SHA256 under the archive key (`release-hmac.key`), a shared secret of at least 32 bytes.
  Every archive check (`verify_release_archive`: install, upgrade, staging) verifies both, so no path accepts an
  archive on the HMAC alone. The server keeps both in `/etc/xpanel` and verifies every later release with them.
- **The manual path** (`docs/INSTALL.md`) asks the operator to obtain the archive, its digest, the archive key and the
  publisher keys separately, place them on root-owned storage, extract the archive and run `install.sh` with six
  trust options. It is correct and long, and there is no download location.

## 2. How well-run projects install in one line

- **HTTPS only, from the project's own release host.** The script and every file it fetches come over HTTPS with
  TLS 1.2 or newer; rustup's documented command is `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`.
- **A stable URL for the newest release.** GitHub serves `https://github.com/<owner>/<repo>/releases/latest/download/<asset>`
  as a redirect to that asset of the newest full release, so the command never changes. Drafts and pre-releases are
  not "latest".
- **Pin, then verify before running anything.** The script resolves one release and downloads everything from that
  release's fixed URL, so a release published mid-run cannot mix files. It checks the archive digest and a signature
  made with a key pinned in the script itself, and runs nothing it downloaded before both pass.
- **Guard against a cut-off download.** The whole script is functions, called on its last line, so a truncated
  `curl | bash` defines functions and runs nothing.
- **Fail closed.** Root only, a supported system and architecture, every error stops the run with what to do.
- **A careful form.** Download the script, check it against the release's published checksums, read it, then run it.

## 3. Design

### 3.1 The bootstrap: `scripts/xpanel-install.sh`

Published unchanged as the release asset `xpanel-install.sh`. The command is:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/mahmoudps/xpanel/releases/latest/download/xpanel-install.sh | sudo bash -s -- [options]
```

1. Refuses unless root, Linux, x86_64 and one of the systems `install.sh` accepts.
2. Installs `curl`, `openssl`, `tar` or `gzip` from the system's own repositories when one is missing.
3. Resolves the version once: `--version=X.Y.Z`, or the tag `releases/latest` redirects to. Every download then
   comes from `releases/download/vX.Y.Z/`, HTTPS only (`--proto =https --proto-redir =https --tlsv1.2`).
4. Downloads the archive, the publisher manifest and the archive key (section 3.3) into
   `/root/xpanel-release/.X.Y.Z.download` (mode 0700).
5. Verifies the manifest names the requested version, that the archive's SHA-256 is the signed one, and the Ed25519
   signature over the same payload as `publisher_wire_payload` with a key from `PUBLISHER_KEYS`, using
   `openssl pkeyutl -verify -rawin` (OpenSSL 3, present on every supported system).
6. Writes `release-keys.json` from the pinned keys, extracts the archive, moves the folder to
   `/root/xpanel-release/X.Y.Z` and runs that release's `scripts/install.sh` with `--new-install` (left out with
   `--migrate-in-place` or `--resume-prepared`), the five release inputs and the operator's options. `install.sh`
   then verifies the archive again in Rust, HMAC included, before it changes the host.

The bootstrap has three options of its own: `--version=`, `--archive-key=FILE` and `--help`. It refuses the release
inputs it supplies (`--new-install`, `--artifact=`, `--artifact-sha256=`, `--sha256=`, `--release-trust-file=`,
`--release-keys-file=`, `--signing-key=`, `--key-id=`) and passes every other option to `install.sh`, whose parser
rejects an unknown option before the host changes.

### 3.2 The trust root: `PUBLISHER_KEYS`

The publisher's Ed25519 public keys are pinned in the script, as `"<key id> <base64 SubjectPublicKeyInfo>"`. A
release the release host serves but no pinned key signed is refused, so a replaced release asset is caught. The
careful form adds a check of the script itself. The pinned key is `xpanel-publisher-2026`; a copy without a key refuses
with "pins no publisher key". Rotating a key is a commit that adds the new key before the first release it signs.

### 3.3 The archive key: published with every release

`install.sh` and every later upgrade need the archive key, which section 1 shows is a shared secret. A command anyone
can run from GitHub cannot carry a secret. The publisher chose A on 2026-12-22; B and C stay here as the alternatives:

| Choice | Effect |
|---|---|
| **A. Publish it** as the release asset `xpanel-release-archive.key` (chosen) | The one-line command works for everyone. The HMAC becomes an integrity check; authenticity rests on the Ed25519 signature alone, which every archive check verifies first. No code change. |
| B. Keep it private | The operator receives the key file separately and adds `--archive-key=/root/...` to the command. Not one line for the public. |
| C. A key per server | The installer generates the archive key on each server and seals the installed tree with it; publisher trust is Ed25519 only. Changes `release.rs`, `transition.rs` and `install.sh`; a separate change. |

The bootstrap supports A and B as they stand: it uses `--archive-key=FILE` when given, otherwise downloads the asset,
and without either it stops with "publishes no archive key; pass --archive-key=FILE".

### 3.4 The generator

- **Model.** `scripts/install-command.mjs` reads the option names, the PHP versions (and which Enterprise Linux builds), the
  default PHP version and the accepted engine straight from `install.sh`, and the bootstrap's options from
  `xpanel-install.sh`.
- **Drift guard.** `scripts/test-install-command.test.mjs` fails when an option of `install.sh` is neither offered,
  supplied by the bootstrap nor left out with a reason (`LEFT_OUT`); when the bootstrap's refused options differ from
  the supplied list; when the page offers a PHP version `install.sh` refuses on the system the page names; when a
  built command does not pass the bootstrap's parser and the dry run of `install.sh`. `scripts/test-site.test.mjs` fails
  when a committed page differs from a fresh build.
- **The page** is a page of the website, `docs/install/index.html` in English and `docs/ar/install/index.html` in Arabic
  (`scripts/site/install.mjs`, written by `node scripts/site.mjs page` with its texts from `scripts/site/{en,ar}.json`).
  `buildCommand` itself runs in the browser, so the page and the CLI share one implementation. The command is always
  shown: a value that is missing or that the shell could read as more than one word is never put into it; its place
  holds a word in capitals, marked, and the copy button waits until it is filled in.
- **The command line.** `node scripts/install-command.mjs --with-mail --php=8.2` prints the same command and its
  two-step form. An `xpanel-ctl` subcommand was not added: the target server has no xPanel yet, and a Rust copy of
  the option list would be a second source.

### 3.5 Where the page lives

**Recommended: GitHub Pages from the `docs` folder of `main`.** It is one setting, needs no workflow, and serves the
page at `https://xpanel.atyaf.co/install/`, the address the bootstrap's `--help` names. `docs/.nojekyll`
serves the folder as files, so the Markdown guides are not rendered by Jekyll. The page also works opened from a
checkout. Building it into the SPA was rejected: the generator is needed before any xPanel exists.

The website at `https://xpanel.atyaf.co` lives in the same folder: `node scripts/site.mjs page` writes `docs/index.html`
and `docs/ar/index.html` from `scripts/site/`, `docs/CNAME` holds the name, and `scripts/test-site.test.mjs` keeps the
pages equal to their source, the supported systems and `docs/CONVERT.md`.

## 4. Failure modes

| Case | Result |
|---|---|
| No release published, or only pre-releases | "has no published release yet" |
| Archive changed after signing | "The archive's SHA-256 ... is not the signed ..." |
| Signed by an unpinned key, or a forged signature | Refused before extraction |
| Manifest of another release | "describes release X, not Y" |
| Unsupported system or architecture, or not root | Refused before any download |
| Download cut off | Nothing runs; the next run replaces the partial folder |
| Unknown or misspelled option | `install.sh` refuses it before changing the host |

## 5. Verified and not verified

- Verified locally: `node --test scripts/test-xpanel-install.test.mjs` runs the bootstrap against releases served
  from `file://` URLs, signed with generated Ed25519 keys, including tampered archives, foreign and forged
  signatures, a wrong version, a missing archive key, the root, architecture and option refusals, and the system
  list against `install.sh`. The page was measured at 320, 390 and 1280 pixels, Light and Dark, English and Arabic:
  no horizontal overflow, no script error, no axe-core WCAG 2.2 AA violation.
- Not verified: a real download from GitHub (no release exists), a release made by `xpanel-ctl release package`
  (the test checks the signed payload format against `release.rs` instead), a run on each supported system, and
  OpenSSL's Ed25519 verification in FIPS mode on Enterprise Linux.

## 6. What the publisher does on GitHub

1. Done for `xpanel-publisher-2026`; again only to rotate it. Make the publisher key:
   `openssl genpkey -algorithm ed25519 -out publisher.pem`, and keep a copy apart from the build host. Pin its public half,
   `openssl pkey -in publisher.pem -pubout -outform DER | base64 -w0`, as `"<key id> <base64>"` in `PUBLISHER_KEYS`
   of `scripts/xpanel-install.sh`, and commit it.
2. Make the archive key once (`openssl rand -out archive.key 32`), use it for every release and publish it with each
   (section 3.3).
3. For each release, package with that key (`xpanel-ctl release package --publisher-key-file publisher.pem
   --publisher-key-id <key id> ...`), write `SHA256SUMS` (`sha256sum xpanel-release-X.Y.Z.tar.gz
   xpanel-release-X.Y.Z.manifest.json xpanel-install.sh > SHA256SUMS`), and publish a full (not pre-release) GitHub
   release tagged `vX.Y.Z` with those four files and `xpanel-release-archive.key`.
4. Name the release in the signed list the servers read every night, and put the new list at `docs/releases/index.json`,
   which GitHub Pages serves as `https://xpanel.atyaf.co/releases/index.json`:

   ```sh
   xpanel-ctl release index --previous docs/releases/index.json --out index.json --keys-file release-keys.json \
     --publisher-key-file publisher.pem --publisher-key-id <key id> --manifest xpanel-release-X.Y.Z.manifest.json \
     --url https://github.com/mahmoudps/xpanel/releases/download/vX.Y.Z/xpanel-release-X.Y.Z.tar.gz
   ```

   Add `--security` when the release fixes a security problem. The first list takes `--first` instead of `--previous`.
   `--withdraw X.Y.Z` takes a release out; when it was a security release, mark the release that replaces it. The command
   checks the previous list, the manifest and its own signature with the public keys, and writes nothing that a server
   would refuse. The numbers only go up: a server refuses a list older than the last one it accepted.
5. Turn on GitHub Pages: Settings, Pages, Deploy from a branch, `main`, `/docs`.
6. The repository stays public: GitHub serves release assets and Pages of a private repository only to signed-in users.
