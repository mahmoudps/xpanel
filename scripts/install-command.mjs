#!/usr/bin/env node
// The install command generator. It reads the options of scripts/install.sh and scripts/xpanel-install.sh
// from their option parsers, builds the one-line install command from chosen options, and writes the
// static page docs/install/index.html that does the same in a browser.
//
//   node scripts/install-command.mjs print [options]   print the one-line command and the two-step form
//   node scripts/install-command.mjs page              write docs/install/index.html
//   node scripts/install-command.mjs check             fail when docs/install/index.html is not what `page` writes
import { readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)))
const PAGE_SOURCE = join(ROOT, 'scripts/install-command')
export const PAGE_PATH = join(ROOT, 'docs/install/index.html')
export const RELEASES_URL = 'https://github.com/mahmoudps/xpanel/releases'

/** Options the generator offers; every one is a field of `buildCommand`'s choices. */
export const OFFERED = [
  '--migrate-in-place', '--cleanup-after-verify', '--no-auto-rollback', '--dry-run', '--engine=', '--php=',
  '--with-mail', '--with-dns', '--dns-address=', '--with-ftp', '--with-mariadb', '--with-modsecurity',
  '--management-hostname=', '--management-address=', '--accept-acme-terms',
]
/** Options xpanel-install.sh supplies itself from the release it verified, and refuses from the operator. */
export const SUPPLIED = [
  '--new-install', '--artifact=', '--artifact-sha256=', '--sha256=', '--release-trust-file=', '--release-keys-file=',
  '--signing-key=', '--key-id=',
]
/** Real installer options the generator leaves to docs/INSTALL.md, each with the reason. */
export const LEFT_OUT = {
  '--resume-prepared': 'resumes a stopped run with the same release inputs',
  '--in-place-run': 'is given by the in-place engine when it installs xPanel',
  '--packages-ahead': 'is given by the in-place engine before it stops the old panel',
  '--packages-download': 'is given by the in-place engine before it stops the old panel',
  '--sites-php=': 'is given by the in-place engine before it stops the old panel and when it installs xPanel',
  '--packages-gone=': 'is given by the in-place engine before it stops the old panel',
  '--sources-gone=': 'is given by the in-place engine before it stops the old panel',
  '--paths-gone=': 'is given by the in-place engine before it stops the old panel',
  '--packages-fetched': 'is given by the in-place engine when it installs xPanel',
  '--closing-note=': 'is given by the in-place engine at the end of a conversion',
  '--kernel-snapshot=': 'takes Ubuntu kernel modules from a dated archive snapshot',
  '--os-release=': 'reads another os-release file, for tests',
  '--el-source-build=': 'is run by the package job of an upgrade',
  '--add-php-repository': 'is run by the package job of an upgrade',
  '--apache-mpm=': 'has one value, the default',
  '--without-mail': 'is the default',
  '--without-dns': 'is the default',
  '--without-ftp': 'is the default',
  '--without-mariadb': 'is the default',
  '--help': 'prints the usage',
}
/** Options of xpanel-install.sh itself that the generator offers. */
export const BOOTSTRAP_OFFERED = ['--version=', '--archive-key=']

/** The option names a script's first `for arg in "$@"` loop matches: `--php=` for `--php=*`. */
export function parserOptions(source) {
  const start = source.indexOf('for arg in "$@"; do')
  const length = start < 0 ? -1 : source.slice(start).search(/^\s*done$/m)
  if (length < 0) throw new Error('no option loop found')
  const end = start + length
  const options = new Set()
  for (const [, patterns] of source.slice(start, end).matchAll(/^\s+((?:--?[a-z0-9-]+=?\*?\|?)+)\)/gm)) {
    for (const pattern of patterns.split('|')) {
      if (pattern.startsWith('--')) options.add(pattern.replace(/\*$/, ''))
    }
  }
  return [...options].sort()
}

/** What install.sh accepts, read from its source: PHP versions, the default ones and the web engine. */
export function readInstallerModel(root = ROOT) {
  const installer = readFileSync(join(root, 'scripts/install.sh'), 'utf8')
  const bootstrap = readFileSync(join(root, 'scripts/xpanel-install.sh'), 'utf8')
  const php = installer.match(/case "\$PHP_VERSION" in\n\s+([\d.|]+)\)\n/)
  const remi = installer.match(/^\s+remi\) PHP_BUILT=\(([\d. ]+)\) ;;$/m)
  const engine = installer.match(/\[\[ "\$ENGINE" == "([a-z]+)" && "\$APACHE_MPM" == "([a-z]+)" \]\] \|\| die/)
  const defaultPhp = installer.match(/^PHP_DEFAULT="([\d.]+)"$/m)
  const defaultEngine = installer.match(/^ENGINE="([a-z]+)"$/m)
  if (!php || !remi || !engine || !defaultPhp || !defaultEngine) throw new Error('scripts/install.sh no longer reads as the generator expects')
  const enterpriseLinux = remi[1].split(' ')
  return {
    releasesUrl: RELEASES_URL,
    installerOptions: parserOptions(installer),
    bootstrapOptions: parserOptions(bootstrap),
    // Ubuntu, Debian and Enterprise Linux 8 build every version; 9 and 10 the newer Remi ones.
    phpVersions: php[1].split('|').map((version) => ({ version, aptOnly: !enterpriseLinux.includes(version) })),
    defaultPhp: defaultPhp[1],
    engines: [{ engine: engine[1], mpm: engine[2] }],
    defaultEngine: defaultEngine[1],
  }
}

export function defaultChoices(model) {
  return {
    mode: 'fresh', cleanupAfterVerify: false, noAutoRollback: false, dryRun: false,
    engine: model.defaultEngine, php: model.defaultPhp,
    mail: false, dns: false, dnsAddress: '', ftp: false, mariadb: false, modsecurity: false,
    tls: false, hostname: '', addresses: '', acceptAcmeTerms: false,
    version: '', archiveKey: '',
  }
}

/**
 * The command for the choices: the arguments, the one-line command, the two-step form and the names
 * of the fields that hold an invalid value. Self-contained, because the page carries its source.
 */
export function buildCommand(model, choices) {
  // The management hostname follows install.sh: lowercase labels, at most 248 characters. A certificate
  // follows `xpanel-ctl tls plan`: also no reserved suffix, and 1 to 4 distinct public addresses.
  const label = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/
  const reserved = ['.invalid', '.localhost', '.local', '.test', '.example']
  const hostname = (value) => value.length <= 248 && value.includes('.') && !address(value) &&
    value.split('.').every((part) => label.test(part))
  const publicHostname = (value) => hostname(value) && !reserved.some((suffix) => value.endsWith(suffix))
  const ipv4 = /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/
  const ipv6 = (value) => {
    if (!value.includes(':') || value.includes('%')) return null
    let host
    try { host = new URL(`http://[${value}]/`).hostname.slice(1, -1) } catch { return null }
    const [head, tail = ''] = host.split('::')
    const left = head ? head.split(':') : []
    const right = tail ? tail.split(':') : []
    const fill = host.includes('::') ? 8 - left.length - right.length : 0
    return [...left, ...Array(fill).fill('0'), ...right].map((part) => parseInt(part, 16))
  }
  const publicAddress = (value) => {
    if (ipv4.test(value)) {
      const [a, b] = value.split('.').map(Number)
      return !(a === 0 || a === 10 || a === 127 || (a === 100 && b >= 64 && b <= 127) || (a === 169 && b === 254) ||
        (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168) || a >= 224)
    }
    const seg = ipv6(value)
    if (!seg || seg.length !== 8) return false
    const unspecified = seg.every((s) => s === 0)
    const loopback = seg.slice(0, 7).every((s) => s === 0) && seg[7] === 1
    const mapped = seg.slice(0, 5).every((s) => s === 0) && seg[5] === 0xffff
    return !(unspecified || loopback || mapped || (seg[0] & 0xfe00) === 0xfc00 || (seg[0] & 0xffc0) === 0xfe80 ||
      (seg[0] & 0xff00) === 0xff00)
  }
  const path = /^\/[A-Za-z0-9._/-]{1,255}$/
  const version = /^(?:0|[1-9]\d{0,8})\.(?:0|[1-9]\d{0,8})\.(?:0|[1-9]\d{0,8})$/
  const address = (value) => ipv4.test(value) || ipv6(value) !== null
  const args = []
  const errors = []
  if (choices.mode === 'convert') {
    args.push('--migrate-in-place')
    if (choices.cleanupAfterVerify) args.push('--cleanup-after-verify')
    if (choices.noAutoRollback) args.push('--no-auto-rollback')
  }
  // A conversion is planned only: the release refuses a real one.
  if (choices.dryRun || choices.mode === 'convert') args.push('--dry-run')
  if (!model.engines.some((e) => e.engine === choices.engine)) errors.push('engine')
  else if (choices.engine !== model.defaultEngine) args.push(`--engine=${choices.engine}`)
  if (!model.phpVersions.some((p) => p.version === choices.php)) errors.push('php')
  else if (choices.php !== model.defaultPhp) args.push(`--php=${choices.php}`)
  if (choices.mail) args.push('--with-mail')
  if (choices.dns) {
    args.push('--with-dns')
    if (address(choices.dnsAddress.trim())) args.push(`--dns-address=${choices.dnsAddress.trim()}`)
    else errors.push('dnsAddress')
  }
  if (choices.ftp) args.push('--with-ftp')
  if (choices.mariadb) args.push('--with-mariadb')
  if (choices.modsecurity) args.push('--with-modsecurity')
  // An install and the plan of a conversion need the name the panel answers on; a dry run goes without it.
  const name = choices.hostname.trim()
  if ((choices.tls ? publicHostname : hostname)(name)) args.push(`--management-hostname=${name}`)
  else if (name || choices.tls || choices.mode === 'convert' || !args.includes('--dry-run')) errors.push('hostname')
  if (choices.tls) {
    const addresses = choices.addresses.split(/[\s,]+/).filter(Boolean)
    if (addresses.length >= 1 && addresses.length <= 4 && new Set(addresses).size === addresses.length &&
      addresses.every(publicAddress)) args.push(...addresses.map((a) => `--management-address=${a}`))
    else errors.push('addresses')
    if (choices.acceptAcmeTerms) args.push('--accept-acme-terms')
    else errors.push('acceptAcmeTerms')
  }
  const pinned = choices.version.trim()
  if (pinned) {
    if (version.test(pinned)) args.push(`--version=${pinned}`)
    else errors.push('version')
  }
  const key = choices.archiveKey.trim()
  if (key) {
    if (path.test(key) && !key.split('/').includes('..')) args.push(`--archive-key=${key}`)
    else errors.push('archiveKey')
  }
  const base = pinned && version.test(pinned) ? `${model.releasesUrl}/download/v${pinned}` : `${model.releasesUrl}/latest/download`
  const options = args.length ? ` ${args.join(' ')}` : ''
  return {
    args,
    errors,
    oneLine: `curl --proto '=https' --tlsv1.2 -fsSL ${base}/xpanel-install.sh | sudo bash${args.length ? ` -s --${options}` : ''}`,
    steps: [
      `curl --proto '=https' --tlsv1.2 -fsSLO ${base}/xpanel-install.sh`,
      `curl --proto '=https' --tlsv1.2 -fsSLO ${base}/SHA256SUMS`,
      'sha256sum --check --ignore-missing SHA256SUMS',
      `sudo bash xpanel-install.sh${options}`,
    ],
  }
}

/** The choices that `args`, options as the page prints them, stand for. */
export function choicesFromArgs(model, args) {
  const choices = defaultChoices(model)
  const addresses = []
  for (const arg of args) {
    const cut = arg.indexOf('=')
    const [flag, value] = cut < 0 ? [arg, ''] : [arg.slice(0, cut + 1), arg.slice(cut + 1)]
    switch (flag) {
      case '--migrate-in-place': choices.mode = 'convert'; break
      case '--cleanup-after-verify': choices.cleanupAfterVerify = true; break
      case '--no-auto-rollback': choices.noAutoRollback = true; break
      case '--dry-run': choices.dryRun = true; break
      case '--engine=': choices.engine = value; break
      case '--php=': choices.php = value; break
      case '--with-mail': choices.mail = true; break
      case '--with-dns': choices.dns = true; break
      case '--dns-address=': choices.dnsAddress = value; break
      case '--with-ftp': choices.ftp = true; break
      case '--with-mariadb': choices.mariadb = true; break
      case '--with-modsecurity': choices.modsecurity = true; break
      case '--management-hostname=': choices.hostname = value; break
      case '--management-address=': choices.tls = true; addresses.push(value); break
      case '--accept-acme-terms': choices.tls = true; choices.acceptAcmeTerms = true; break
      case '--version=': choices.version = value; break
      case '--archive-key=': choices.archiveKey = value; break
      default: throw new Error(`${arg} is not an option of the install command`)
    }
  }
  choices.addresses = addresses.join(' ')
  return choices
}

export function tokenCss() {
  const tokens = JSON.parse(readFileSync(join(ROOT, 'apps/ui/src/tokens/tokens.json'), 'utf8'))
  const kebab = (name) => name.replace(/[A-Z0-9]+/g, (m) => `-${m.toLowerCase()}`)
  const block = (colors) => Object.entries(colors).map(([name, value]) => `  --${kebab(name)}: ${value};`).join('\n')
  const fonts = tokens.typography.fonts
  return [
    `:root {\n  color-scheme: light dark;\n${block(tokens.colors.light)}\n  --font-en: ${fonts.sansEn};\n  --font-ar: ${fonts.sansAr};\n  --font-mono: ${fonts.mono};\n  --radius-control: ${tokens.radii.control};\n  --radius-card: ${tokens.radii.card};\n  --target: ${tokens.layout.touchTargetMin};\n}`,
    `@media (prefers-color-scheme: dark) {\n  :root {\n${block(tokens.colors.dark).replace(/^/gm, '  ')}\n  }\n}`,
  ].join('\n')
}

/** The page, built from its template, its script, its two catalogs, the design tokens and install.sh. */
export function renderPage(root = ROOT) {
  // The option lists stay out of the page; it needs only what the choices take.
  const { installerOptions, bootstrapOptions, ...model } = readInstallerModel(root)
  const read = (name) => readFileSync(join(PAGE_SOURCE, name), 'utf8')
  const data = {
    model,
    defaults: defaultChoices(model),
    messages: { en: JSON.parse(read('en.json')), ar: JSON.parse(read('ar.json')) },
  }
  const script = [
    `const PAGE = ${JSON.stringify(data).replaceAll('<', '\\u003c')}`,
    `const buildCommand = ${buildCommand.toString()}`,
    read('page.js').trim(),
  ].join('\n')
  return read('template.html')
    .replace('/* TOKENS */', () => tokenCss())
    .replace('/* SCRIPT */', () => script)
}

const isMain = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const [command, ...rest] = process.argv.slice(2)
  if (command === 'print') {
    const model = readInstallerModel()
    const { errors, oneLine, steps } = buildCommand(model, choicesFromArgs(model, rest))
    if (errors.length) {
      console.error(`Invalid or missing: ${errors.join(', ')}`)
      process.exitCode = 1
    } else {
      console.log(`${oneLine}\n\nDownload, verify, then run:\n${steps.join('\n')}`)
    }
  } else if (command === 'page') {
    writeFileSync(PAGE_PATH, renderPage())
  } else if (command === 'check') {
    const current = readFileSync(PAGE_PATH, 'utf8')
    if (current !== renderPage()) {
      console.error('docs/install/index.html is out of date: run node scripts/install-command.mjs page')
      process.exitCode = 1
    }
  } else {
    console.error('usage: node scripts/install-command.mjs print [options] | page | check')
    process.exitCode = 2
  }
}
