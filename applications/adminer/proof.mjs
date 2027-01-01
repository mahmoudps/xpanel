// It has no data and no users: what is proved is the form, the release, and that a sign-in goes out to the named server.
import assert from 'node:assert/strict'
import { writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const address = `http://127.0.0.1:${port}`
for (const driver of ['server', 'pgsql']) {
  const cookies = {}
  const send = async (path, body) => {
    const answer = await fetch(new URL(path, address), { method: body ? 'POST' : 'GET', body, redirect: 'manual', headers: { cookie: Object.entries(cookies).map(pair => pair.join('=')).join('; ') } })
    for (const line of answer.headers.getSetCookie()) {
      const [, name, value] = line.match(/^([^=]+)=([^;]*)/)
      cookies[name] = value
    }
    return { status: answer.status, location: answer.headers.get('location'), text: await answer.text() }
  }
  const { text } = await send('/')
  assert(text.includes('auth[password]'), 'no sign-in form')
  assert(text.includes(process.env.VERSION), `the page does not name version ${process.env.VERSION}`)
  const token = text.match(/name=["']token["'] value=["']([^"']+)/)[1]
  const sent = await send('/', new URLSearchParams({ 'auth[driver]': driver, 'auth[server]': '127.0.0.1:3999', 'auth[username]': 'proof', 'auth[password]': 'proof', 'auth[db]': '', token }))
  assert(sent.location, `the form answered ${sent.status}`)
  const refused = (await send(sent.location)).text
  assert(/connection refused/i.test(refused), `${driver}: ${refused.match(/class=.error.>[^]*?</)?.[0] ?? refused.slice(0, 300)}`)
}
if (what === 'write') writeFileSync(file, '{}')
