# Applications

The applications a panel offers are descriptions in this folder, not code in the panel. Each one is
proved here, then all of them are written into one signed index that the panels read.

    node applications/tools/pin.mjs <https address> [folder] [to] [inner]   # the pinned entry of an archive
    docker build -t xpanel-app-check applications/tools                      # once: where site applications are tried
    node applications/tools/check.mjs <id>                                   # install, sign in, back up, update, restore, remove
    node applications/tools/build.mjs --sequence <n>                         # the unsigned index, from what passed
    node applications/tools/sign.mjs --key <private key file> --key-id <id>  # docs/applications/index.json

Nothing needs a package: Node 26 or newer, Docker, curl.

## Publishing

`.github/workflows/applications.yml` checks what a pull request changes, and everything once a week; it builds the
unsigned index and keeps it as `index` of the run. The maintainer puts it at `applications/dist/index.payload.json`,
signs it on their own machine and commits `docs/applications/index.json`, which panels read at
`https://xpanel.atyaf.co/applications/index.json`. The private key never enters this repository or its workflows.
Its public half, which `sign.mjs` prints, stands in the panel's `application_keys.json`; a new key is added there one
release before it signs.

## Rules

- A description is written from the application's own documentation and source, never from another panel or
  installer. Every address is the maker's own; every archive is pinned by SHA-256 and every image by digest.
- `releases` is newest first. The check installs the last one and updates it to the first, so keep an older
  release that the maker supports updating from.
- An application whose last check failed, or whose description changed since, is left out of the index.
- The site runs with the PHP functions refused that the panel refuses, so an application that needs one fails here too.
- `proof.php` or `proof.mjs` signs in with the password that was given and writes something, and later finds it
  again. A page that merely answers proves nothing.

## A site application

It runs with the site's PHP, as the account. `application.json` holds, beside `id`, `name`, `category`,
`website`, `license`, `summary` (`en`, `ar`) and `kind: "site"`:

| Key | Meaning |
|---|---|
| `php` | `minimum`, `maximum`, `extensions` |
| `database` | whether it needs a MariaDB database |
| `dataFolder` | it keeps data outside the served folder, in `{data}` |
| `servedFolder` | the folder of it that visitors reach, when that is not its top |
| `version` | `file` and `pattern`: where the installed version stands; the first group is the version |
| `adminPath` | its administration, below its address; may hold `{secretShort}` |
| `signInWith` | `email`: its administration asks for the e-mail address, not the name |
| `check` | `path` and `contains`: a page that shows it works, with words an error page does not have |
| `cron` | `schedule`, `script`, `arguments`: a job it needs |
| `managedBy` | `wordpress`: the panel's WordPress page updates it |
| `releases[].archives[]` | `url`, `sha256`, `bytes`; `inner` (an archive in it), `folder` (what is taken), `to` (where it goes) |
| `releases[].updatesFrom` | the oldest version its makers update from in one go, when there is such a limit |
| `install`, `update` | the steps |

The panel unpacks the archives into `{new}`. For an installation it lays them into the empty folder itself. An
update says how they go in: `{"replace": {"keep": [...], "gone": [...]}}` replaces everything the release
brings except what `keep` names; `{"lay": {"except": [...]}}` puts files over the old ones. The other steps are
`{"script": "bin/setup.php", "arguments": [...], "from": "bin"}`, a program of the application, and
`{"code": "@file.php"}`, PHP of our own with `$app`; `xpanel_stop('reason')` ends it with an error. Both run with
`memory_limit=512M` and `max_input_vars=5000`; what the site itself needs beyond PHP's own values goes into a
`.user.ini` in its served folder. A step that
exits with another code than 0 ends the change, and the panel puts everything back.

Words in `arguments` (in code, `$app['adminName']`): `{folder}`, `{new}`, `{data}`, `{url}` (no slash at the end),
`{server}` (the address without its path), `{path}` (`""` or `/shop`), `{domain}`, `{title}`, `{adminName}`,
`{adminEmail}`, `{adminPassword}`, `{database.name}`, `{database.user}`, `{database.password}`,
`{database.host}`, `{secret}` (64 hex digits), `{secretShort}` (its first 12, for a name others may see), `{php}`, `{version}`, `{fromVersion}`. An update has no title and
no person: it knows only the folders, the address, the versions and `{php}`.

## A container application

`kind: "container"`, with `port` (of the first service), `memoryMb`, `secrets` (names filled with random words),
`compose` (`"@compose.yaml"`), `check`, `firstSteps` (`en`, `ar`: what to do after the installation) and
`releases[].images` (`IMAGE`, `IMAGE_DB`…, each `registry/path@sha256:…`).

The compose file may use only `image`, `command`, `environment`, `ports`, `volumes`, `restart`, `depends_on`,
`mem_limit` and `cpus`. Images are `${IMAGE}`; the port is `"${BIND}:${HOST_PORT}:<port>"`; `${URL}` is the
address people open. Data lives in folders beside the file (`./data:/data`),
made for the user 0 of the container; `./data:/data:U` gives the folder to the user the image runs as. All services share one loopback, so
they reach each other on `127.0.0.1` and no two may use one port. Containers are rootless with
`no-new-privileges`, so an image that insists on real root or on extra capabilities does not fit.
