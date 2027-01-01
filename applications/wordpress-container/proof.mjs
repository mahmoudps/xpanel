import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const cookies = { wordpress_test_cookie: 'WP%20Cookie%20check' }
const send = async (method, path, body, headers = {}) => {
  const answer = await fetch(`http://127.0.0.1:${port}${path}`, { method, body, redirect: 'manual', headers: { cookie: Object.entries(cookies).map(pair => pair.join('=')).join('; '), ...headers } })
  for (const line of answer.headers.getSetCookie()) {
    const [, name, value] = line.match(/^([^=]+)=([^;]*)/)
    cookies[name] = value
  }
  return { status: answer.status, text: await answer.text() }
}
const signIn = async pwd => {
  const { status } = await send('POST', '/wp-login.php', new URLSearchParams({ log: 'manager', pwd, testcookie: '1' }))
  return status === 302
}

if (what === 'write') {
  const state = { password: `Aa1-${randomBytes(12).toString('hex')}`, title: `Kept ${randomBytes(6).toString('hex')}` }
  const made = await send('POST', '/wp-admin/install.php?step=2', new URLSearchParams({
    weblog_title: 'Proof', user_name: 'manager', admin_password: state.password, admin_password2: state.password, admin_email: 'manager@example.com', blog_public: '0', language: '',
  }))
  assert(made.text.includes('wp-login.php'), made.text.slice(-600))
  assert(await signIn(state.password), 'the sign-in was refused')
  const { text: nonce } = await send('GET', '/wp-admin/admin-ajax.php?action=rest-nonce')
  const post = await send('POST', '/?rest_route=/wp/v2/posts', JSON.stringify({ title: state.title, content: 'Kept words', status: 'publish', slug: 'kept' }), { 'content-type': 'application/json', 'x-wp-nonce': nonce })
  assert.equal(post.status, 201, post.text.slice(0, 400))
  assert(JSON.parse(post.text).link.startsWith('https://shop.test/'))
  writeFileSync(file, JSON.stringify(state))
}
const state = JSON.parse(readFileSync(file, 'utf8'))
// What the administrator is led to after an update that changed the database.
await send('GET', '/wp-admin/upgrade.php?step=1')
assert.equal(await signIn('wrong'), false)
assert(await signIn(state.password), 'the sign-in was refused')
assert((await send('GET', '/?name=kept')).text.includes(state.title), 'the post is not on the site')
const { status, text } = await send('GET', '/wp-admin/')
assert.equal(status, 200, 'the administration does not open')
assert(text.includes(`version-${process.env.VERSION.replaceAll('.', '-')}`), `this is not version ${process.env.VERSION}: ${text.match(/version-[\d-]+/)}`)
