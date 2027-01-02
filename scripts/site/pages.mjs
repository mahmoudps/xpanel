// The pages of the website and the page for a missing address, as HTML. Words come from the catalogues through `t`.
import { buildCommand, defaultChoices, readInstallerModel } from '../install-command.mjs'

const PORTALS = [
  { id: 'account', name: 'xPanel', port: 2083 }, { id: 'server', name: 'xWHM', port: 2087 }, { id: 'mail', name: 'xMail', port: 2096 },
]
const SHOWN_FIRST = 'server'
export const SYSTEMS = {
  Ubuntu: ['22.04', '24.04', '26.04'], Debian: ['12', '13'], AlmaLinux: ['8', '9', '10'], 'Rocky Linux': ['8', '9', '10'], 'CentOS Stream': ['9', '10'],
}
/** The systems a conversion in place is open on, as docs/CONVERT.md lists them; a panel without any is planned only, and
 *  `null` is a panel accounts move from alone. */
export const CONVERSIONS = {
  cPanel: {}, Plesk: {},
  DirectAdmin: { AlmaLinux: ['9'] },
  HestiaCP: { Ubuntu: ['22.04', '24.04', '26.04'], Debian: ['12', '13'] },
  CyberPanel: { Ubuntu: ['22.04', '24.04', '26.04'], AlmaLinux: ['8', '9', '10'], 'Rocky Linux': ['8'] },
  aaPanel: { Ubuntu: ['22.04', '24.04'], Debian: ['12'], 'Rocky Linux': ['9'] },
  CloudPanel: { Ubuntu: ['24.04'] },
  Virtualmin: null,
}
/** The pictures: their size on a computer and on a phone, and the address of the page they show. */
export const PICTURES = {
  account: { wide: [1200, 750], phone: [390, 620] }, server: { wide: [1200, 750], phone: [390, 620] }, mail: { wide: [1200, 750], phone: [390, 620] },
  overview: { wide: [600, 560], phone: [390, 620] },
  firewall: { wide: [1200, 780], phone: [390, 620], address: '2087/whm/security/waf' },
  cleaner: { wide: [576, 560], phone: [390, 560], address: '2087/whm/security/cleaner' },
  repair: { wide: [576, 560], phone: [390, 560], address: '2087/whm/monitoring/repair' },
  database: { wide: [720, 560], phone: [390, 560], address: '2087/whm/databases/use' },
  move: { wide: [720, 600], phone: [390, 560], address: '2087/whm/move-server' },
  websites: { wide: [936, 560], phone: [390, 560], address: '2083/domains' },
  domains: { wide: [936, 560], phone: [390, 560], address: '2083/domains/zone-editor' },
  calendar: { wide: [936, 600], phone: [390, 560], address: '2096/mail/calendar' },
  backups: { wide: [936, 640], phone: [390, 560], address: '2087/whm/backups' },
  queries: { wide: [936, 660], phone: [390, 560], address: '2083/databases/insights' },
  accounts: { wide: [936, 640], phone: [390, 560], address: '2087/whm/accounts/new' },
  health: { wide: [936, 560], phone: [390, 560], address: '2087/whm/monitoring/performance' },
  terminal: { wide: [936, 500], phone: [390, 560], address: '2087/whm/server/terminal' },
  network: { wide: [660, 560], phone: [390, 560], address: '2087/whm/security/firewall' },
  events: { wide: [660, 560], phone: [390, 560], address: '2087/whm/security/waf' },
  cleaning: { wide: [660, 560], phone: [390, 560], address: '2087/whm/security/cleaner' },
  report: { wide: [720, 600], phone: [390, 560], address: '2087/whm/move-server' },
}
/** Which picture stands beside each part of the features page. */
const PART_PICTURES = {
  websites: 'websites', domains: 'domains', mail: 'calendar', files: 'backups', databases: 'queries', accounts: 'accounts', server: 'health', automation: 'terminal',
}
/** The same job in three ways. */
const CALLS = {
  command: 'xwhmapi account create olive domain=olive-bakery.example \\\n  plan=Business password=@- < password.txt',
  http: 'curl https://panel.example.com:2087/api/accounts \\\n  -H "Authorization: Bearer $XPANEL_TOKEN" \\\n  --json @olive.json',
  python: 'from xpanel_sdk import Client\n\napi = Client("server", "https://panel.example.com:2087", token)\napi.call("accounts.create", body={"username": "olive", "password": password,\n    "primaryDomain": "olive-bakery.example", "planId": plan})',
}

export const cover = ({ t }, key, extra = '') => `<section class="cover">
<div class="wrap opening">
<h1>${t(`${key}.heading`)}</h1>
<p class="lead">${t(`${key}.lead`)}</p>${extra}
</div>
</section>`

/** A picture of one page of the panel under its real address. */
const shot = (kit, name, alt) => {
  const { address, ...sizes } = PICTURES[name]
  return `<figure class="shot shot-${name}">
<p class="address" dir="ltr">https://panel.example.com:${address.replaceAll('/', '<wbr>/')}</p>
${kit.image(name, kit.locale, alt, sizes)}
</figure>`
}
export const named = ({ t }, tag) => (key, parts) => `<${tag}><strong>${t(`${key}.name`)}</strong><span>${t(`${key}.text`, parts)}</span></${tag}>`
export const points = ({ t, node }, key, parts = {}) => `<ul class="points">${Object.keys(node(key)).map((id) => `<li>${t(`${key}.${id}`, parts)}</li>`).join('')}</ul>`
export const more = (kit, name, text) => `<p class="more">${kit.link(kit.page(name), kit.t(text))}</p>`
/** A frame with a copy button. `blocks` holds one text, or one for each way the bar offers. */
export const code = ({ t, escape }, blocks, bar) => `<div class="code">
<div class="code-bar">${bar}<button type="button" class="copy" data-copied="${t('shell.copied')}" data-failed="${t('shell.copyFailed')}">${t('shell.copy')}</button><span class="sr-only" role="status"></span></div>
${blocks.map(([name, lines]) => `<pre dir="ltr" tabindex="0"${name && ` class="call call-${name}"`} aria-label="${t('shell.terminal')}"><code>${escape(lines)}</code></pre>`).join('\n')}
</div>`

/** What a server needs, and the systems by version. */
export const needs = ({ t, ltr }) => `<div class="split needs">
<div>
<h3>${t('install.needs')}</h3>
<ul>
<li>${t('install.needServer')}</li>
<li>${t('install.needSize')}</li>
<li>${t('install.needPorts', { ports: ltr('80, 443, 2083, 2087, 2096') })}</li>
</ul>
</div>
<table>
<thead><tr><th scope="col">${t('install.family')}</th><th scope="col">${t('install.versions')}</th></tr></thead>
<tbody>
${Object.entries(SYSTEMS).map(([name, list]) => `<tr><th scope="row">${ltr(name)}</th><td>${ltr(list.join(', '))}</td></tr>`).join('\n')}
</tbody>
</table>
</div>`

function installBand(kit) {
  const { t, link, file, page } = kit
  const model = readInstallerModel()
  return `<section class="band" id="install">
<div class="wrap">
<h2>${t('install.heading')}</h2>
<p class="intro">${t('install.text')}</p>
${code(kit, [['', buildCommand(model, defaultChoices(model)).oneLine]], `<span>${t('shell.terminal')}</span>`)}
<p class="actions">${link(page('install'), t('install.options'), 'button')} ${link(file('docs/INSTALL.md'), t('install.guide'), 'quiet')}</p>
${needs(kit)}
</div>
</section>`
}

export function homePage(kit) {
  const { t, ltr, link, page, file, node, image, repository, demo } = kit
  const item = named(kit, 'li')
  return `<section class="cover">
<div class="wrap opening">
<h1>${t('home.heading').replace('open-source', '<span class="whole">open-source</span>')}</h1>
<div class="opening-side">
<p class="lead">${t('home.lead')}</p>
<p class="actions">${link('#install', t('home.install'), 'button')} ${link(demo, t('home.demo'), 'quiet')} ${link(page('features'), t('home.allFeatures'), 'quiet')}</p>
</div>
</div>
<div class="wrap window">
<fieldset class="ports-bar">
<legend class="sr-only">${t('portals.legend')}</legend>
<span class="host" dir="ltr">https://panel.example.com:</span>
<span class="ports" dir="ltr">
${PORTALS.map(({ id, name, port }) => `<label><input type="radio" name="portal" value="${id}"${id === SHOWN_FIRST ? ' checked' : ''}><span>${port}<span class="sr-only"> ${name}</span></span></label>`).join('\n')}
</span>
</fieldset>
${PORTALS.map(({ id, name }) => `<figure class="portal portal-${id}">
<figcaption><strong>${ltr(name)}</strong> <strong>${t(`portals.${id}.who`)}</strong> <span>${t(`portals.${id}.what`)}</span></figcaption>
${image(id, kit.locale, t(`portals.${id}.alt`), PICTURES[id], id === SHOWN_FIRST)}
</figure>`).join('\n')}
</div>
</section>
<section class="wrap">
<ul class="facts">
${kit.groups('facts').map((key) => item(key)).join('\n')}
</ul>
</section>
<section class="deep" id="difference">
<div class="wrap">
<h2>${t('difference.heading')}</h2>
<p class="intro">${t('difference.lead')}</p>
<div class="lead-story">
<div class="story-text">
<h3>${t('difference.firewall.name')}</h3>
<p>${t('difference.firewall.text')}</p>
</div>
<ul class="side-points">
${['attack', 'flood', 'rules'].map((name) => item(`difference.${name}`)).join('\n')}
</ul>
</div>
${shot(kit, 'firewall', t('difference.firewall.alt'))}
</div>
</section>
<section class="wrap pair">
${['cleaner', 'repair'].map((name) => `<article>
<h3>${t(`difference.${name}.name`)}</h3>
<p>${t(`difference.${name}.text`)}</p>
${shot(kit, name, t(`difference.${name}.alt`))}
</article>`).join('\n')}
</section>
<section class="wrap story">
<div class="story-text">
<h3>${t('difference.database.name')}</h3>
<p>${t('difference.database.text')}</p>
${more(kit, 'security', 'difference.more')}
</div>
${shot(kit, 'database', t('difference.database.alt'))}
</section>
<section class="band">
<div class="wrap story story-turned">
<div class="story-text">
<h2>${t('movingShort.heading')}</h2>
<p>${t('movingShort.lead')}</p>
<ul class="stack">
${kit.groups('movingShort').map((key) => item(key)).join('\n')}
</ul>
${more(kit, 'moving', 'movingShort.more')}
</div>
${shot(kit, 'move', t('movingShort.alt'))}
</div>
</section>
<section class="mirror">
<div class="wrap">
<h2>${t('languages.heading')}</h2>
<p class="intro">${t('languages.text')}</p>
</div>
<div class="mirrored" role="img" aria-label="${t('languages.alt')}" dir="ltr">
${['en', 'ar'].map((language) => image('overview', language, '', PICTURES.overview)).join('\n')}
</div>
</section>
<section class="wrap story">
<div class="story-text">
<h2>${t('automation.heading')}</h2>
<p>${t('automation.text', { commands: kit.commands() })}</p>
</div>
${code(kit, Object.entries(CALLS), `<fieldset class="calls"><legend class="sr-only">${t('automation.legend')}</legend>${Object.keys(CALLS).map((name, index) => `<label><input type="radio" name="call" value="${name}"${index ? '' : ' checked'}><span>${t(`automation.${name}`)}</span></label>`).join('')}</fieldset>`)}
</section>
<section class="band">
<div class="wrap split">
<div class="story-text">
<h2>${t('updates.heading')}</h2>
<p>${t('updates.text')}</p>
</div>
<div class="news">
<h2>${t('news.heading')}</h2>
${['later', 'earlier'].map((name) => `<h3>${ltr(node(`news.${name}.version`))} <time datetime="${node(`news.${name}.date`)}">${ltr(node(`news.${name}.date`))}</time></h3>
${points(kit, `news.${name}.items`)}`).join('\n')}
<p class="more">${link(`${repository}/releases`, t('news.all'))}</p>
</div>
</div>
</section>
<section class="wrap">
<h2>${t('daily.heading')}</h2>
<ul class="items">
${kit.groups('daily').map((key) => item(key)).join('\n')}
</ul>
${more(kit, 'features', 'daily.more')}
</section>
${installBand(kit)}
<section class="wrap split" id="questions">
<h2>${t('questions.heading')}</h2>
<div class="questions">
${kit.groups('questions').map((key) => `<details><summary>${t(`${key}.ask`)}</summary><p>${t(`${key}.answer`, {
    status: link(file('docs/STATUS.md'), t('questions.status')), moving: link(page('moving'), t('questions.moving')),
    issues: link(`${repository}/issues`, t('questions.issues')), policy: link(file('SECURITY.md'), t('questions.policy')),
  })}</p></details>`).join('\n')}
${more(kit, 'questions', 'questions.all')}
</div>
</section>`
}

export function featuresPage(kit) {
  const { t, link } = kit
  const parts = kit.groups('features.parts')
  const id = (key) => key.split('.').at(-1)
  const values = { commands: kit.commands(), operations: kit.operations() }
  return `${cover(kit, 'features')}
<div class="wrap parts">
<nav class="index" aria-label="${t('features.index')}">
${parts.map((key) => link(`#${id(key)}`, t(`${key}.name`))).join('\n')}
</nav>
<div>
${parts.map((key) => `<section class="part" id="${id(key)}">
<h2>${t(`${key}.name`)}</h2>
<p class="intro">${t(`${key}.lead`)}</p>
${shot(kit, PART_PICTURES[id(key)], t(`${key}.alt`))}
<ul class="items items-two">
${kit.groups(`${key}.items`).map((item) => named(kit, 'li')(item, values)).join('\n')}
</ul>
</section>`).join('\n')}
</div>
</div>
${installBand(kit)}`
}

export function securityPage(kit) {
  const { t, link, file } = kit
  const pictures = { network: 'network', websites: 'events', cleaner: 'cleaning' }
  const gates = kit.groups('security')
  return `${cover(kit, 'security')}
<section class="wrap">
<h2 class="sr-only">${t('security.path')}</h2>
<ol class="gates">
${gates.map((key) => {
    const name = key.split('.').at(-1)
    return `<li${pictures[name] ? ' class="with-shot"' : ''}>
<div class="story-text">
<h3>${t(`${key}.name`)}</h3>
<p>${t(`${key}.text`)}</p>
${points(kit, `${key}.points`, { policy: link(file('SECURITY.md'), t('security.policy')) })}
</div>
${pictures[name] ? shot(kit, pictures[name], t(`${key}.alt`)) : ''}
</li>`
  }).join('\n')}
</ol>
</section>
${installBand(kit)}`
}

export function movingPage(kit) {
  const { t, ltr, link, file } = kit
  const inPlace = (systems) => !systems ? t('moving.matrix.no')
    : Object.keys(systems).length === 0 ? t('moving.matrix.planOnly')
    : Object.entries(systems).map(([name, list]) => `<span class="system">${ltr(`${name} ${list.join(', ')}`)}</span>`).join(' ')
  const row = (from, transfer, place) => `<tr><th scope="row">${from}</th><td>${transfer}</td><td>${place}</td></tr>`
  const step = named(kit, 'li')
  return `${cover(kit, 'moving')}
<section class="wrap">
<h2>${t('moving.ways.heading')}</h2>
<ul class="ways">
${kit.groups('moving.ways').map((key) => `<li><strong>${t(`${key}.name`)}</strong><span>${t(`${key}.text`)}</span><span class="from">${t(`${key}.from`)}</span></li>`).join('\n')}
</ul>
</section>
<section class="band">
<div class="wrap story">
<div>
<h2>${t('moving.steps.heading')}</h2>
<ol class="steps">
${kit.groups('moving.steps').map((key) => step(key)).join('\n')}
</ol>
</div>
${shot(kit, 'report', t('moving.steps.alt'))}
</div>
</section>
<section class="wrap split">
<div class="story-text">
<h2>${t('moving.what.heading')}</h2>
<p>${t('moving.what.lead')}</p>
</div>
${points(kit, 'moving.what.items')}
</section>
<section class="band">
<div class="wrap">
<h2>${t('moving.matrix.heading')}</h2>
<p class="intro">${t('moving.matrix.lead')}</p>
<table class="moves">
<thead><tr><th scope="col">${t('moving.matrix.source')}</th><th scope="col">${t('moving.matrix.transfer')}</th><th scope="col">${t('moving.matrix.inPlace')}</th></tr></thead>
<tbody>
${Object.entries(CONVERSIONS).map(([panel, systems]) => row(ltr(panel), t('moving.matrix.yes'), inPlace(systems))).join('\n')}
${row(t('moving.matrix.plain'), t('moving.matrix.yes'), t('moving.matrix.planOnly'))}
${row(t('moving.matrix.sibling'), t('moving.matrix.live'), t('moving.matrix.none'))}
</tbody>
</table>
<p class="note">${t('moving.matrix.note', { guide: link(file('docs/CONVERT.md'), t('moving.matrix.guide')) })}</p>
</div>
</section>
<section class="wrap split">
<div class="story-text">
<h2>${t('moving.before.heading')}</h2>
<p>${t('moving.before.text')}</p>
</div>
<ol class="steps">
${kit.groups('moving.before').map((key) => step(key, { status: key.endsWith('.study') ? link(file('docs/STATUS.md'), t('moving.before.study.status')) : '' })).join('\n')}
</ol>
</section>
${installBand(kit)}`
}

export function notFoundPage(kit) {
  const { t, link, page } = kit
  // One file answers in both languages: the address says nothing certain about the reader's.
  const heading = kit.locale === 'en' ? 'h1' : 'h2'
  return `<section class="wrap missing" lang="${kit.locale}" dir="${kit.locale === 'ar' ? 'rtl' : 'ltr'}">
<${heading}>${t('notFound.heading')}</${heading}>
<p>${t('notFound.text')}</p>
<p class="links">${link(page(''), t('notFound.home'))} ${['features', 'security', 'moving', 'compare', 'install'].map((name) => link(page(name), t(`nav.${name}`))).join(' ')}</p>
</section>`
}
