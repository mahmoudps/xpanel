import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, readFileSync, readlinkSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./language-runtime.sh', import.meta.url))
const tools = { skip: spawnSync('gpg', ['--version']).status !== 0 || process.arch !== 'x64' }

function folder(t) {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-runtimes-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  return root
}

// Installs Node.js 24.1.0 from a release made here: a releaser signs the list of its digests. `change` runs before the
// installation, with the release in $DIST.
function installNode(t, change = '') {
  const root = folder(t)
  const ran = spawnSync('bash', ['-c', `set -euo pipefail
umask 022
die() { echo "$*" >&2; exit 1; }
source "$1"
AT="$2" TREE="$2/tree" WORK="$2/tree/.new.test" DIST="$2/dist"
mkdir -p "$WORK" "$DIST/node-v24.1.0-linux-x64/bin"
key() {
  mkdir -m 700 "$AT/$1"
  gpg --homedir "$AT/$1" --batch --quiet --passphrase '' --quick-generate-key "$1@example.test" ed25519 sign never 2>/dev/null
  gpg --homedir "$AT/$1" --batch --with-colons --list-keys | awk -F: '$1 == "fpr" { print $10; exit }'
}
sign() { gpg --homedir "$AT/$1" --batch --yes --clearsign -o "$DIST/SHASUMS256.txt.asc" "$DIST/SHASUMS256.txt" 2>/dev/null; }
NODE_SIGNERS="$(key releaser)"
printf '#!/bin/sh\\necho v24.1.0\\n' > "$DIST/node-v24.1.0-linux-x64/bin/node"
chmod 755 "$DIST/node-v24.1.0-linux-x64/bin/node"
tar -czf "$DIST/node-v24.1.0-linux-x64.tar.gz" -C "$DIST" node-v24.1.0-linux-x64
(cd "$DIST" && sha256sum node-v24.1.0-linux-x64.tar.gz > SHASUMS256.txt)
sign releaser
gpg --homedir "$AT/releaser" --batch --export > "$DIST/pubring.kbx"
fetch() { cp "$DIST/$(basename "$1")" "$2"; }
${change}
trap 'gpgconf --homedir "$AT/releaser" --kill all' EXIT
install_node 24 24.1.0`, 'install', script, root], { encoding: 'utf8' })
  return { ...ran, tree: join(root, 'tree') }
}

test('a version its releaser signed is put in use by the link of its line', tools, (t) => {
  const { status, stderr, tree } = installNode(t)
  assert.equal(status, 0, stderr)
  assert.equal(readlinkSync(join(tree, '24')), '24.1.0')
  assert.equal(spawnSync(join(tree, '24/bin/node'), { encoding: 'utf8' }).stdout, 'v24.1.0\n')
})

test('nothing is installed from a list or a file that the releaser did not sign', tools, (t) => {
  const cases = [
    [`key stranger > /dev/null; sign stranger
gpg --homedir "$AT/stranger" --batch --export >> "$DIST/pubring.kbx"`, /not signed by a known releaser/],
    [`sed -i 's/linux-x64/linux-x86/' "$DIST/SHASUMS256.txt.asc"`, /not signed by a known releaser/],
    [`cp "$DIST/SHASUMS256.txt" "$DIST/SHASUMS256.txt.asc"`, /not signed by a known releaser/],
    [`echo more >> "$DIST/node-v24.1.0-linux-x64.tar.gz"`, /not the file its releaser signed/],
    [`rm "$DIST/pubring.kbx"`, /could not be downloaded/],
  ]
  for (const [change, message] of cases) {
    const { status, stderr, tree } = installNode(t, change)
    assert.equal(status, 1, change)
    assert.match(stderr, message)
    assert.deepEqual(readdirSync(tree), ['.new.test'], change)
  }
})

test('what a line no longer uses goes, and nothing of another line', (t) => {
  const tree = folder(t)
  const left = (...words) => {
    const ran = spawnSync('bash', ['-c', 'set -euo pipefail; source "$1"; TREE="$2"; remove_versions "${@:3}"', 'remove',
      script, tree, ...words], { encoding: 'utf8' })
    assert.equal(ran.status, 0, ran.stderr)
    return readdirSync(tree).sort()
  }
  const python = (version) => `cpython-${version}-linux-x86_64-gnu`
  const kept = [python('3.1.9'), python('3.13.18'), '24.2.0', '240.1.0']
  for (const name of [...kept, '24.1.0', python('3.13.17')]) mkdirSync(join(tree, name))
  symlinkSync('24.2.0', join(tree, '24'))
  symlinkSync(python('3.13.18'), join(tree, '3.13'))
  assert.deepEqual(left('24'), [...kept, '24', '3.13', python('3.13.17')].sort())
  assert.deepEqual(left('3.13'), [...kept, '24', '3.13'].sort())
  assert.deepEqual(left('24', 'all'), ['240.1.0', '3.13', python('3.1.9'), python('3.13.18')].sort())
  assert.deepEqual(left('22', 'all').length, 4)
})

test('only a version of the named line is taken, and a refusal writes nothing', (t) => {
  const root = folder(t)
  const copy = join(root, 'run.sh')
  writeFileSync(copy, readFileSync(script, 'utf8').replace(/^RUNTIMES=.*$/m, `RUNTIMES="${root}/made"`))
  for (const words of [['node', '24', '22.1.0'], ['node', '24', '24.1.0;id'], ['node', '../x', '1.1.1'],
    ['python', '3.13', '3.1.3'], ['ruby', '3.4', '3.4.1'], ['remove', 'node', ''], ['clean', 'python', '3.13/..'], []]) {
    const ran = spawnSync('bash', [copy, ...words], { encoding: 'utf8' })
    assert.equal(ran.status, 1, words.join(' '))
    assert.match(ran.stderr, /^Name [^\n]+\.\n$/)
  }
  assert.deepEqual(readdirSync(join(root, 'made/node')), [])
})

test('the Python versions the panel offers are the ones of the pinned uv', () => {
  const rust = readFileSync(new URL('../rust/crates/xpanel-agent/src/language_runtimes.rs', import.meta.url), 'utf8')
  const lines = [...rust.matchAll(/\("(3\.\d+)", "[\d-]+", "[\d-]+", "([\d.]+)"\)/g)]
  assert.equal(lines.length, 7)
  for (const [, line, version] of lines) assert.ok(version.startsWith(`${line}.`), version)
  assert.match(readFileSync(script, 'utf8'), /^UV_VERSION="0\.14\.0"$/m)
})
