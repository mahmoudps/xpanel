const MODEL = {"releasesUrl":"https://github.com/mahmoudps/xpanel/releases","excludedNetworks":[[[[0,0,0,0],8],[[10,0,0,0],8],[[100,64,0,0],10],[[127,0,0,0],8],[[169,254,0,0],16],[[172,16,0,0],12],[[192,0,0,0],24],[[192,88,99,0],24],[[192,168,0,0],16],[[198,18,0,0],15],[[224,0,0,0],4],[[240,0,0,0],4]],[[[0,0,0,0,0,0,0,0],96],[[0,0,0,0,0,65535,0,0],96],[[100,65435,0,0,0,0,0,0],96],[[100,65435,1,0,0,0,0,0],48],[[256,0,0,0,0,0,0,0],64],[[8193,0,0,0,0,0,0,0],23],[[8194,0,0,0,0,0,0,0],16],[[24320,0,0,0,0,0,0,0],16],[[64512,0,0,0,0,0,0,0],7],[[65152,0,0,0,0,0,0,0],10],[[65216,0,0,0,0,0,0,0],10],[[65280,0,0,0,0,0,0,0],8]]],"phpVersions":[{"version":"5.6","aptOnly":true},{"version":"7.0","aptOnly":true},{"version":"7.1","aptOnly":true},{"version":"7.2","aptOnly":true},{"version":"7.3","aptOnly":true},{"version":"7.4","aptOnly":false},{"version":"8.0","aptOnly":false},{"version":"8.1","aptOnly":false},{"version":"8.2","aptOnly":false},{"version":"8.3","aptOnly":false},{"version":"8.4","aptOnly":false},{"version":"8.5","aptOnly":false},{"version":"8.6","aptOnly":false}],"defaultPhp":"8.3","engines":[{"engine":"apache","mpm":"itk"}],"defaultEngine":"apache"}
const buildCommand = function buildCommand(model, choices) {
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
// The form of the install page. MODEL and buildCommand come before this, from scripts/site/install.mjs.
const byId = (id) => document.getElementById(id)
const CHECKS = ['dryRun', 'mail', 'dns', 'ftp', 'mariadb', 'modsecurity', 'tls', 'acceptAcmeTerms']
const TEXTS = ['hostname', 'dnsAddress', 'addresses', 'version', 'archiveKey']
const form = byId('options')

// A word that still has to be filled in stands out in the command.
function show(id, command, complete) {
  const block = byId(id)
  block.querySelector('code').replaceChildren(...command.split(/(?<==)(NAME|ADDRESS|VERSION|FILE)\b/).map((part, index) => {
    if (index % 2 === 0) return document.createTextNode(part)
    const mark = document.createElement('mark')
    mark.textContent = part
    return mark
  }))
  block.querySelector('.copy').disabled = !complete
}

function update() {
  const choices = { mode: form.elements.mode.value, engine: MODEL.defaultEngine, php: byId('php').value }
  for (const id of CHECKS) choices[id] = byId(id).checked
  for (const id of TEXTS) choices[id] = byId(id).value
  byId('dryRun').closest('.choice').hidden = choices.mode === 'convert'
  byId('dns-field').hidden = !choices.dns
  byId('tls-fields').hidden = !choices.tls
  const { errors, oneLine, steps } = buildCommand(MODEL, choices)
  for (const id of TEXTS) {
    // A field nobody typed in yet is missing, not wrong.
    const wrong = errors.includes(id) && choices[id].trim() !== ''
    byId(id).setAttribute('aria-invalid', String(wrong))
    byId(`${id}-error`).hidden = !wrong
  }
  byId('needed').hidden = errors.length === 0
  byId('needed-fields').replaceChildren(...errors.map((id) => {
    const link = document.createElement('a')
    link.href = `#${id}`
    link.textContent = form.querySelector(`label[for="${id}"]`).textContent
    return link
  }))
  show('oneLine', oneLine, errors.length === 0)
  show('steps', steps.join('\n'), errors.length === 0)
}

// The old panel's server runs these services, so the conversion guide installs them all.
byId('convert').addEventListener('change', () => { for (const id of ['mail', 'dns', 'ftp', 'mariadb']) byId(id).checked = true })
byId('needed-fields').addEventListener('click', (event) => {
  const field = event.target.closest('a')
  if (!field) return
  event.preventDefault()
  const input = byId(field.hash.slice(1))
  input.closest('details')?.setAttribute('open', '')
  input.focus()
  input.scrollIntoView({ block: 'center' })
})
form.addEventListener('input', update)
form.addEventListener('change', update)
form.addEventListener('submit', (event) => event.preventDefault())
update()
