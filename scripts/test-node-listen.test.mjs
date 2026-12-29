import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { request } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'

const source = await readFile(new URL('../rust/crates/xpanel-agent/src/account_runtime.rs', import.meta.url), 'utf8')
const shim = /const NODE_LISTEN: &str = r#"([\s\S]*?)"#;/.exec(source)?.[1]

const answer = (name) => `http.createServer((_, res) => res.end('${name}'))`

for (const [what, program, others] of [
  ['a port of its own', `${answer('site')}.listen(3000, '0.0.0.0', () => console.log('ready'))`],
  ['PORT itself', `${answer('site')}.listen(process.env.PORT, () => console.log('ready'))`],
  ['a second port after the first', `${answer('site')}.listen({ port: 3000 }, () => ${answer('metrics')}.listen(9090, () => console.log('ready')))`, 'metrics'],
  ['PORT after another port', `${answer('metrics')}.listen(9090, () => ${answer('site')}.listen(process.env.PORT, () => setTimeout(() => console.log('ready'), 100)))`, 'metrics'],
  ['a try of its port before', `const probe = ${answer('probe')}.listen(3000, () => probe.close(() => ${answer('site')}.listen(3000, () => console.log('ready'))))`],
]) {
  test(`visitors of a program with ${what} reach its site`, async (t) => {
    const dir = await mkdtemp(join(tmpdir(), 'xpanel-listen-'))
    t.after(() => rm(dir, { recursive: true }))
    await writeFile(join(dir, 'listen.cjs'), shim)
    await writeFile(join(dir, 'app.cjs'), `const http = require('http');\n${program};\nsetTimeout(() => {}, 20000)`)
    const socketPath = join(dir, 'app.sock')
    const app = spawn(process.execPath, ['--require', join(dir, 'listen.cjs'), join(dir, 'app.cjs')], { env: { PORT: socketPath }, stdio: ['ignore', 'pipe', 'inherit'] })
    t.after(() => app.kill())
    await new Promise((done, failed) => {
      app.stdout.once('data', done)
      app.once('exit', (code) => failed(new Error(`the program ended with ${code}`)))
    })
    const ask = (at) => new Promise((done, failed) => {
      request({ socketPath: at }, (res) => res.setEncoding('utf8').once('data', done)).once('error', failed).end()
    })
    assert.equal(await ask(socketPath), 'site')
    if (others) assert.equal(await ask(join(dir, `${app.pid}-0.sock`)), others)
  })
}
