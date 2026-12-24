import test from 'node:test'
import assert from 'node:assert/strict'
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

test('release staging isolates its cache, remaps paths and rejects a leaked path', { skip: process.platform !== 'linux' }, t => {
  const root = mkdtempSync(join(tmpdir(), 'release staging-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const scripts = join(root, 'scripts')
  mkdirSync(scripts)
  const build = join(scripts, 'build-release-binaries.sh')
  copyFileSync(fileURLToPath(new URL('./build-release-binaries.sh', import.meta.url)), build)
  writeFileSync(join(root, '.zig-version'), 'test')
  const stub = (name, body) => writeFileSync(join(scripts, name), '#!/bin/bash\nset -eu\n' + body + '\n', { mode: 0o755 })
  stub('zig', 'echo test')
  stub('cargo-zigbuild', 'exit 1')
  stub('objdump', 'echo GLIBC_2.28')
  stub('strip', 'test -f "$1"')
  stub('cargo', `
    [[ "$1" = zigbuild && "\${!#}" = "$CARGO_TARGET_DIR" ]]
    [[ "$CARGO_ENCODED_RUSTFLAGS" = "$EXPECTED" ]]
    out="$CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release"
    mkdir -p "$out"
    for binary in $(sed -n '/^BINARIES=(/,/)/p' scripts/build-release-binaries.sh | grep -oE 'xpanel-[a-z-]+'); do
      printf '%s' "$PAYLOAD" > "$out/$binary"
    done
    printf '%s' "$PAYLOAD" > "$out/libmod_xpanel_https.so"`)
  const run = (payload, flags) => spawnSync('bash', [build], {
    cwd: root, encoding: 'utf8',
    env: { ...process.env, PATH: scripts + ':' + process.env.PATH, HOME: join(root, 'user home'),
      CARGO_TARGET_DIR: join(root, 'private cache'), RUSTFLAGS: '-C debuginfo=0',
      EXPECTED: ['-C', 'debuginfo=0', '--remap-path-prefix=' + root + '/user home=/build',
        '--remap-path-prefix=' + root + '=/src'].join('\x1f'), PAYLOAD: payload, CARGO_ENCODED_RUSTFLAGS: flags },
  })
  const clean = run('clean', undefined)
  assert.equal(clean.status, 0, clean.stderr)
  assert.ok(existsSync(join(root, 'rust/bin/xpanel-mcp')))
  assert.ok(existsSync(join(root, 'rust/bin/mod_xpanel_https.so')))
  const leak = run(root + '/private.rs', '-C\x1fdebuginfo=0')
  assert.equal(leak.status, 1)
  assert.match(leak.stderr, /contains a local build path/)
})
