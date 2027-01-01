// Reads the descriptions and says what is wrong with one. The panel reads the same format in
// `app_index.rs`; a description this file accepts is one the panel accepts.
import { createHash } from 'node:crypto'
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

export const applications = dirname(dirname(fileURLToPath(import.meta.url)))
/** Where the unsigned index is built; git leaves the folder out. */
export const built = join(applications, 'dist/index.payload.json')

export const known = () => readdirSync(applications, { withFileTypes: true })
  .filter(entry => entry.isDirectory() && existsSync(join(applications, entry.name, 'application.json')))
  .map(entry => entry.name).sort()

/** The description with every `"@file"` replaced by what that file holds. */
export function read(id) {
  const folder = join(applications, id)
  const text = name => readFileSync(join(folder, name), 'utf8')
  return JSON.parse(text('application.json'), (_, value) => {
    if (typeof value !== 'string' || !value.startsWith('@')) return value
    const body = text(value.slice(1))
    return value.endsWith('.php') ? body.replace(/^<\?php\s*/, '') : body
  })
}

/** What a check proved: a description that differs from it needs a new check. */
export const fingerprint = app => createHash('sha256').update(JSON.stringify(app)).digest('hex')

const VERSION = /^[0-9]+(\.[0-9]+){0,3}(-[a-z0-9.]+)?$/
const PATH = /^(?!.*(^|\/)\.{1,2}(\/|$))[A-Za-z0-9._-][A-Za-z0-9._/-]*$/
const DIGEST = /^[0-9a-f]{64}$/
const CATEGORIES = ['blog', 'site', 'shop', 'learning', 'files', 'wiki', 'automation', 'monitoring', 'development', 'data', 'security', 'office']
const SITE = ['php', 'database', 'dataFolder', 'servedFolder', 'version', 'adminPath', 'signInWith', 'check', 'cron', 'managedBy', 'install', 'update']
const CONTAINER = ['port', 'memoryMb', 'secrets', 'compose', 'check', 'firstSteps']
const COMMON = ['id', 'name', 'category', 'website', 'license', 'summary', 'minimumPanelVersion', 'kind', 'releases']

export function problems(app) {
  const wrong = []
  const need = (ok, what) => { if (!ok) wrong.push(what) }
  const only = (value, keys, where) => {
    for (const key of Object.keys(value ?? {})) need(keys.includes(key), `${where}: unknown "${key}"`)
  }
  const container = app.kind === 'container'
  only(app, [...COMMON, ...(container ? CONTAINER : SITE)], 'description')
  need(/^[a-z][a-z0-9-]{0,63}$/.test(app.id), 'id')
  need(app.name?.length > 0 && app.name.length <= 64, 'name')
  need(CATEGORIES.includes(app.category), 'category')
  need(app.website?.startsWith('https://'), 'website')
  need(app.license?.length > 0, 'license')
  need(app.summary?.en && app.summary?.ar && app.summary.en.length <= 160 && app.summary.ar.length <= 160, 'summary in en and ar')
  need(container || app.kind === 'site', 'kind')
  need(app.releases?.length >= 1 && app.releases.length <= 8, 'releases')
  for (const release of app.releases ?? []) {
    need(VERSION.test(release.version), `version ${release.version}`)
    if (container) {
      only(release, ['version', 'images'], 'release')
      need(Object.keys(release.images ?? {}).length > 0, 'images')
      for (const [key, image] of Object.entries(release.images ?? {})) {
        need(/^IMAGE(_[A-Z]+)?$/.test(key), `image name ${key}`)
        need(/^[a-z0-9.-]+\/[a-z0-9._/-]+@sha256:[0-9a-f]{64}$/.test(image), `image ${image} is not pinned by digest`)
      }
      continue
    }
    only(release, ['version', 'updatesFrom', 'archives'], 'release')
    need(release.updatesFrom === undefined || VERSION.test(release.updatesFrom), 'updatesFrom')
    need(release.archives?.length >= 1 && release.archives.length <= 8, 'archives')
    for (const archive of release.archives ?? []) {
      only(archive, ['url', 'sha256', 'bytes', 'inner', 'folder', 'to'], 'archive')
      need(archive.url?.startsWith('https://') && /\.(zip|tar\.gz|tgz|tar\.bz2)$/.test(archive.url), `archive ${archive.url}`)
      need(DIGEST.test(archive.sha256), 'archive sha256')
      need(Number.isSafeInteger(archive.bytes) && archive.bytes > 0, 'archive bytes')
      for (const key of ['inner', 'folder', 'to']) need(archive[key] === undefined || PATH.test(archive[key]), `archive ${key}`)
    }
  }
  if (container) {
    need(Number.isInteger(app.port), 'port')
    need(Number.isInteger(app.memoryMb), 'memoryMb')
    need(Array.isArray(app.secrets) && app.secrets.every(key => /^[A-Z][A-Z0-9_]*$/.test(key)), 'secrets')
    need(typeof app.compose === 'string' && !/image:\s*[^\s$]/.test(app.compose), 'compose names its images as ${IMAGE}')
    need(app.firstSteps?.en && app.firstSteps?.ar, 'firstSteps in en and ar')
  } else {
    only(app.php, ['minimum', 'maximum', 'extensions'], 'php')
    need(/^\d\.\d$/.test(app.php?.minimum) && /^\d\.\d$/.test(app.php?.maximum) && Array.isArray(app.php?.extensions), 'php')
    need(typeof app.database === 'boolean', 'database')
    only(app.version, ['file', 'pattern'], 'version')
    need(PATH.test(app.version?.file) && new RegExp(app.version?.pattern ?? '', 'm'), 'version file and pattern')
    need(typeof app.adminPath === 'string', 'adminPath')
    need(app.signInWith === undefined || app.signInWith === 'email', 'signInWith')
    for (const [name, steps] of [['install', app.install], ['update', app.update]]) {
      need(Array.isArray(steps) && (steps.length > 0 || app.managedBy), `${name} steps`)
      for (const step of steps ?? []) {
        const kinds = ['script', 'code', 'lay', 'replace'].filter(key => key in step)
        need(kinds.length === 1, `${name}: a step is one of script, code, lay and replace`)
        only(step, step.script ? ['script', 'arguments', 'from'] : [...kinds], `${name} step`)
      }
    }
    if (app.cron) {
      only(app.cron, ['schedule', 'script', 'arguments'], 'cron')
      need(app.cron.schedule?.split(' ').length === 5 && PATH.test(app.cron.script), 'cron')
    }
  }
  only(app.check, ['path', 'contains'], 'check')
  need(app.check?.path?.startsWith('/'), 'check path')
  return wrong
}
