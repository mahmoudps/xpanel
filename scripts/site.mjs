#!/usr/bin/env node
// The project's website: one static page in English (docs/index.html) and one in Arabic (docs/ar/index.html),
// served from docs/ together with the install command page. The pictures in docs/site/ come from a running panel.
//
//   node scripts/site.mjs page     write both pages and copy the fonts they use
//   node scripts/site.mjs check    fail when a page or a font is not what `page` writes
import { copyFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { buildCommand, defaultChoices, readInstallerModel, tokenCss } from './install-command.mjs'

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)))
const SOURCE = join(ROOT, 'scripts/site')
const ADDRESS = 'https://xpanel.atyaf.co'
const REPOSITORY = 'https://github.com/mahmoudps/xpanel'
const FONT_SOURCE = join(ROOT, 'apps/ui/public/fonts/plex')
const FONTS = [
  'IBMPlexSans-Regular.woff2', 'IBMPlexSans-SemiBold.woff2', 'IBMPlexSansArabic-Regular.woff2',
  'IBMPlexSansArabic-SemiBold.woff2', 'IBMPlexMono-Regular.woff2', 'LICENSE',
]
export const PAGES = { en: 'docs/index.html', ar: 'docs/ar/index.html' }
const PORTALS = [
  { id: 'account', name: 'xPanel', port: 2083 }, { id: 'server', name: 'xWHM', port: 2087 }, { id: 'mail', name: 'xMail', port: 2096 },
]
const SHOWN_FIRST = 'server'
export const SYSTEMS = {
  Ubuntu: ['22.04', '24.04', '26.04'], Debian: ['12', '13'], AlmaLinux: ['8', '9', '10'], 'Rocky Linux': ['8', '9', '10'], 'CentOS Stream': ['9', '10'],
}
/** The systems a conversion in place is open on, as docs/CONVERT.md lists them; a panel without any is planned only. */
export const CONVERSIONS = {
  cPanel: {}, Plesk: {},
  DirectAdmin: { AlmaLinux: ['9'] },
  HestiaCP: { Ubuntu: ['22.04', '24.04', '26.04'], Debian: ['12', '13'] },
  CyberPanel: { Ubuntu: ['22.04', '24.04', '26.04'], AlmaLinux: ['8', '9', '10'], 'Rocky Linux': ['8'] },
  aaPanel: { Ubuntu: ['22.04', '24.04'], Debian: ['12'], 'Rocky Linux': ['9'] },
}
/** The pictures of the page with the size of their wide form: a whole window, or the page without its side menu. */
export const PICTURES = {
  account: { width: 1280, height: 800 }, server: { width: 1280, height: 800 }, mail: { width: 1280, height: 800 },
  firewall: { width: 1000, height: 700 }, repair: { width: 1000, height: 700 },
}
const PHONE = { width: 390, height: 640 }

const escape = (text) => text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('"', '&quot;')
const ltr = (text) => `<bdi dir="ltr">${escape(text)}</bdi>`

export function renderPage(locale) {
  const messages = JSON.parse(readFileSync(join(SOURCE, `${locale}.json`), 'utf8'))
  // A message as HTML; each {name} becomes the HTML given for it.
  const t = (key, parts = {}) => {
    const text = key.split('.').reduce((node, part) => node?.[part], messages)
    if (typeof text !== 'string') throw new Error(`no message ${key} in ${locale}.json`)
    return text.split(/\{(\w+)\}/).map((part, index) => index % 2 ? parts[part] : escape(part)).join('')
  }
  const base = locale === 'en' ? '' : '../'
  const other = locale === 'en' ? 'ar' : 'en'
  const link = (href, text, className = '') => `<a${className && ` class="${className}"`} href="${href}">${text}</a>`
  const file = (path) => `${REPOSITORY}/blob/main/${path}`
  const model = readInstallerModel()
  const command = buildCommand(model, defaultChoices(model)).oneLine
  const picture = (name, alt, first = false) => {
    const { width, height } = PICTURES[name]
    const source = (form, theme) => `${base}site/${name}-${locale}-${theme}-${form}.webp`
    return `<picture>
<source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="${source('phone', 'dark')}" width="${PHONE.width}" height="${PHONE.height}">
<source media="(max-width: 640px)" srcset="${source('phone', 'light')}" width="${PHONE.width}" height="${PHONE.height}">
<source media="(prefers-color-scheme: dark)" srcset="${source('wide', 'dark')}" width="${width}" height="${height}">
<img src="${source('wide', 'light')}" alt="${alt}" width="${width}" height="${height}"${first ? ' fetchpriority="high"' : ' loading="lazy"'}>
</picture>`
  }
  const inPlace = (systems) => Object.keys(systems).length === 0
    ? t('moving.planOnly')
    : Object.entries(systems).map(([name, list]) => `<span class="system">${ltr(`${name} ${list.join(', ')}`)}</span>`).join(' ')
  const row = (from, transfer, place) => `<tr><th scope="row">${from}</th><td>${transfer}</td><td>${place}</td></tr>`
  const steps = { study: { status: link(file('docs/STATUS.md'), t('before.study.status')) } }
  const canonical = `${ADDRESS}/${locale === 'en' ? '' : 'ar/'}`
  return `<!doctype html>
<html lang="${locale}" dir="${locale === 'ar' ? 'rtl' : 'ltr'}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${t('page.title')}</title>
<meta name="description" content="${t('page.description')}">
<link rel="canonical" href="${canonical}">
<link rel="alternate" hreflang="en" href="${ADDRESS}/">
<link rel="alternate" hreflang="ar" href="${ADDRESS}/ar/">
<link rel="alternate" hreflang="x-default" href="${ADDRESS}/">
<meta property="og:type" content="website">
<meta property="og:site_name" content="xPanel">
<meta property="og:title" content="${t('page.title')}">
<meta property="og:description" content="${t('page.description')}">
<meta property="og:url" content="${canonical}">
<meta property="og:image" content="${ADDRESS}/site/share.png">
<meta property="og:image:width" content="1280">
<meta property="og:image:height" content="640">
<meta name="twitter:card" content="summary_large_image">
<link rel="icon" type="image/svg+xml" href="${base}site/mark.svg">
<style>
${FONTS.filter((name) => name.endsWith('.woff2')).map((name) => {
    const [family, weight] = name.replace('.woff2', '').split('-')
    const words = family.replace('IBMPlex', 'IBM Plex ').replace('SansArabic', 'Sans Arabic')
    return `@font-face { font-family: '${words}'; font-weight: ${weight === 'SemiBold' ? 600 : 400}; font-display: swap; src: url('${base}site/fonts/${name}') format('woff2'); }`
  }).join('\n')}
${tokenCss()}
${readFileSync(join(SOURCE, 'site.css'), 'utf8').trim()}
</style>
</head>
<body>
<a class="skip" href="#content">${t('page.skip')}</a>
<header class="top">
<div class="wrap">
<a class="brand" href="./" aria-label="${t('page.home')}"><img src="${base}site/mark-on-color.svg" alt="" width="32" height="32"><bdi lang="en" dir="ltr">xPanel</bdi></a>
<nav aria-label="${t('page.nav')}">
${['features', 'systems', 'moving', 'install'].map((id) => link(`#${id}`, t(`nav.${id}`))).join('\n')}
</nav>
<a class="language" id="language" href="${locale === 'en' ? 'ar/' : '../'}" lang="${other}" hreflang="${other}" data-locale="${other}">${t('page.otherLanguage')}</a>
</div>
</header>
<main id="content">
<section class="cover">
<div class="wrap opening">
<h1>${t('opening.heading')}</h1>
<div class="opening-side">
<p>${t('opening.lead')}</p>
<p class="actions">${link('#install', t('opening.install'), 'button')} ${link(REPOSITORY, t('opening.source'), 'quiet')}</p>
</div>
</div>
<div class="wrap window">
<fieldset class="address">
<legend class="sr-only">${t('portals.legend')}</legend>
<span class="host" dir="ltr">https://panel.example.com:</span>
<span class="ports" dir="ltr">
${PORTALS.map(({ id, name, port }) => `<label><input type="radio" name="portal" value="${id}"${id === SHOWN_FIRST ? ' checked' : ''}><span>${port}<span class="sr-only"> ${name}</span></span></label>`).join('\n')}
</span>
</fieldset>
${PORTALS.map(({ id, name }) => `<figure class="portal portal-${id}">
<figcaption><strong>${ltr(name)}</strong> <strong>${t(`portals.${id}.who`)}</strong> <span>${t(`portals.${id}.what`)}</span></figcaption>
${picture(id, t(`portals.${id}.alt`), id === SHOWN_FIRST)}
</figure>`).join('\n')}
</div>
</section>
<section class="wrap story" id="features">
<div class="story-text">
<h2>${t('firewall.heading')}</h2>
<p>${t('firewall.text')}</p>
<p>${t('firewall.more')}</p>
</div>
${picture('firewall', t('firewall.alt'))}
</section>
<section class="wrap story story-turned">
<div class="story-text">
<h2>${t('repair.heading')}</h2>
<p>${t('repair.text')}</p>
<p>${t('repair.more')}</p>
</div>
${picture('repair', t('repair.alt'))}
</section>
<section class="wrap">
<h2>${t('features.heading')}</h2>
<dl class="features">
${Object.keys(messages.features).filter((key) => key !== 'heading').map((key) => `<div><dt>${t(`features.${key}.name`)}</dt><dd>${t(`features.${key}.text`)}</dd></div>`).join('\n')}
</dl>
</section>
<section class="band" id="systems">
<div class="wrap split">
<div>
<h2>${t('systems.heading')}</h2>
<p>${t('systems.text')}</p>
</div>
<table>
<thead><tr><th scope="col">${t('systems.family')}</th><th scope="col">${t('systems.versions')}</th></tr></thead>
<tbody>
${Object.entries(SYSTEMS).map(([name, list]) => `<tr><th scope="row">${ltr(name)}</th><td>${ltr(list.join(', '))}</td></tr>`).join('\n')}
</tbody>
</table>
</div>
</section>
<section class="wrap" id="moving">
<h2>${t('moving.heading')}</h2>
<p class="intro">${t('moving.text')}</p>
<table class="moves">
<thead><tr><th scope="col">${t('moving.source')}</th><th scope="col">${t('moving.transfer')}</th><th scope="col">${t('moving.inPlace')}</th></tr></thead>
<tbody>
${Object.entries(CONVERSIONS).map(([panel, systems]) => row(ltr(panel), t('moving.yes'), inPlace(systems))).join('\n')}
${row(t('moving.plain'), t('moving.yes'), t('moving.planOnly'))}
${row(t('moving.sibling'), t('moving.live'), t('moving.none'))}
</tbody>
</table>
<p class="note">${t('moving.note', { guide: link(file('docs/CONVERT.md'), t('moving.guide')) })}</p>
</section>
<section class="wrap before">
<div>
<h2>${t('before.heading')}</h2>
<p>${t('before.text')}</p>
</div>
<ol>
${Object.keys(messages.before).filter((key) => typeof messages.before[key] === 'object').map((key) => `<li><strong>${t(`before.${key}.name`)}</strong><span>${t(`before.${key}.text`, steps[key])}</span></li>`).join('\n')}
</ol>
</section>
<section class="band" id="install">
<div class="wrap">
<h2>${t('install.heading')}</h2>
<p class="intro">${t('install.text')}</p>
<div class="code">
<div class="code-bar"><span id="code-title">${t('install.terminal')}</span><button type="button" id="copy" data-copied="${t('install.copied')}" data-failed="${t('install.copyFailed')}">${t('install.copy')}</button></div>
<pre id="command" dir="ltr" tabindex="0" aria-labelledby="code-title"><code>${escape(command)}</code></pre>
</div>
<p class="sr-only" id="copy-state" role="status"></p>
<div class="split needs">
<div>
<h3>${t('install.needs')}</h3>
<ul>
<li>${t('install.needServer')}</li>
<li>${t('install.needSize')}</li>
<li>${t('install.needPorts', { ports: ltr('80, 443, 2083, 2087, 2096') })}</li>
</ul>
</div>
<p class="actions">${link(`${base}install/?lang=${locale}`, t('install.options'), 'button')} ${link(file('docs/INSTALL.md'), t('install.guide'), 'quiet')}</p>
</div>
</div>
</section>
</main>
<footer class="wrap">
<p>${t('footer.about', { founder: link('https://www.linkedin.com/in/mahmoudps', t('footer.founder')), company: link('https://atyaf.co', t('footer.company')) })}</p>
<nav aria-label="${t('footer.links')}">
${link(REPOSITORY, t('nav.source'))}
${link(`${REPOSITORY}/releases`, t('footer.releases'))}
${link(file('docs/OPERATIONS.md'), t('footer.guide'))}
${link(file('SECURITY.md'), t('footer.security'))}
<a id="license-open" href="${file('LICENSE')}">${t('footer.license')}</a>
${link(file('COMMERCIAL-LICENSE.md'), t('footer.commercial'))}
${link(file('TRADEMARKS.md'), t('footer.name'))}
</nav>
<p class="marks">${t('footer.marks')}</p>
</footer>
<dialog id="license" aria-labelledby="license-title">
<form method="dialog"><h2 id="license-title">${t('license.title')}</h2><button aria-label="${t('license.close')}">×</button></form>
<p>${t('license.lead')}</p>
${[['may', 'mayRun', 'mayChange', 'mayShare'], ['must', 'mustKeep', 'mustPublish'], ['permission', 'permissionName', 'permissionClosed']].map(([title, ...items]) => `<h3>${t(`license.${title}`)}</h3>
<ul>${items.map((item) => `<li>${t(`license.${item}`)}</li>`).join('')}</ul>`).join('\n')}
<p class="marks">${t('license.warranty')}</p>
<p class="links">${link(ADDRESS, t('license.website'))} ${link(REPOSITORY, t('license.sourceCode'))} ${link(file('LICENSE'), t('license.text'))} ${link(file('COMMERCIAL-LICENSE.md'), t('license.commercial'))}</p>
</dialog>
<script>
${readFileSync(join(SOURCE, 'site.js'), 'utf8').trim()}
</script>
</body>
</html>
`
}

const isMain = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const command = process.argv[2]
  const fontPath = (name) => join(ROOT, 'docs/site/fonts', name)
  if (command === 'page') {
    for (const [locale, path] of Object.entries(PAGES)) {
      mkdirSync(dirname(join(ROOT, path)), { recursive: true })
      writeFileSync(join(ROOT, path), renderPage(locale))
    }
    mkdirSync(join(ROOT, 'docs/site/fonts'), { recursive: true })
    for (const name of FONTS) copyFileSync(join(FONT_SOURCE, name), fontPath(name))
  } else if (command === 'check') {
    const stale = [
      ...Object.entries(PAGES).filter(([locale, path]) => !existsSync(join(ROOT, path)) || readFileSync(join(ROOT, path), 'utf8') !== renderPage(locale)).map(([, path]) => path),
      ...FONTS.filter((name) => !existsSync(fontPath(name)) || !readFileSync(fontPath(name)).equals(readFileSync(join(FONT_SOURCE, name)))).map((name) => `docs/site/fonts/${name}`),
    ]
    if (stale.length) {
      console.error(`out of date, run node scripts/site.mjs page: ${stale.join(', ')}`)
      process.exitCode = 1
    }
  } else {
    console.error('usage: node scripts/site.mjs page | check')
    process.exitCode = 2
  }
}
