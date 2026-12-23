// The browser half of docs/install/index.html. `PAGE` (the installer model, the default choices and
// both catalogs) and `buildCommand` come before this script, from scripts/install-command.mjs.
const CHECKBOXES = ['dryRun', 'mail', 'dns', 'ftp', 'mariadb', 'modsecurity', 'tls', 'acceptAcmeTerms']
const TEXTS = ['dnsAddress', 'hostname', 'addresses', 'acmeEmail', 'version', 'archiveKey']
const SELECTS = ['engine', 'php']
const LOCALE_STORAGE_KEY = 'xpanel_ui_locale'
const DIRECTIONS = { en: 'ltr', ar: 'rtl' }
const byId = (id) => document.getElementById(id)
let locale = chooseLocale()
let copyTimer = 0

function chooseLocale() {
  const supported = Object.keys(PAGE.messages)
  let saved = null
  try { saved = localStorage.getItem(LOCALE_STORAGE_KEY) } catch { /* storage refused */ }
  const asked = new URLSearchParams(location.search).get('lang')
  const browser = (navigator.language || '').split('-')[0]
  return [asked, saved, browser].find((tag) => supported.includes(tag)) || 'en'
}

function message(key) {
  const text = key.split('.').reduce((node, part) => node?.[part], PAGE.messages[locale])
  return typeof text === 'string' ? text : key
}

// Writes the message into the element; each {name} becomes the element's data-name value, isolated as LTR.
function render(element, key) {
  const parts = message(key).split(/\{(\w+)\}/)
  element.replaceChildren(...parts.map((part, index) => {
    if (index % 2 === 0) return document.createTextNode(part)
    const value = document.createElement('bdi')
    value.dir = 'ltr'
    value.textContent = element.dataset[part] ?? ''
    return value
  }))
}

function fillSelect(select, entries) {
  const current = select.value
  select.replaceChildren(...entries.map(([value, label]) => new Option(label, value)))
  select.value = current || select.dataset.default
}

function applyLocale() {
  const root = document.documentElement
  root.lang = locale
  root.dir = DIRECTIONS[locale]
  document.title = message('page.title')
  for (const element of document.querySelectorAll('[data-i18n]')) render(element, element.dataset.i18n)
  byId('language').lang = locale === 'ar' ? 'en' : 'ar'
  fillSelect(byId('engine'), PAGE.model.engines.map(({ engine }) => [engine, message(`web.engines.${engine}`)]))
  fillSelect(byId('php'), PAGE.model.phpVersions.map(({ version, aptOnly }) =>
    [version, aptOnly ? message('web.aptOnly').replace('{version}', version) : version]))
  update()
}

function readChoices() {
  const choices = { mode: document.querySelector('input[name="mode"]:checked').value }
  for (const id of CHECKBOXES) choices[id] = byId(id).checked
  for (const id of [...TEXTS, ...SELECTS]) choices[id] = byId(id).value
  return choices
}

function update() {
  const choices = readChoices()
  byId('dryRun').closest('.choice').hidden = choices.mode === 'convert'
  byId('dns-field').hidden = !choices.dns
  byId('tls-fields').hidden = !choices.tls
  const { errors, oneLine, steps } = buildCommand(PAGE.model, choices)
  for (const id of [...TEXTS, 'acceptAcmeTerms']) {
    const invalid = errors.includes(id)
    byId(id).setAttribute('aria-invalid', String(invalid))
    // A name nobody typed yet is missing, not wrong: the line under the title says what to fill in.
    byId(`${id}-error`).hidden = !invalid || (id === 'hostname' && !choices.hostname)
  }
  byId('invalid').hidden = errors.length === 0
  byId('one-line').textContent = errors.length ? '' : oneLine
  byId('steps').textContent = errors.length ? '' : steps.join('\n')
  for (const button of document.querySelectorAll('[data-copy]')) button.disabled = errors.length > 0
}

async function copy(button) {
  const status = byId('copy-status')
  try {
    await navigator.clipboard.writeText(byId(button.dataset.copy).textContent)
    status.textContent = message('output.copied')
    render(button, 'output.copied')
    clearTimeout(copyTimer)
    copyTimer = setTimeout(() => {
      for (const each of document.querySelectorAll('[data-copy]')) render(each, 'output.copy')
      status.textContent = ''
    }, 2400)
  } catch {
    status.textContent = message('output.copyFailed')
  }
}

byId('engine').dataset.default = PAGE.defaults.engine
byId('php').dataset.default = PAGE.defaults.php
byId('php-hint').dataset.own = PAGE.model.ownPhp
byId('options').addEventListener('input', update)
byId('options').addEventListener('change', update)
byId('options').addEventListener('submit', (event) => event.preventDefault())
for (const button of document.querySelectorAll('[data-copy]')) button.addEventListener('click', () => copy(button))
byId('language').addEventListener('click', () => {
  locale = locale === 'ar' ? 'en' : 'ar'
  try { localStorage.setItem(LOCALE_STORAGE_KEY, locale) } catch { /* storage refused */ }
  applyLocale()
})
applyLocale()
