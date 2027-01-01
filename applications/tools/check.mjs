#!/usr/bin/env node
// Proves one application: install, sign in, back up, update, restore, remove.
//   node applications/tools/check.mjs <id> [--keep] [--verbose]
// A site runs in the image of tools/Dockerfile beside MariaDB; a container application runs its own
// images, every service in the network of the first, as the panel runs them. The result goes to
// applications/<id>/result.json; an application whose last result failed is left out of the index.
import { execFile, spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { join } from 'node:path'
import { promisify } from 'node:util'
import { applications, fingerprint, problems, read } from './lib.mjs'

const [id] = process.argv.slice(2).filter(word => !word.startsWith('--'))
const keep = process.argv.includes('--keep')
const verbose = process.argv.includes('--verbose')
const app = read(id)
const wrong = problems(app)
if (wrong.length) { console.error(wrong.join('\n')); process.exit(1) }

const run = promisify(execFile)
const mark = `xpanel-app-${id}-${process.pid}`
const docker = async (...words) => (await run('docker', words, { maxBuffer: 1 << 28 })).stdout.trim()
const sleep = ms => new Promise(done => setTimeout(done, ms))
/** PHP looks at a file again two seconds after it last did; until then it may run the old one. */
const oldCode = 3000
const secret = bytes => randomBytes(bytes).toString('hex')
const proofFile = join(applications, id, 'proof.php')
const passed = []
const began = Date.now()
const newest = app.releases[0]
const oldest = app.releases.at(-1)

async function stage(name, work) {
  const from = Date.now()
  try {
    const out = await work()
    passed.push({ stage: name, seconds: Math.round((Date.now() - from) / 1000) })
    console.log(`ok   ${name} ${((Date.now() - from) / 1000).toFixed(1)}s`)
    return out
  } catch (error) {
    error.stage = name
    throw error
  }
}

function feed(words, input) {
  return new Promise((done, fail) => {
    const child = spawn('docker', words)
    let out = ''
    child.stdout.on('data', part => { out += part })
    child.stderr.on('data', part => { out += part })
    child.stdin.on('error', () => {})
    child.on('close', code => (verbose && console.log(out), code === 0) ? done(out) : fail(new Error(out.slice(-3000) || `exit ${code}`)))
    child.stdin.end(input)
  })
}

async function get(port, path, headers = {}) {
  const { stdout } = await run('curl', ['-sS', '-L', '--max-time', '60', '-H', 'Host: shop.test', '--connect-to', `shop.test:80:127.0.0.1:${port}`,
    ...Object.entries(headers).flatMap(([k, v]) => ['-H', `${k}: ${v}`]), '-w', '\n%{http_code}', `http://shop.test${path}`], { maxBuffer: 1 << 26 })
  const at = stdout.lastIndexOf('\n')
  return { status: Number(stdout.slice(at + 1)), body: stdout.slice(0, at) }
}

// ------------------------------------------------------------------ a site

async function fetched(archive) {
  const cache = join(process.env.XDG_CACHE_HOME ?? join(homedir(), '.cache'), 'xpanel-applications')
  mkdirSync(cache, { recursive: true })
  const file = join(cache, archive.sha256)
  if (!existsSync(file)) {
    await run('curl', ['-sSfL', '--proto', '=https', '--max-time', '600', '-o', `${file}.part`, archive.url])
    renameSync(`${file}.part`, file)
  }
  const hash = createHash('sha256')
  for await (const part of createReadStream(file)) hash.update(part)
  if (hash.digest('hex') !== archive.sha256 || statSync(file).size !== archive.bytes) {
    rmSync(file)
    throw new Error(`${archive.url} is not the pinned file`)
  }
  return file
}

/** The functions of PHP that a site on the panel is refused, as the panel itself lists them. */
function refusedFunctions() {
  const source = readFileSync(join(applications, '../rust/crates/xpanel-os/src/validate.rs'), 'utf8')
  const names = source.match(/DANGEROUS_FUNCTIONS: &\[&str\] = &\[([^\]]+)\]/)?.[1].match(/\w+/g)
  if (!names) throw new Error('the list of refused PHP functions was not found')
  return names.join(',')
}

async function site() {
  const folder = '/home/shop/public_html'
  const key = secret(32)
  const facts = {
    folder, new: '/home/shop/.new', data: '/home/shop/application-data', url: 'http://shop.test', server: 'http://shop.test', domain: 'shop.test', path: '',
    title: 'Proof <Shop> & "Co"', adminName: 'manager', adminEmail: 'manager@example.com', adminPassword: `Aa1-${secret(8)}`,
    database: { name: 'shop_app', user: 'shop_app', password: secret(12), host: 'localhost' }, secret: key, secretShort: key.slice(0, 12), php: '/usr/bin/php', others: [],
  }
  const inside = (...words) => docker('exec', '-u', 'shop', '-w', '/home/shop', mark, ...words)
  const php = async (what, more = {}) => {
    const program = what.script ? ['-d', 'auto_prepend_file=/step.php', `${facts.folder}/${what.script}`] : ['/step.php']
    return feed(['exec', '-i', '-u', 'shop', '-w', facts.folder, '-e', 'HOME=/home/shop', mark, 'php', '-d', 'memory_limit=512M', '-d', 'max_input_vars=5000', '-d', 'display_errors=stderr',
      ...program], JSON.stringify({ step: what, app: { ...facts, ...more } }))
  }
  const proof = what => php({ code: readFileSync(proofFile, 'utf8').replace(/^<\?php/, '') }, { proof: what })
  const unpack = async release => {
    await inside('sh', '-c', 'rm -rf .new .take && mkdir .new')
    for (const [at, archive] of release.archives.entries()) {
      const kind = archive.url.match(/\.(zip|tar\.gz|tgz|tar\.bz2)$/)[1]
      const file = `/home/shop/take${at}.${kind}`
      await docker('cp', '-q', await fetched(archive), `${mark}:${file}`)
      const open = (from, zip) => zip ? `unzip -qo ${from} -d .take` : `tar -xf ${from} -C .take`
      const inner = archive.inner ? `&& mv .take .outer && mkdir .take && ${open(`.outer/${archive.inner}`, true)} && rm -rf .outer` : ''
      const to = `.new/${archive.to ?? ''}`
      await inside('sh', '-ec', `cd /home/shop; mkdir -p .take $(dirname ${to}x) ; ${open(file, kind === 'zip')} ${inner}; mkdir -p ${to}; cp -a .take/${archive.folder ?? ''}/. ${to}; rm -rf .take`)
      await docker('exec', mark, 'rm', '-f', file)
    }
  }
  const version = async () => (await inside('cat', `${folder}/${app.version.file}`)).match(new RegExp(app.version.pattern, 'm'))?.[1]
  const answers = async release => {
    const found = await version()
    if (found !== release.version) throw new Error(`the installed version reads as ${found}, not ${release.version}`)
    const port = (await docker('port', mark, '80')).split(':').pop()
    const page = await get(port, app.check.path)
    if (page.status !== 200) throw new Error(`${app.check.path} answered ${page.status}: ${page.body.slice(0, 600)}`)
    if (app.check.contains && !page.body.includes(app.check.contains)) throw new Error(`${app.check.path} does not say "${app.check.contains}": ${page.body.slice(0, 600)}`)
    if (/Fatal error|Uncaught |<b>(Warning|Deprecated|Notice)<\/b>/.test(page.body)) throw new Error(`${app.check.path} shows an error of PHP`)
  }
  const sql = statement => docker('exec', `${mark}-db`, 'mariadb', '-uroot', '-pproof', '-e', statement)

  await docker('network', 'create', mark)
  await docker('run', '-d', '--name', `${mark}-db`, '--network', mark, '--tmpfs', '/var/lib/mysql', '-e', 'MARIADB_ROOT_PASSWORD=proof', 'mariadb:11.8.10')
  await docker('run', '-d', '--name', mark, '--network', mark, '-p', '127.0.0.1::80', '--add-host', 'shop.test:127.0.0.1', '-v', `${join(applications, 'tools/step.php')}:/step.php:ro`,
    '-e', `REFUSED_FUNCTIONS=${refusedFunctions()}`, '-e', `SERVED=${folder}${app.servedFolder ? `/${app.servedFolder}` : ''}`, 'xpanel-app-check')
  facts.database.host = `${mark}-db`
  await stage('start', async () => {
    for (let left = 90; ; left--) {
      if (await sql('select 1').then(() => true, () => false)) break
      if (!left) throw new Error('MariaDB did not start')
      await sleep(1000)
    }
    await sql(`create database shop_app character set utf8mb4; create user shop_app@'%' identified by '${facts.database.password}'; grant all on shop_app.* to shop_app@'%'`)
  })
  await stage(`install ${oldest.version}`, async () => {
    await unpack(oldest)
    if (app.dataFolder) await inside('mkdir', '-m', '700', '-p', facts.data)
    await php({ lay: {} })
    for (const one of app.install) await php(one, { version: oldest.version })
    await answers(oldest)
  })
  await stage('sign in and write', () => proof('write'))
  await stage('back up', async () => {
    await inside('sh', '-c', 'cd /home/shop && tar -cf backup.tar public_html $(ls -d application-data 2>/dev/null)')
    await docker('exec', `${mark}-db`, 'sh', '-c', 'mariadb-dump -uroot -pproof --single-transaction --routines --triggers shop_app > /tmp/backup.sql')
  })
  if (newest !== oldest && app.update.length) {
    await stage(`update to ${newest.version}`, async () => {
      await unpack(newest)
      for (const one of app.update) await php(one, { version: newest.version, fromVersion: oldest.version })
      await sleep(oldCode)
      await answers(newest)
      await proof('read')
    })
  }
  await stage('restore', async () => {
    await inside('sh', '-c', 'cd /home/shop && chmod -R u+rwX public_html && find public_html application-data -mindepth 1 -delete 2>/dev/null; tar -xf backup.tar')
    await sql('drop database shop_app; create database shop_app character set utf8mb4')
    await docker('exec', `${mark}-db`, 'sh', '-c', 'mariadb -uroot -pproof shop_app < /tmp/backup.sql')
    await sleep(oldCode)
    await answers(oldest)
    await proof('read')
  })
  await stage('remove', async () => {
    await php({ gather: { to: '/home/shop/removed/files', others: [] } })
    await inside('sh', '-c', 'cd /home/shop && chmod -R u+rwX removed && rm -rf removed application-data backup.tar .new .take')
    const left = await inside('find', '/home/shop', '-mindepth', '1', '-not', '-name', '.bash*', '-not', '-name', '.profile', '-not', '-path', folder,
      // The system's font library keeps its own cache in a home.
      '-not', '-path', '/home/shop/.cache', '-not', '-path', '/home/shop/.cache/fontconfig*')
    if (left) throw new Error(`the application left these behind:\n${left}`)
  })
}

// ------------------------------------------------------------------ containers

async function containers() {
  const folder = mkdtempSync(join(tmpdir(), 'xpanel-app-'))
  const secrets = Object.fromEntries(app.secrets.map(key => [key, secret(18)]))
  const compose = (...words) => docker('compose', '-p', mark, '-f', join(folder, 'run.json'), ...words)
  const images = [...new Set(app.releases.flatMap(release => Object.values(release.images)))]
  const pulled = []
  for (const image of images) if (await docker('image', 'inspect', image).then(() => false, () => true)) pulled.push(image)
  const inFolder = script => docker('run', '--rm', '-v', `${folder}:/stack`, 'debian:trixie-slim', 'sh', '-ec', `cd /stack; ${script}`)
  const write = async release => {
    // `:U`, which Podman knows and Docker does not: the folder belongs to the user the image runs as.
    const owned = new Set([...app.compose.matchAll(/- \.\/([^:\s]+):[^:\s]+:U$/gm)].map(([, source]) => source))
    writeFileSync(join(folder, 'compose.yaml'), app.compose.replace(/^(\s*- \.\/[^:\s]+:[^:\s]+):U$/gm, '$1'))
    const env = { VERSION: release.version, BIND: '127.0.0.1', HOST_PORT: '0', URL: 'https://shop.test', ...release.images, ...secrets }
    writeFileSync(join(folder, '.env'), Object.entries(env).map(([key, value]) => `${key}=${value}\n`).join(''))
    const made = JSON.parse(await docker('compose', '-p', mark, '--project-directory', folder, '-f', join(folder, 'compose.yaml'), 'config', '--format', 'json'))
    // As on a panel: every service shares the loopback of the first one, which holds the ports.
    const order = []
    const add = name => { if (!order.includes(name)) { Object.keys(made.services[name].depends_on ?? {}).forEach(add); order.push(name) } }
    Object.keys(made.services).forEach(add)
    const ports = order.flatMap(name => made.services[name].ports ?? [])
    for (const [at, name] of order.entries()) {
      const service = made.services[name]
      delete service.networks
      delete service.ports
      service.security_opt = ['no-new-privileges']
      service.cap_drop = ['AUDIT_WRITE', 'MKNOD', 'NET_RAW'] // Docker gives these, rootless Podman does not
      service.init = true
      service.healthcheck = { disable: true }
      service.mem_limit ??= `${app.memoryMb}m`
      if (at) service.network_mode = `service:${order[0]}`
      else service.ports = ports.map(port => ({ ...port, published: '0', host_ip: '127.0.0.1' }))
      for (const mount of service.volumes ?? []) {
        if (mount.type !== 'bind' || !mount.source.startsWith(`${folder}/`)) throw new Error(`${name}: data lives in folders beside the compose file`)
        if (existsSync(mount.source)) continue
        const inside = mount.source.slice(folder.length + 1)
        const owner = owned.has(inside) ? await docker('run', '--rm', '--entrypoint', 'id', service.image, '-u') : '0'
        await inFolder(`mkdir -p -m 700 ${inside}; chown ${owner} ${inside}`)
      }
    }
    delete made.networks
    writeFileSync(join(folder, 'run.json'), JSON.stringify(made))
    return order[0]
  }
  // The web server of a panel: it ends HTTPS and passes the name and the scheme on.
  let port
  const http = await import('node:http')
  const web = http.createServer((request, response) => {
    const headers = { ...request.headers, host: 'shop.test', 'x-forwarded-host': 'shop.test', 'x-forwarded-proto': 'https', 'x-forwarded-for': '192.0.2.7', 'x-real-ip': '192.0.2.7' }
    const onward = http.request({ host: '127.0.0.1', port, method: request.method, path: request.url, headers }, answer => {
      response.writeHead(answer.statusCode, answer.headers)
      answer.pipe(response)
    })
    onward.on('error', () => response.headersSent ? response.destroy() : response.writeHead(502).end())
    request.pipe(onward)
  })
  await new Promise(done => web.listen(0, '127.0.0.1', done))
  const webPort = String(web.address().port)
  // What the stack uses at most, all services together and the largest one.
  const memory = { all: 0, one: 0 }
  const measure = async () => {
    const unit = { B: 1 / 1048576, KiB: 1 / 1024, MiB: 1, GiB: 1024 }
    const names = (await docker('ps', '--filter', `name=${mark}`, '--format', '{{.Names}}').catch(() => '')).split('\n').filter(Boolean)
    const used = names.length ? await docker('stats', '--no-stream', '--format', '{{.MemUsage}}', ...names).catch(() => '') : ''
    const sizes = [...used.matchAll(/^([\d.]+)([KMG]?i?B)/gm)].map(([, size, of]) => size * unit[of])
    memory.all = Math.max(memory.all, sizes.reduce((sum, size) => sum + size, 0))
    memory.one = Math.max(memory.one, ...sizes)
  }
  let measuring = true
  const watching = (async () => { while (measuring) { await measure(); await sleep(1000) } })()
  const logs = async () => (await compose('logs', '--no-color', '--tail', '60').catch(() => '')).slice(-6000)
  const up = async release => {
    const first = await write(release)
    // Podman runs with --rm, so nothing outside the folders outlives a container.
    await compose('up', '-d', '--quiet-pull', '--force-recreate', '--renew-anon-volumes')
    port = (await compose('port', first, String(app.port))).split(':').pop()
    let last
    for (let left = 120; left; left--) {
      last = await get(webPort, app.check.path).catch(error => ({ status: 0, body: error.message }))
      if (last.status === 200 && (!app.check.contains || last.body.includes(app.check.contains))) return
      await sleep(1500)
    }
    throw new Error(`no answer: ${last.status} ${last.body.slice(0, 400)}`)
  }
  // The application's own proof is called as `node proof.mjs write|read <port> <state file>`.
  const proof = async (what, release) => {
    const { stdout } = await run('node', [join(applications, id, 'proof.mjs'), what, webPort, join(folder, 'proof.json')], { env: { ...process.env, ...secrets, VERSION: release.version }, timeout: 300000 })
    if (verbose && stdout) console.log(stdout.trimEnd())
    await measure()
  }
  try {
    await stage(`install ${oldest.version}`, () => up(oldest))
    await stage('write', () => proof('write', oldest))
    await stage('back up', async () => {
      await compose('stop')
      await inFolder('tar -cf /stack/backup.tar --exclude=./backup.tar --exclude=./run.json --exclude=./proof.json .')
    })
    if (newest !== oldest) await stage(`update to ${newest.version}`, async () => { await up(newest); await proof('read', newest) })
    else await stage('start again', async () => { await up(newest); await proof('read', newest) })
    await stage('restore', async () => {
      await compose('down', '-v')
      await inFolder('find . -mindepth 1 -maxdepth 1 ! -name backup.tar ! -name proof.json -exec rm -rf {} +; tar -xf backup.tar')
      await up(oldest)
      await proof('read', oldest)
    })
    await stage('remove', async () => {
      await compose('down', '-v')
      await inFolder('find . -mindepth 1 -delete')
      if (await docker('ps', '-aq', '--filter', `name=${mark}`)) throw new Error('a container was left behind')
    })
    passed.at(-1).memoryMb = { all: Math.ceil(memory.all), largest: Math.ceil(memory.one) }
    console.log(`     memory: ${Math.ceil(memory.all)} MB, the largest service ${Math.ceil(memory.one)} MB`)
  } catch (error) {
    error.message = `${`${error.message}\n${error.stdout ?? ''}`.slice(-2500)}\n${verbose || keep ? await logs() : (await logs()).slice(-1400)}`
    throw error
  } finally {
    measuring = false
    await watching
    web.close()
    web.closeAllConnections()
    if (!keep) {
      await compose('down', '-v').catch(() => {})
      await inFolder('find . -mindepth 1 -delete').catch(() => {})
      rmSync(folder, { recursive: true, force: true })
      for (const image of pulled) await docker('image', 'rm', image).catch(() => {})
    }
  }
}

let failure = null
try {
  await (app.kind === 'site' ? site() : containers())
} catch (error) {
  failure = { stage: error.stage ?? 'prepare', reason: String(error.message).slice(0, 4000) }
  console.error(`FAIL ${failure.stage}\n${failure.reason}`)
} finally {
  if (!keep && app.kind === 'site') {
    await docker('rm', '-fv', mark, `${mark}-db`).catch(() => {})
    await docker('network', 'rm', mark).catch(() => {})
  }
}
writeFileSync(join(applications, id, 'result.json'), `${JSON.stringify({
  passed: !failure, description: fingerprint(app), at: new Date().toISOString(), seconds: Math.round((Date.now() - began) / 1000),
  versions: app.releases.map(release => release.version), stages: passed, failure: failure && { stage: failure.stage },
}, null, 2)}\n`)
process.exit(failure ? 1 : 0)
