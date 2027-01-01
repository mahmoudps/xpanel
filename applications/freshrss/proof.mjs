// The content goes through the Google Reader API, which the phone apps use; the administrator signs in on the page.
import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const send = async (path, body, token) => {
  const answer = await fetch(`http://127.0.0.1:${port}/api/greader.php${path}`, { method: body ? 'POST' : 'GET', body, headers: token ? { authorization: `GoogleLogin auth=${token}` } : {} })
  return { ok: answer.ok, status: answer.status, text: await answer.text() }
}
const good = async (...words) => {
  const answer = await send(...words)
  assert(answer.ok, `${words[0]}: ${answer.status} ${answer.text.slice(0, 300)}`)
  return answer.text
}
const signIn = Passwd => send('/accounts/ClientLogin', new URLSearchParams({ Email: 'admin', Passwd }))

const signInOnPage = async passwordPlain => {
  const cookies = {}
  const visit = async (path, body) => {
    const answer = await fetch(`http://127.0.0.1:${port}${path}`, { method: body ? 'POST' : 'GET', body, redirect: 'manual', headers: { cookie: Object.entries(cookies).map(pair => pair.join('=')).join('; ') } })
    for (const line of answer.headers.getSetCookie()) {
      const [, name, value] = line.match(/^([^=]+)=([^;]*)/)
      cookies[name] = value
    }
    return answer.text()
  }
  const _csrf = (await visit('/i/?c=auth&a=login')).match(/name="_csrf" value="([^"]+)"/)[1]
  await visit('/i/?c=auth&a=login', new URLSearchParams({ _csrf, username: 'admin', passwordPlain }))
  return (await visit('/i/')).includes('c=auth&amp;a=logout')
}

assert.equal(await signInOnPage('wrong'), false)
assert(await signInOnPage(process.env.ADMIN_PASSWORD), 'the administrator cannot sign in on the page')
assert.equal((await signIn('wrong')).ok, false)
assert.equal((await send('/reader/api/0/subscription/list?output=json')).ok, false, 'the feeds are open to visitors')
const signedIn = await signIn(process.env.API_PASSWORD)
assert(signedIn.ok, `the sign-in was refused: ${signedIn.text}`)
const token = signedIn.text.match(/^Auth=(.+)$/m)[1]
if (what === 'write') {
  const state = { title: `Kept ${randomBytes(6).toString('hex')}`, url: 'https://example.com/feed.xml' }
  await good('/reader/api/0/subscription/import', `<?xml version="1.0" encoding="UTF-8"?><opml version="2.0"><head><title>Proof</title></head><body><outline text="Proof"><outline type="rss" text="${state.title}" xmlUrl="${state.url}"/></outline></body></opml>`, token)
  writeFileSync(file, JSON.stringify(state))
}
const state = JSON.parse(readFileSync(file, 'utf8'))
const { subscriptions } = JSON.parse(await good('/reader/api/0/subscription/list?output=json', null, token))
const kept = subscriptions.find(one => one.url === state.url)
assert.equal(kept?.title, state.title)
assert.equal(kept.categories[0].label, 'Proof')
