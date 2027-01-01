// The application speaks Socket.IO only; this is its long-polling form, as a browser behind a strict proxy uses it.
import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const [what, port, file] = process.argv.slice(2)
const poll = async (session, body) => {
  const answer = await fetch(`http://127.0.0.1:${port}/socket.io/?EIO=4&transport=polling${session ? `&sid=${session}` : ''}`, { method: body ? 'POST' : 'GET', body, headers: { origin: 'https://shop.test' } })
  const text = await answer.text()
  assert(answer.ok, `socket.io: ${answer.status} ${text.slice(0, 200)}`)
  return text.split('\x1e')
}
const { sid } = JSON.parse((await poll())[0].slice(1))
await poll(sid, '40')
let last = 0
const emit = async (...words) => {
  const number = last++
  await poll(sid, `42${number}${JSON.stringify(words)}`)
  for (;;) {
    for (const packet of await poll(sid)) {
      if (packet === '2') await poll(sid, '3')
      if (packet.startsWith(`43${number}[`)) return JSON.parse(packet.slice(packet.indexOf('[')))[0]
    }
  }
}
const good = async (...words) => {
  const answer = await emit(...words)
  assert(answer.ok, `${words[0]}: ${answer.msg}`)
  return answer
}

if (what === 'write') {
  const state = { username: 'manager', password: `Aa1-${randomBytes(12).toString('hex')}`, name: `Kept ${randomBytes(6).toString('hex')}` }
  assert.equal(await emit('needSetup'), true)
  await good('setup', state.username, state.password)
  await good('login', { username: state.username, password: state.password })
  const { monitorID } = await good('add', {
    type: 'http', name: state.name, url: 'http://127.0.0.1:3001/dashboard', method: 'GET', interval: 20, retryInterval: 20, timeout: 16, maxretries: 0,
    accepted_statuscodes: ['200-299'], notificationIDList: {}, conditions: [], kafkaProducerBrokers: [], kafkaProducerSaslOptions: { mechanism: 'None' }, rabbitmqNodes: [],
  })
  state.monitor = monitorID
  writeFileSync(file, JSON.stringify(state))
}
const state = JSON.parse(readFileSync(file, 'utf8'))
assert.equal(await emit('needSetup'), false, 'the administrator is gone')
assert.equal((await emit('setup', 'visitor', `Aa1-${randomBytes(12).toString('hex')}`)).ok, false, 'a visitor made an account')
assert.equal((await emit('login', { username: state.username, password: 'wrong' })).ok, false)
await good('login', { username: state.username, password: state.password })
assert.equal((await good('getMonitor', state.monitor)).monitor.name, state.name)
for (let left = 40; ; left--) {
  const { data } = await good('getMonitorBeats', state.monitor, 24)
  if (data.at(-1)?.status === 1) break
  assert(left, `the monitor did not see the page: ${JSON.stringify(data.at(-1))}`)
  await new Promise(done => setTimeout(done, 1000))
}
process.exit(0)
