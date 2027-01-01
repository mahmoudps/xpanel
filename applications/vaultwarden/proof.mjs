// Does what a Bitwarden app does: the server only ever sees what was encrypted here.
import assert from 'node:assert/strict'
import { createCipheriv, createDecipheriv, createHmac, generateKeyPairSync, pbkdf2Sync, randomBytes, randomUUID } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const send = async (path, body, headers = {}) => {
  const form = body instanceof URLSearchParams
  const answer = await fetch(`http://127.0.0.1:${port}${path}`, {
    method: body ? 'POST' : 'GET', redirect: 'manual', body: form || !body ? body : JSON.stringify(body),
    headers: { 'bitwarden-client-version': '2026.12.0', ...(body && !form && { 'content-type': 'application/json' }), ...headers },
  })
  const text = await answer.text()
  return { ok: answer.ok, status: answer.status, headers: answer.headers, text, json: () => JSON.parse(text) }
}
const good = async (...words) => {
  const answer = await send(...words)
  assert(answer.ok, `${words[0]}: ${answer.status} ${answer.text.slice(0, 400)}`)
  return answer
}
const close = (key, clear) => {
  const iv = randomBytes(16)
  const cipher = createCipheriv('aes-256-cbc', key.subarray(0, 32), iv)
  const body = Buffer.concat([cipher.update(clear), cipher.final()])
  return `2.${[iv, body, createHmac('sha256', key.subarray(32)).update(iv).update(body).digest()].map(part => part.toString('base64')).join('|')}`
}
const open = (key, words) => {
  const [iv, body, mac] = words.slice(2).split('|').map(part => Buffer.from(part, 'base64'))
  assert.deepEqual(createHmac('sha256', key.subarray(32)).update(iv).update(body).digest(), mac)
  const cipher = createDecipheriv('aes-256-cbc', key.subarray(0, 32), iv)
  return Buffer.concat([cipher.update(body), cipher.final()])
}
const kdfIterations = 600000
const keys = ({ email, password }) => {
  const master = pbkdf2Sync(password, email, kdfIterations, 32, 'sha256')
  const half = name => createHmac('sha256', master).update(name).update(Buffer.from([1])).digest()
  return { stretched: Buffer.concat([half('enc'), half('mac')]), hash: pbkdf2Sync(master, password, 1, 32, 'sha256').toString('base64') }
}
const signIn = async (person, hash) => good('/identity/connect/token', new URLSearchParams({
  grant_type: 'password', username: person.email, password: hash, scope: 'api offline_access', client_id: 'web',
  device_type: '9', device_identifier: person.device, device_name: 'proof',
})).then(answer => answer.json())

const refused = await send('/identity/accounts/register/send-verification-email', { email: 'visitor@example.com', name: 'Visitor' })
assert.equal(refused.ok, false, 'visitors can register')

if (what === 'write') {
  const state = { email: 'manager@example.com', password: randomBytes(12).toString('hex'), device: randomUUID(), kept: `Kept ${randomBytes(6).toString('hex')}` }
  const admin = await good('/admin', new URLSearchParams({ token: process.env.ADMIN_TOKEN }))
  const cookie = admin.headers.getSetCookie()[0].split(';')[0]
  await good('/admin/invite', { email: state.email }, { cookie })
  const emailVerificationToken = (await good('/identity/accounts/register/send-verification-email', { email: state.email, name: 'Manager' })).text
  const { stretched, hash } = keys(state)
  const own = randomBytes(64)
  const pair = generateKeyPairSync('rsa', { modulusLength: 2048, publicKeyEncoding: { type: 'spki', format: 'der' }, privateKeyEncoding: { type: 'pkcs8', format: 'der' } })
  await good('/identity/accounts/register/finish', {
    email: state.email, emailVerificationToken, kdf: 0, kdfIterations, masterPasswordHash: hash, userSymmetricKey: close(stretched, own),
    userAsymmetricKeys: { publicKey: pair.publicKey.toString('base64'), encryptedPrivateKey: close(own, pair.privateKey) },
  })
  const session = await signIn(state, hash)
  const login = { username: close(own, 'someone'), password: close(own, state.kept) }
  const headers = { authorization: `Bearer ${session.access_token}` }
  const { id } = (await good('/api/accounts/profile', null, headers)).json()
  await good('/api/ciphers', { type: 1, name: close(own, 'Proof'), login, encryptedFor: id }, headers)
  writeFileSync(file, JSON.stringify(state))
} else {
  const state = JSON.parse(readFileSync(file, 'utf8'))
  const { stretched, hash } = keys(state)
  const session = await signIn(state, hash)
  const own = open(stretched, session.Key)
  const { ciphers } = (await good('/api/sync', null, { authorization: `Bearer ${session.access_token}` })).json()
  assert.deepEqual(ciphers.map(one => open(own, one.login.password).toString()), [state.kept])
}
