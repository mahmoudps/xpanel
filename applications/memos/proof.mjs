import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const send = (method, path, body, token) => fetch(`http://127.0.0.1:${port}${path}`, {
  method, headers: { 'content-type': 'application/json', ...(token && { authorization: `Bearer ${token}` }) }, body: body && JSON.stringify(body),
})
const call = async (...words) => {
  const answer = await send(...words)
  const text = await answer.text()
  assert(answer.ok, `${words[0]} ${words[1]}: ${answer.status} ${text.slice(0, 300)}`)
  return JSON.parse(text)
}
const signIn = async (username, password) => (await call('POST', '/api/auth/signin', { passwordCredentials: { username, password } })).accessToken

if (what === 'write') {
  const state = { username: 'manager', password: randomBytes(12).toString('hex'), words: `Kept words ${randomBytes(6).toString('hex')}` }
  const first = await call('POST', '/api/users', { username: state.username, password: state.password })
  assert.equal(first.role, 'ADMIN')
  const token = await signIn(state.username, state.password)
  state.memo = (await call('POST', '/api/memos', { content: state.words, visibility: 'PRIVATE' }, token)).name
  const setting = 'instance/settings/GENERAL'
  await call('PATCH', `/api/${setting}`, { name: setting, generalSetting: { disallowUserRegistration: true } }, token)
  writeFileSync(file, JSON.stringify(state))
} else {
  const state = JSON.parse(readFileSync(file, 'utf8'))
  const token = await signIn(state.username, state.password)
  assert.equal((await call('GET', `/api/${state.memo}`, null, token)).content, state.words)
  assert.equal((await send('GET', `/api/${state.memo}`)).ok, false, 'a private note is open to visitors')
}
assert.equal((await send('POST', '/api/users', { username: 'visitor', password: 'a-visitor-1' })).ok, false, 'registration is still open')
