import assert from 'node:assert/strict'
import { randomBytes, randomUUID } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const send = (method, path, body, headers = {}) => fetch(`http://127.0.0.1:${port}${path}`, {
  method, headers: { 'content-type': 'application/json', ...headers }, body: body && (Buffer.isBuffer(body) ? body : JSON.stringify(body)),
})
const call = async (...words) => {
  const answer = await send(...words)
  const text = await answer.text()
  assert(answer.ok, `${words[1]}: ${answer.status} ${text.slice(0, 300)}`)
  return JSON.parse(text)
}

if (what === 'write') {
  const state = { password: randomBytes(12).toString('hex'), budget: randomUUID(), name: `Kept ${randomBytes(6).toString('hex')}`, content: randomBytes(4096).toString('base64') }
  assert.equal((await call('GET', '/account/needs-bootstrap')).data.bootstrapped, false)
  await call('POST', '/account/bootstrap', { password: state.password })
  const { token } = (await call('POST', '/account/login', { password: state.password })).data
  await call('POST', '/sync/upload-user-file', Buffer.from(state.content, 'base64'), {
    'content-type': 'application/encrypted-file', 'x-actual-token': token, 'x-actual-file-id': state.budget, 'x-actual-name': encodeURIComponent(state.name), 'x-actual-format': '2',
  })
  writeFileSync(file, JSON.stringify(state))
}
const state = JSON.parse(readFileSync(file, 'utf8'))
assert.equal((await send('POST', '/account/bootstrap', { password: 'a visitor' })).ok, false, 'a visitor set a new password')
assert.equal((await send('POST', '/account/login', { password: 'wrong' })).ok, false)
const { token } = (await call('POST', '/account/login', { password: state.password })).data
const { data } = await call('GET', '/sync/list-user-files', null, { 'x-actual-token': token })
assert.deepEqual(data.map(one => [one.fileId, one.name]), [[state.budget, state.name]])
const kept = await send('GET', '/sync/download-user-file', null, { 'x-actual-token': token, 'x-actual-file-id': state.budget })
assert.equal(Buffer.from(await kept.arrayBuffer()).toString('base64'), state.content)
