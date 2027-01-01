import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
let cookie = ''
const send = async (method, path, body) => {
  const answer = await fetch(`http://127.0.0.1:${port}${path}`, { method, redirect: 'manual', headers: { 'content-type': 'application/json', origin: 'https://shop.test', cookie }, body: body && JSON.stringify(body) })
  const given = answer.headers.getSetCookie().find(line => line.startsWith('ghost-admin-api-session='))
  if (given) cookie = given.split(';')[0]
  return { ok: answer.ok, status: answer.status, text: await answer.text() }
}
const good = async (...words) => {
  const answer = await send(...words)
  assert(answer.ok, `${words[0]} ${words[1]}: ${answer.status} ${answer.text.slice(0, 400)}`)
  return answer.text
}
const api = '/ghost/api/admin'
const owner = (email, password) => ({ setup: [{ name: 'Manager', email, password, blogTitle: 'Proof' }] })

if (what === 'write') {
  const state = { username: 'manager@example.com', password: randomBytes(12).toString('hex'), title: `Kept ${randomBytes(6).toString('hex')}` }
  await good('POST', `${api}/authentication/setup/`, owner(state.username, state.password))
  await good('POST', `${api}/session/`, { username: state.username, password: state.password })
  const { posts: [post] } = JSON.parse(await good('POST', `${api}/posts/?source=html`, { posts: [{ title: state.title, html: '<p>Kept words</p>', status: 'published', slug: 'kept' }] }))
  state.post = post.id
  assert(post.url.startsWith('https://shop.test/'), post.url)
  writeFileSync(file, JSON.stringify(state))
}
const state = JSON.parse(readFileSync(file, 'utf8'))
cookie = ''
assert.equal((await send('GET', `${api}/posts/${state.post}/`)).ok, false, 'the administration is open to visitors')
assert.equal((await send('POST', `${api}/authentication/setup/`, owner('visitor@example.com', 'a-visitor-1234'))).ok, false, 'a visitor became the owner')
await good('POST', `${api}/session/`, { username: state.username, password: state.password })
assert.equal(JSON.parse(await good('GET', `${api}/posts/${state.post}/`)).posts[0].title, state.title)
const page = await good('GET', '/kept/')
assert(page.includes(state.title) && page.includes('Kept words'), 'the post is not on the site')
