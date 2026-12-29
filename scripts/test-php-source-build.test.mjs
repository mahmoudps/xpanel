import test from 'node:test'
import assert from 'node:assert/strict'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const script = fileURLToPath(new URL('./php-source/build.sh', import.meta.url))
const text = readFileSync(script, 'utf8')
const linux = { skip: process.platform !== 'linux' }

// The steps of the build with stand-ins for what takes minutes; `steps` replaces some of them.
function build(root, steps = '', free = 4096) {
  writeFileSync(join(root, 'meminfo'), `MemTotal: 8388608 kB\nMemAvailable: ${free * 1024} kB\nSwapFree: 0 kB\n`)
  return spawnSync('bash', ['-c', `set -euo pipefail
umask 022
die() { echo "$*" >&2; exit 1; }
source "$1"
EL_SOURCE_BUILD_DIR="$2/builds"
PHP_MEMINFO="$2/meminfo"
install() { mkdir -p -- "\${@: -1}"; }
php_layout() { PHP_PACKAGE=php5.4-fpm; }
df() { printf 'Filesystem 1M-blocks Used Available\\nx 1 1 99999\\n'; }
fetch_php_sources() { echo sources > "$1/sources"; }
patch_php_sources() { :; }
build_pcre() { :; }
write_build_helpers() { :; }
configure_php() { :; }
compile_php() { [[ "$(ls "$1")" == sources ]] || die "an earlier build is in the way"; }
stage_php() { :; }
assert_php_runs() { :; }
pack_deb() { echo package > "$2"; }
${steps}
build_php
`, 'build', script, root], { encoding: 'utf8' })
}

function folder(t) {
  const root = mkdtempSync(join(tmpdir(), 'xpanel-php-source-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  return root
}

test('a server without the memory for it is left alone', linux, (t) => {
  const root = folder(t)
  const refused = build(root, 'fetch_php_sources() { echo fetched >&2; }', 100)
  assert.equal(refused.status, 1)
  assert.match(refused.stderr, /^PHP 5\.4 needs \d+ MB of free memory to build and this server has 100 MB\.$/m)
  assert.doesNotMatch(refused.stderr, /fetched/)
  assert.deepEqual(readdirSync(join(root, 'builds')), ['.php.lock'])
})

test('the build folder does not take over the group bit of the folder above it', linux, (t) => {
  const root = folder(t)
  mkdirSync(join(root, 'builds'))
  chmodSync(join(root, 'builds'), 0o2775)
  const built = build(root, 'pack_deb() { mkdir "$1/DEBIAN"; stat -c %a "$1" "$1/DEBIAN" > "$2"; }')
  assert.equal(built.status, 0, built.stderr)
  assert.match(readFileSync(join(root, 'builds/php5.4-fpm.deb'), 'utf8'), /^700\n7[57]5\n$/)
})

test('only a whole build leaves a package, and one that ends early leaves nothing behind', linux, (t) => {
  const root = folder(t)
  const left = () => readdirSync(join(root, 'builds')).sort()
  for (const end of ['die "the compiler failed"', 'kill -TERM $$; sleep 5', 'kill -KILL $$']) {
    assert.notEqual(build(root, `compile_php() { ${end}; }`).status, 0, end)
    // What no program can clean up behind itself is removed by the next run.
    assert.deepEqual(left(), end.includes('KILL') ? ['.php', '.php.lock'] : ['.php.lock'], end)
  }
  const whole = build(root)
  assert.equal(whole.status, 0, whole.stderr)
  assert.deepEqual(left(), ['.php.lock', 'php5.4-fpm.deb'])
})

test('the built programs are asked without the settings of a version that was removed', linux, (t) => {
  const root = folder(t)
  const asked = (last) => {
    rmSync(join(root, 'build'), { recursive: true, force: true })
    mkdirSync(join(root, 'build/root/modules'), { recursive: true })
    writeFileSync(join(root, 'build/root/modules/gd.so'), '')
    const program = `#!/bin/sh
case " $* " in
  *" -m "*) echo "$MODULES" ;;
  *" -n "*) [ -n "$PHP_INI_SCAN_DIR" ] && echo "PHP 5.4.45 (cli)" ;;
  *) echo "Failed loading /usr/lib/php/20100525/opcache.so"; echo "PHP 5.4.45 (cli)" ;;
esac
`
    for (const [name, body] of Object.entries({ cli: program, fpm: last ?? program })) {
      writeFileSync(join(root, 'build/root', name), body, { mode: 0o755 })
    }
    return spawnSync('bash', ['-c', `set -euo pipefail
die() { echo "$*" >&2; exit 1; }
source "$1"
readelf() { :; }
PHP_CLI=/cli PHP_FPM=/fpm PHP_MODULE_DIR=/modules
export MODULES="$(printf '%s\n' openssl pcre 'Zend OPcache' "\${PHP_MODULES[@]}")"
assert_php_runs "$2/build"
`, 'asked', script, root], { encoding: 'utf8' })
  }
  const whole = asked()
  assert.equal(whole.status, 0, whole.stderr)
  const broken = asked('#!/bin/sh\necho "error while loading shared libraries"\nexit 127\n')
  assert.equal(broken.status, 1)
  assert.match(broken.stderr, /^\/fpm was built but does not run: error while loading shared libraries$/m)
})

test('a second build does not start beside the first one', linux, (t) => {
  const root = folder(t)
  const inner = build(root, `compile_php() { (exec 9>&-; build_php) || echo refused; }`)
  assert.equal(inner.status, 0, inner.stderr)
  assert.match(inner.stdout, /^refused$/m)
  assert.match(inner.stderr, /^PHP 5\.4 is being built already\.$/m)
})

test('a source with another digest is not unpacked', linux, (t) => {
  const root = folder(t)
  const bin = join(root, 'bin')
  mkdirSync(bin)
  mkdirSync(join(root, 'php'))
  writeFileSync(join(bin, 'curl'), '#!/bin/sh\nfor out; do case "$before" in -o) echo other > "$out" ;; esac; before="$out"; done\n')
  writeFileSync(join(bin, 'tar'), `#!/bin/sh\ntouch ${root}/unpacked\n`)
  for (const name of ['curl', 'tar']) chmodSync(join(bin, name), 0o755)
  const run = spawnSync('bash', ['-c', 'source "$1"; sleep() { :; }; fetch_el_source "$PHP_URL" "$PHP_SHA256" "$2/php"', 'fetch', script, root],
    { encoding: 'utf8', env: { ...process.env, PATH: `${bin}:${process.env.PATH}` } })
  assert.notEqual(run.status, 0)
  assert.ok(existsSync(join(root, 'php', 'source.tar')) && !existsSync(join(root, 'unpacked')))
})

test('the list of the sources names what the build fetches and every change it applies', () => {
  const list = readFileSync(new URL('./php-source/SOURCES.md', import.meta.url), 'utf8')
  const digests = [...text.matchAll(/^\w+_SHA256="([0-9a-f]{64})"$/gm)].map(m => m[1])
  assert.equal(digests.length, 4)
  const files = [...text.matchAll(/^\w+_URL="https:.*\/([^/"]+)"$/gm)].map(m => m[1])
  assert.equal(files.length, 4)
  for (const pin of [...digests, ...files]) assert.ok(list.includes(pin), pin)
  const folder = readdirSync(new URL('./php-source/', import.meta.url))
  for (const name of folder.filter(name => name.endsWith('.patch'))) {
    assert.ok(list.includes(name) && text.includes(name.replace('.patch', '')), name)
  }
})
