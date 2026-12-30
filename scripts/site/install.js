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
