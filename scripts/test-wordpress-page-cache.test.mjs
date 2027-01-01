// The plugin that lets nginx keep a WordPress page: which answers it marks, under real PHP.
import test from 'node:test'
import assert from 'node:assert/strict'
import { copyFileSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const plugin = fileURLToPath(new URL('../rust/crates/xpanel-agent/src/wordpress_page_cache.php', import.meta.url))
const page = `<?php
define('ABSPATH', '/');
$hooks = [];
$case = $_SERVER['HTTP_X_CASE'] ?? '';
function add_action($name, $run) { global $hooks; $hooks[$name][] = $run; }
function home_url($path) { return "http://site.test$path"; }
foreach (['is_user_logged_in', 'is_404', 'is_search', 'is_preview', 'post_password_required'] as $name) {
    eval("function $name() { global \\$case; return \\$case === '$name'; }");
}
require __DIR__ . '/plugin.php';
foreach ($hooks['template_redirect'] as $run) { $run(); }
echo str_repeat('a', 9000);
if ($case === 'breaks') { no_such_function(); }
if ($case === 'kept out') { define('DONOTCACHEPAGE', true); }
if ($case === 'says no') { header('Cache-Control: no-cache'); }
if ($case === 'cookie') { setcookie('cart', '1'); }
`

test('a public page is kept for ten minutes, and nothing else', async (t) => {
  const folder = mkdtempSync(join(tmpdir(), 'page-cache-'))
  copyFileSync(plugin, join(folder, 'plugin.php'))
  writeFileSync(join(folder, 'index.php'), page)
  const php = spawn('php', ['-d', 'display_errors=0', '-d', 'output_buffering=4096', '-S', '127.0.0.1:0', '-t', folder])
  t.after(async () => {
    const ended = once(php, 'exit')
    php.kill()
    await ended
    rmSync(folder, { recursive: true })
  })
  let said = ''
  while (!/http:\/\/127\.0\.0\.1:\d+/.test(said)) said += (await once(php.stderr, 'data'))[0]
  const at = said.match(/http:\/\/127\.0\.0\.1:\d+/)[0]
  const kept = async (name, path = '/', method = 'GET') => {
    const answer = await fetch(at + path, { method, headers: { 'X-Case': name } })
    await answer.text()
    return answer.headers.get('x-accel-expires')
  }
  assert.equal(await kept(''), '600')
  assert.equal(await kept('', '/?color=red'), null)
  assert.equal(await kept('', '/', 'POST'), null)
  for (const name of ['is_user_logged_in', 'is_404', 'is_search', 'is_preview', 'post_password_required', 'breaks', 'kept out', 'says no', 'cookie']) {
    assert.equal(await kept(name), null, name)
  }
})
