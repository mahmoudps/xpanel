import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const send = async (method, path, body, headers = {}) => {
  const answer = await fetch(`http://127.0.0.1:${port}${path}`, { method, body, redirect: 'manual', headers: { origin: 'https://shop.test', ...headers } })
  return { ok: answer.ok, status: answer.status, text: await answer.text() }
}
const api = async (state, method, path, body) => {
  const answer = await send(method, `/api/v1${path}`, body && JSON.stringify(body), { 'content-type': 'application/json', authorization: `Basic ${btoa(`${state.username}:${state.password}`)}` })
  assert(answer.ok, `${method} ${path}: ${answer.status} ${answer.text.slice(0, 300)}`)
  return JSON.parse(answer.text)
}

if (what === 'write') {
  const state = { username: 'manager', password: randomBytes(12).toString('hex'), content: `Kept ${randomBytes(6).toString('hex')}` }
  // The installation page as the browser sends it: what it was filled with, and the administrator.
  const page = (await send('GET', '/')).text
  const form = new URLSearchParams()
  const plain = words => words.replace(/&#34;/g, '"').replace(/&#39;/g, "'").replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&amp;/g, '&')
  for (const [input] of page.matchAll(/<input[^>]*>/g)) {
    const part = name => input.match(new RegExp(`\\s${name}="([^"]*)"`))?.[1]
    if (!part('name') || (part('type') === 'checkbox' && !/\schecked/.test(input))) continue
    form.set(part('name'), plain(part('value') ?? (part('type') === 'checkbox' ? 'on' : '')))
  }
  form.set('db_type', 'sqlite3')
  assert.equal(form.get('app_url'), 'https://shop.test/')
  assert.equal(form.get('disable_registration'), 'on')
  for (const [name, value] of Object.entries({ admin_name: state.username, admin_email: 'manager@example.com', admin_passwd: state.password, admin_confirm_passwd: state.password })) form.set(name, value)
  const answer = await send('POST', '/', form)
  assert(answer.status < 400, `the installation answered ${answer.status}: ${answer.text.match(/flash-error[^]*?<\/div>/)?.[0] ?? answer.text.slice(0, 300)}`)
  for (let left = 60; ; left--) {
    if ((await send('GET', '/api/healthz').catch(() => ({}))).ok) break
    assert(left, `Gitea did not start after the installation: ${answer.text.match(/flash-error[^]*?<\/div>/)?.[0]}`)
    await new Promise(done => setTimeout(done, 1000))
  }
  await api(state, 'POST', '/user/repos', { name: 'kept', private: true, auto_init: true })
  await api(state, 'POST', '/repos/manager/kept/contents/kept.txt', { content: btoa(state.content), message: 'Keep this' })
  writeFileSync(file, JSON.stringify(state))
}
const state = JSON.parse(readFileSync(file, 'utf8'))
const kept = await api(state, 'GET', '/repos/manager/kept/contents/kept.txt')
assert.equal(atob(kept.content), state.content)
assert(kept.html_url.startsWith('https://shop.test/manager/kept/'), kept.html_url)
assert.equal((await send('GET', '/api/v1/repos/manager/kept')).status, 404, 'a private repository is open to visitors')
const visitor = new URLSearchParams({ user_name: 'visitor', email: 'visitor@example.com', password: 'a-visitor-1', retype: 'a-visitor-1' })
assert.equal((await send('POST', '/user/sign_up', visitor)).status, 403, 'registration is open')
