import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const cookies = {}
const send = async (method, path, body, headers = {}) => {
  const answer = await fetch(`http://127.0.0.1:${port}${path}`, {
    method, body, redirect: 'manual',
    headers: { origin: 'https://shop.test', referer: 'https://shop.test/', cookie: Object.entries(cookies).map(pair => pair.join('=')).join('; '), ...headers },
  })
  for (const line of answer.headers.getSetCookie()) {
    const [, name, value] = line.match(/^([^=]+)=([^;]*)/)
    cookies[name] = value
  }
  return { status: answer.status, text: await answer.text() }
}
const signIn = async password => {
  const page = await send('GET', '/login/')
  const token = page.text.match(/name="csrfmiddlewaretoken" value="([^"]+)"/)[1]
  return (await send('POST', '/login/', new URLSearchParams({ csrfmiddlewaretoken: token, username: 'admin', password }))).status
}

assert.equal((await send('GET', '/api/bookmarks/')).status, 401, 'the bookmarks are open to visitors')
assert.equal(await signIn('not the password'), 401)
assert.equal(await signIn(process.env.ADMIN_PASSWORD), 302, 'the sign-in was refused')
if (what === 'write') {
  const state = { url: 'https://example.com/kept', title: `Kept ${randomBytes(6).toString('hex')}` }
  const made = await send('POST', '/api/bookmarks/?disable_scraping', JSON.stringify({ ...state, tag_names: ['proof'] }), { 'content-type': 'application/json', 'x-csrftoken': cookies.ld_csrftoken })
  assert.equal(made.status, 201, made.text.slice(0, 300))
  writeFileSync(file, JSON.stringify(state))
} else {
  const state = JSON.parse(readFileSync(file, 'utf8'))
  const { results } = JSON.parse((await send('GET', '/api/bookmarks/?q=%23proof')).text)
  assert.deepEqual(results.map(({ url, title }) => ({ url, title })), [state])
}
