#!/usr/bin/env node
// The install command generator. It reads the options of scripts/install.sh and scripts/xpanel-install.sh
// from their option parsers and builds the one-line install command from chosen options. The website's
// install page (scripts/site/install.mjs) carries the same builder into the browser.
//
//   node scripts/install-command.mjs [options]   print the one-line command and the two-step form
import { readFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)))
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
  '--packages-remove=': 'identifies the direct removal targets within the in-place package snapshot',
  '--sources-gone=': 'is given by the in-place engine before it stops the old panel',
  '--paths-gone=': 'is given by the in-place engine before it stops the old panel',
  '--packages-fetched': 'is given by the in-place engine when it installs xPanel',
  '--closing-note=': 'is given by the in-place engine at the end of a conversion',
  '--keep-php-functions': 'leaves the PHP functions of the old panel on through a conversion, as docs/CONVERT.md says',
  '--kernel-snapshot=': 'takes Ubuntu kernel modules from a dated archive snapshot',
  '--os-release=': 'reads another os-release file, for tests',
  '--el-source-build=': 'is run by the package job of an upgrade',
  '--add-php-repository': 'is run by the package job of an upgrade',
  '--add-service=': 'is run by the Software center',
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

/** Read the same address prefixes as the native installer. Refuse an incomplete table at build time. */
function excludedNetworks(root) {
  const source = readFileSync(join(root, 'rust/crates/xpanel-core/src/validation.rs'), 'utf8')
  return [4, 6].map((version) => {
    const table = source.match(new RegExp(`const NOT_PUBLIC_V${version}:[^\\n]+; (\\d+)\\] = \\[([\\s\\S]*?)\\n\\];`))
    const rows = [...(table?.[2] ?? '').matchAll(/\(\[([\da-fx, ]+)\], (\d+)\)/g)]
    if (!rows.length || rows.length !== Number(table[1])) throw new Error('incomplete address table')
    return rows.map(([, parts, prefix]) => {
      const blocks = parts.split(',').map(Number)
      if (blocks.length !== (version === 4 ? 4 : 8) || !blocks.every(Number.isInteger)) throw new Error('invalid address table')
      return [blocks, Number(prefix)]
    })
  })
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
    excludedNetworks: excludedNetworks(root),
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
 * of the fields that are missing or wrong. In the command such a field reads NAME, ADDRESS, VERSION or
 * FILE, which the installer refuses. Self-contained, because the page carries its source.
 */
export function buildCommand(model, choices) {
  // The management hostname follows install.sh: lowercase labels, at most 248 characters, or the IPv4 address of a
  // server without a domain, which a conversion does not take. A certificate follows `xpanel-ctl tls plan`: also no
  // reserved suffix, 1 to 4 distinct public addresses, and the panel's own address among them.
  const label = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/
  const reserved = ['.invalid', '.localhost', '.local', '.test', '.example']
  const hostname = (value) => value.length <= 248 && value.includes('.') && !address(value) &&
    /\.[a-z][^.]*$/.test(value) && value.split('.').every((part) => label.test(part))
  const publicHostname = (value) => hostname(value) && !reserved.some((suffix) => value.endsWith(suffix))
  const ipv4 = /^(?:(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/
  const ipv6 = (value) => {
    if (!value.includes(':') || !/^[0-9a-fA-F:.]+$/.test(value)) return null
    let host
    try { host = new URL(`http://[${value}]/`).hostname.slice(1, -1) } catch { return null }
    const [head, tail = ''] = host.split('::')
    const left = head ? head.split(':') : []
    const right = tail ? tail.split(':') : []
    const fill = host.includes('::') ? 8 - left.length - right.length : 0
    return [...left, ...Array(fill).fill('0'), ...right].map((part) => parseInt(part, 16))
  }
  const publicAddress = (value) => {
    const v4 = ipv4.test(value)
    const parts = v4 ? value.split('.').map(Number) : ipv6(value)
    if (!parts) return false
    const width = v4 ? 8 : 16
    return !model.excludedNetworks[v4 ? 0 : 1].some(([network, prefix]) =>
      network.every((part, i) => {
        const bits = Math.min(width, Math.max(0, prefix - i * width))
        return (part >> (width - bits)) === (parts[i] >> (width - bits))
      }))
  }
  const path = /^\/[A-Za-z0-9._/-]{1,255}$/
  const version = /^(?:0|[1-9]\d{0,8})\.(?:0|[1-9]\d{0,8})\.(?:0|[1-9]\d{0,8})$/
  const address = (value) => ipv4.test(value) || ipv6(value) !== null
  const args = []
  const errors = []
  const refuse = (field, placeholder) => { errors.push(field); args.push(placeholder) }
  if (choices.mode === 'convert') {
    args.push('--migrate-in-place')
    if (choices.cleanupAfterVerify) args.push('--cleanup-after-verify')
    if (choices.noAutoRollback) args.push('--no-auto-rollback')
  }
  // The page builds the plan of a conversion; docs/CONVERT.md leads through the conversion itself.
  if (choices.dryRun || choices.mode === 'convert') args.push('--dry-run')
  if (!model.engines.some((e) => e.engine === choices.engine)) errors.push('engine')
  else if (choices.engine !== model.defaultEngine) args.push(`--engine=${choices.engine}`)
  if (!model.phpVersions.some((p) => p.version === choices.php)) errors.push('php')
  else if (choices.php !== model.defaultPhp) args.push(`--php=${choices.php}`)
  if (choices.mail) args.push('--with-mail')
  if (choices.dns) {
    args.push('--with-dns')
    if (address(choices.dnsAddress.trim())) args.push(`--dns-address=${choices.dnsAddress.trim()}`)
    else refuse('dnsAddress', '--dns-address=ADDRESS')
  }
  if (choices.ftp) args.push('--with-ftp')
  if (choices.mariadb) args.push('--with-mariadb')
  if (choices.modsecurity) args.push('--with-modsecurity')
  // The command without any option asks for the name on its setup page. With options an install and the plan of a
  // conversion need it, and a dry run goes without it.
  const name = choices.hostname.trim()
  const listed = choices.addresses.split(/[\s,]+/).filter(Boolean)
  const own = ipv4.test(name) && choices.mode !== 'convert' && (!choices.tls || listed.includes(name))
  if (own || (choices.tls ? publicHostname : hostname)(name)) args.push(`--management-hostname=${name}`)
  else if (name || choices.tls || choices.mode === 'convert' || (args.length && !args.includes('--dry-run'))) refuse('hostname', '--management-hostname=NAME')
  if (choices.tls) {
    if (listed.length >= 1 && listed.length <= 4 && new Set(listed).size === listed.length &&
      listed.every(publicAddress)) args.push(...listed.map((a) => `--management-address=${a}`))
    else refuse('addresses', '--management-address=ADDRESS')
    if (choices.acceptAcmeTerms) args.push('--accept-acme-terms')
    else errors.push('acceptAcmeTerms')
  }
  const pinned = choices.version.trim()
  if (pinned) {
    if (version.test(pinned)) args.push(`--version=${pinned}`)
    else refuse('version', '--version=VERSION')
  }
  const key = choices.archiveKey.trim()
  if (key) {
    if (path.test(key) && !key.split('/').includes('..')) args.push(`--archive-key=${key}`)
    else refuse('archiveKey', '--archive-key=FILE')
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

const isMain = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const model = readInstallerModel()
  const { errors, oneLine, steps } = buildCommand(model, choicesFromArgs(model, process.argv.slice(2)))
  if (errors.length) {
    console.error(`Invalid or missing: ${errors.join(', ')}`)
    process.exitCode = 1
  } else {
    console.log(`${oneLine}\n\nDownload, verify, then run:\n${steps.join('\n')}`)
  }
}
