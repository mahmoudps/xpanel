import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const send = async (method, path, body, headers = {}) => {
  const answer = await fetch(`http://127.0.0.1:${port}${path}`, { method, headers: { 'content-type': 'application/json', ...headers }, body: body && JSON.stringify(body) })
  return { ok: answer.ok, status: answer.status, text: await answer.text() }
}
const call = async (method, path, body, token) => {
  const answer = await send(method, path, body, token && { authorization: `Bearer ${token}` })
  assert(answer.ok, `${method} ${path}: ${answer.status} ${answer.text.slice(0, 300)}`)
  return JSON.parse(answer.text)
}
const signIn = password => call('POST', '/api/auth/login', { username: 'admin', password }).then(answer => answer.token)

if (what === 'write') {
  const state = { password: randomBytes(12).toString('hex'), name: `Kept ${randomBytes(6).toString('hex')}` }
  await call('POST', '/api/me/password', { currentPassword: 'umami', newPassword: state.password }, await signIn('umami'))
  const token = await signIn(state.password)
  state.site = (await call('POST', '/api/websites', { name: state.name, domain: 'example.com' }, token)).id
  const visit = { type: 'event', payload: { website: state.site, hostname: 'example.com', language: 'en-US', screen: '1280x800', title: 'Kept page', url: '/kept', referrer: '' } }
  const counted = await send('POST', '/api/send', visit, { 'user-agent': 'Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0' })
  assert(counted.ok, counted.text)
  writeFileSync(file, JSON.stringify(state))
}
const state = JSON.parse(readFileSync(file, 'utf8'))
assert.equal((await send('POST', '/api/auth/login', { username: 'admin', password: 'umami' })).status, 401, 'the first password still works')
const token = await signIn(state.password)
assert.equal((await call('GET', `/api/websites/${state.site}`, null, token)).name, state.name)
const now = Date.now()
const stats = await call('GET', `/api/websites/${state.site}/stats?startAt=${now - 86400000}&endAt=${now}`, null, token)
assert.equal(Number(stats.pageviews?.value ?? stats.pageviews), 1, `the visit is not counted: ${JSON.stringify(stats)}`)
