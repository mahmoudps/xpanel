#!/usr/bin/env node
// The project's website: static pages in English (docs/) and Arabic (docs/ar/).
// The texts are in scripts/site/{en,ar}.json. The pictures in docs/site/ come from a running panel.
//
//   node scripts/site.mjs page     write the pages, their style, script and fonts
//   node scripts/site.mjs check    fail when a written file is not what `page` writes
//   node scripts/site.mjs announce    after publishing: tell the search engines of IndexNow (Bing and others) that the pages changed
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { questionGroups, questionsPage } from './site/answers.mjs'
import { comparePage } from './site/compare.mjs'
import { installPage, installScript } from './site/install.mjs'
import { CONVERSIONS, SYSTEMS, featuresPage, homePage, movingPage, notFoundPage, securityPage } from './site/pages.mjs'

const ROOT = resolve(fileURLToPath(new URL('..', import.meta.url)))
const SOURCE = join(ROOT, 'scripts/site')
export const ADDRESS = 'https://xpanel.atyaf.co'
const REPOSITORY = 'https://github.com/mahmoudps/xpanel'
const DEMO = 'https://demo.xpanel.atyaf.co/'
/** Proves to IndexNow that a message about this website comes from it; the file of this name is public by design. */
const INDEXNOW_KEY = 'e0bbc34444c1d41f73c76e849a0c63be'
const PANEL_FONTS = join(ROOT, 'apps/ui/public/fonts/plex')
const FONTS = {
  'IBMPlexSans-Regular.woff2': { family: 'IBM Plex Sans', weight: 400, from: PANEL_FONTS },
  'IBMPlexSans-SemiBold.woff2': { family: 'IBM Plex Sans', weight: 600, from: PANEL_FONTS },
  'IBMPlexMono-Regular.woff2': { family: 'IBM Plex Mono', weight: 400, from: PANEL_FONTS },
  'Tajawal-Medium.woff2': { family: 'Tajawal', weight: 400, from: join(SOURCE, 'fonts') },
  'Tajawal-Bold.woff2': { family: 'Tajawal', weight: 600, from: join(SOURCE, 'fonts') },
}
const LOCALES = ['en', 'ar']
const RENDERERS = { '': homePage, features: featuresPage, security: securityPage, moving: movingPage, compare: comparePage, install: installPage, questions: questionsPage }
const IN_HEADER = ['features', 'security', 'moving', 'compare', 'install']
/** Every page: its path below docs/, its language and its name; the home page has no name. */
export const PAGES = LOCALES.flatMap((locale) => Object.keys(RENDERERS).map((name) => (
  { locale, name, path: ['docs', locale === 'ar' && 'ar', name, 'index.html'].filter(Boolean).join('/') }
)))
/** The group of the catalogue that holds the title and the description of a page, where its name differs. */
export const KEYS = { '': 'home', questions: 'answers' }
const NOT_FOUND = 'docs/404.html'

const escape = (text) => text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('"', '&quot;')
export const messagesOf = (locale) => JSON.parse(readFileSync(join(SOURCE, `${locale}.json`), 'utf8'))
const operations = () => ['server', 'account', 'mailbox']
  .map((name) => JSON.parse(readFileSync(join(ROOT, `packages/sdk/openapi/${name}.json`), 'utf8')).paths)
  .flatMap((paths) => Object.values(paths))
  .reduce((sum, path) => sum + ['get', 'post', 'put', 'patch', 'delete'].filter((method) => method in path).length, 0)
/** Commands of `xwhmapi list` and `xuapi list` on a server, rounded down. */
export const COMMANDS = 1300

function tokenCss() {
  const tokens = JSON.parse(readFileSync(join(ROOT, 'apps/ui/src/tokens/tokens.json'), 'utf8'))
  const kebab = (name) => name.replace(/[A-Z0-9]+/g, (m) => `-${m.toLowerCase()}`)
  const block = (colors) => Object.entries(colors).map(([name, value]) => `  --${kebab(name)}: ${value};`).join('\n')
  const fonts = tokens.typography.fonts
  return [
    `:root {\n  color-scheme: light dark;\n${block(tokens.colors.light)}\n  --font-en: ${fonts.sansEn};\n  --font-ar: ${fonts.sansAr};\n  --font-mono: ${fonts.mono};\n  --radius-control: ${tokens.radii.control};\n  --radius-card: ${tokens.radii.card};\n  --target: ${tokens.layout.touchTargetMin};\n}`,
    `@media (prefers-color-scheme: dark) {\n  :root {\n${block(tokens.colors.dark).replace(/^/gm, '  ')}\n  }\n}`,
  ].join('\n')
}

function styleSheet() {
  const faces = Object.entries(FONTS).map(([file, { family, weight }]) =>
    `@font-face { font-family: '${family}'; font-weight: ${weight}; font-display: swap; src: url('fonts/${file}') format('woff2'); }`)
  return `${faces.join('\n')}\n${tokenCss()}\n${readFileSync(join(SOURCE, 'site.css'), 'utf8')}`
}
const script = (name) => readFileSync(join(SOURCE, name), 'utf8')
// A page asks for the style and script it was written with, also while an older copy is still in a cache.
const stamp = (text) => createHash('sha256').update(text).digest('hex').slice(0, 8)

/** What a page is written with: its words, links and pictures. `base` leads from the page to docs/. */
function tools(locale, base) {
  const messages = messagesOf(locale)
  const node = (key) => key.split('.').reduce((at, part) => at?.[part], messages)
  // A message as HTML; each {name} becomes the HTML given for it.
  const t = (key, parts = {}) => {
    const text = node(key)
    if (typeof text !== 'string') throw new Error(`no message ${key} in ${locale}.json`)
    return text.split(/\{(\w+)\}/).map((part, index) => {
      if (index % 2 && !(part in parts)) throw new Error(`${key} asks for {${part}}`)
      return index % 2 ? parts[part] : escape(part)
    }).join('')
  }
  const ltr = (text) => `<bdi dir="ltr">${escape(text)}</bdi>`
  const link = (href, text, className = '') => `<a${className && ` class="${className}"`} href="${href}">${text}</a>`
  const page = (name) => `${base}${locale === 'ar' ? 'ar/' : ''}${name ? `${name}/` : ''}` || './'
  const file = (path) => `${REPOSITORY}/blob/main/${path}`
  const image = (name, language, alt, { wide, phone }, first) => {
    const source = (form, theme) => `${base}site/${name}-${language}-${theme}-${form}.webp`
    const size = ([width, height]) => `width="${width}" height="${height}"`
    return `<picture>
<source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="${source('phone', 'dark')}" ${size(phone)}>
<source media="(max-width: 640px)" srcset="${source('phone', 'light')}" ${size(phone)}>
<source media="(prefers-color-scheme: dark)" srcset="${source('wide', 'dark')}" ${size(wide)}>
<img src="${source('wide', 'light')}" alt="${alt}" ${size(wide)}${first ? ' fetchpriority="high"' : ' loading="lazy" decoding="async"'}>
</picture>`
  }
  return {
    locale, base, node, t, ltr, link, page, file, image, escape,
    repository: REPOSITORY,
    /** The public demo, in the language of the page. */
    demo: `${DEMO}?lang=${locale}`,
    /** The keys below `key` whose value is a group of messages, in the order of the catalogue. */
    groups: (key) => Object.keys(node(key)).filter((name) => typeof node(key)[name] === 'object').map((name) => `${key}.${name}`),
    operations: () => ltr(operations().toLocaleString('en-US')),
    commands: () => ltr(COMMANDS.toLocaleString('en-US')),
  }
}

const addressOf = (locale, name) => `${ADDRESS}/${locale === 'ar' ? 'ar/' : ''}${name && `${name}/`}`
const plain = (html) => html.replace(/<[^>]+>/g, '').replaceAll('&quot;', '"').replaceAll('&lt;', '<').replaceAll('&amp;', '&')

/** What a page states, in the words of schema.org: only what the page itself shows. */
function structuredData(kit, name, address) {
  const { t, locale } = kit
  const text = (key) => plain(t(key))
  const id = (part) => `${ADDRESS}/#${part}`
  const title = text(`${KEYS[name] ?? name}.title`)
  const page = { '@type': name === 'questions' ? 'FAQPage' : 'WebPage', '@id': address(locale), url: address(locale), name: title, description: text(`${KEYS[name] ?? name}.description`), inLanguage: locale, isPartOf: { '@id': id('website') }, about: { '@id': id('software') } }
  const graph = [page]
  if (name) {
    page.breadcrumb = { '@type': 'BreadcrumbList', itemListElement: [{ '@type': 'ListItem', position: 1, name: 'xPanel', item: addressOf(locale, '') }, { '@type': 'ListItem', position: 2, name: title }] }
  } else {
    const person = { '@type': 'Person', '@id': id('founder'), name: text('footer.founder'), url: 'https://www.linkedin.com/in/mahmoudps', worksFor: { '@type': 'Organization', name: text('footer.company'), url: 'https://atyaf.co' } }
    graph.push({ '@type': 'WebSite', '@id': id('website'), url: `${ADDRESS}/`, name: 'xPanel', inLanguage: LOCALES, publisher: { '@id': id('founder') } }, person, {
      '@type': 'SoftwareApplication', '@id': id('software'), name: 'xPanel', url: `${ADDRESS}/`, description: text('home.description'),
      applicationCategory: 'UtilitiesApplication', applicationSubCategory: 'Web hosting control panel', operatingSystem: Object.keys(SYSTEMS).join(', '),
      softwareVersion: text('news.later.version'), datePublished: text('news.later.date'), downloadUrl: `${REPOSITORY}/releases/latest`, releaseNotes: `${REPOSITORY}/releases`,
      isAccessibleForFree: true, offers: { '@type': 'Offer', price: '0', priceCurrency: 'USD' }, license: 'https://www.gnu.org/licenses/agpl-3.0.html',
      inLanguage: LOCALES, screenshot: `${ADDRESS}/site/server-${locale}-light-wide.webp`, featureList: kit.groups('features.parts').map((key) => text(`${key}.name`)),
      sameAs: REPOSITORY, author: { '@id': id('founder') },
    })
  }
  if (name === 'questions') {
    page.mainEntity = questionGroups(kit).flatMap(({ questions }) => questions).map(({ ask, answer }) => ({ '@type': 'Question', name: plain(ask), acceptedAnswer: { '@type': 'Answer', text: plain(answer) } }))
  }
  return { '@context': 'https://schema.org', '@graph': graph }
}

/** docs/llms.txt: what xPanel is, in plain text, for a program that reads the website for somebody (llmstxt.org). */
function plainSummary() {
  const kit = tools('en', '')
  const text = (key, parts) => plain(kit.t(key, parts))
  const pages = (locale) => Object.keys(RENDERERS).map((name) => {
    const { title, description } = messagesOf(locale)[KEYS[name] ?? name]
    return `- [${title}](${addressOf(locale, name)}): ${description}`
  }).join('\n')
  const guides = { 'docs/INSTALL.md': 'Installation', 'docs/CONVERT.md': 'Conversion of a server in place', 'docs/OPERATIONS.md': 'Operation of a server', 'docs/STATUS.md': 'What was tried, on which system', 'docs/API-PLATFORM.md': 'API, SDKs and commands', 'SECURITY.md': 'Security policy' }
  return `# xPanel

> ${text('home.description')}

- License: AGPL-3.0, free of charge, without a limit on accounts
- Newest release: ${text('news.later.version')} (${text('news.later.date')})
- Systems: ${Object.entries(SYSTEMS).map(([name, versions]) => `${name} ${versions.join(', ')}`).join('; ')}; x86_64
- Moves accounts from: ${Object.keys(CONVERSIONS).join(', ')}, and Linux servers without a panel
- Portals: xPanel for account owners (port 2083), xWHM for the administrator and resellers (2087), xMail for mailboxes (2096)
- Languages: English and Arabic, with right-to-left pages
- Made by Mahmoud Matar, founder of Atyaf for Technology

## Pages

${pages('en')}

## Pages in Arabic

${pages('ar')}

## Guides

${Object.entries(guides).map(([path, name]) => `- [${name}](${kit.file(path)})`).join('\n')}
- [Public demo](${DEMO})
- [Source code](${REPOSITORY})

${questionGroups(kit).map(({ name, questions }) => `## ${plain(name)}\n\n${questions.map(({ ask, answer }) => `### ${plain(ask)}\n\n${plain(answer)}`).join('\n\n')}`).join('\n\n')}
`
}

export function renderPage(locale, name) {
  const missing = name === '404'
  const base = missing ? '/' : '../'.repeat((locale === 'ar') + (name !== ''))
  const kit = tools(locale, base)
  const { t, link, page, ltr, file } = kit
  const key = missing ? 'notFound' : KEYS[name] ?? name
  const other = locale === 'en' ? 'ar' : 'en'
  const address = (language) => addressOf(language, name)
  const body = missing ? LOCALES.map((language) => notFoundPage(tools(language, base))).join('\n') : RENDERERS[name](kit)
  const head = missing ? '<meta name="robots" content="noindex">' : `<meta name="description" content="${t(`${key}.description`)}">
<link rel="canonical" href="${address(locale)}">
<link rel="alternate" hreflang="en" href="${address('en')}">
<link rel="alternate" hreflang="ar" href="${address('ar')}">
<link rel="alternate" hreflang="x-default" href="${address('en')}">
<meta property="og:type" content="website">
<meta property="og:site_name" content="xPanel">
<meta property="og:locale" content="${locale === 'ar' ? 'ar_AR' : 'en_US'}">
<meta property="og:title" content="${t(`${key}.title`)}">
<meta property="og:description" content="${t(`${key}.description`)}">
<meta property="og:url" content="${address(locale)}">
<meta property="og:image" content="${ADDRESS}/site/share-${locale}.png">
<meta property="og:image:width" content="1280">
<meta property="og:image:height" content="640">
<meta name="twitter:card" content="summary_large_image">`
  const facts = missing ? '' : `\n<script type="application/ld+json">${JSON.stringify(structuredData(kit, name, address)).replaceAll('<', '\\u003c')}</script>`
  const fonts = locale === 'ar' ? ['Tajawal-Medium.woff2', 'Tajawal-Bold.woff2'] : ['IBMPlexSans-Regular.woff2', 'IBMPlexSans-SemiBold.woff2']
  return `<!doctype html>
<html lang="${locale}" dir="${locale === 'ar' ? 'rtl' : 'ltr'}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${t(`${key}.title`)}</title>
${head}
<meta name="theme-color" content="#0A6A5F" media="(prefers-color-scheme: light)">
<meta name="theme-color" content="#07423C" media="(prefers-color-scheme: dark)">
<link rel="icon" type="image/svg+xml" href="${base}site/mark.svg">
${fonts.map((font) => `<link rel="preload" href="${base}site/fonts/${font}" as="font" type="font/woff2" crossorigin>`).join('\n')}
<link rel="stylesheet" href="${base}site/site.css?${stamp(styleSheet())}">${facts}
</head>
<body>
<a class="skip" href="#content">${t('shell.skip')}</a>
<header class="top">
<div class="wrap">
<a class="brand" href="${page('')}" aria-label="${t('shell.home')}"><img src="${base}site/mark-on-color.svg" alt="" width="32" height="32"><bdi lang="en" dir="ltr">xPanel</bdi></a>
<nav aria-label="${t('shell.nav')}">
${IN_HEADER.map((item) => `<a href="${page(item)}"${item === name ? ' aria-current="page"' : ''}>${t(`nav.${item}`)}</a>`).join('\n')}
</nav>
<a class="language" id="language" href="${missing ? `/${other === 'ar' ? 'ar/' : ''}` : `${base}${other === 'ar' ? 'ar/' : ''}${name && `${name}/`}` || './'}" lang="${other}" hreflang="${other}" data-locale="${other}">${t('shell.otherLanguage')}</a>
</div>
</header>
<main id="content">
${body}
</main>
<footer class="wrap">
<p>${t('footer.about', { founder: link('https://www.linkedin.com/in/mahmoudps', t('footer.founder')), company: link('https://atyaf.co', t('footer.company')) })}</p>
<nav aria-label="${t('footer.links')}">
${link(kit.demo, t('footer.demo'))}
${link(REPOSITORY, 'GitHub')}
${link(`${REPOSITORY}/releases`, t('footer.releases'))}
${link(file('docs/OPERATIONS.md'), t('footer.guide'))}
${link(file('SECURITY.md'), t('footer.security'))}
<a id="license-open" href="${file('LICENSE')}">${t('footer.license')}</a>
${link(file('COMMERCIAL-LICENSE.md'), t('footer.commercial'))}
${link(file('TRADEMARKS.md'), t('footer.name'))}
</nav>
<p class="marks">${t('shell.sample')} ${t('footer.marks')}</p>
</footer>
<dialog id="license" aria-labelledby="license-title">
<form method="dialog"><h2 id="license-title">${t('license.title')}</h2><button aria-label="${t('license.close')}">×</button></form>
<p>${t('license.lead')}</p>
${[['may', 'mayRun', 'mayChange', 'mayShare'], ['must', 'mustKeep', 'mustPublish'], ['permission', 'permissionName', 'permissionClosed']].map(([title, ...items]) => `<h3>${t(`license.${title}`)}</h3>
<ul>${items.map((item) => `<li>${t(`license.${item}`)}</li>`).join('')}</ul>`).join('\n')}
<p class="marks">${t('license.warranty')}</p>
<p class="links">${link(ADDRESS, t('license.website'))} ${link(REPOSITORY, t('license.sourceCode'))} ${link(file('LICENSE'), t('license.text'))} ${link(file('COMMERCIAL-LICENSE.md'), t('license.commercial'))}</p>
</dialog>
<script src="${base}site/site.js?${stamp(script('site.js'))}" defer></script>${name === 'install' ? `\n<script src="${base}site/install.js?${stamp(installScript(script('install.js')))}" defer></script>` : ''}
</body>
</html>
`
}

/** Every file the website is made of, except the pictures, by its path in the repository. */
export function writtenFiles() {
  const files = new Map(PAGES.map(({ locale, name, path }) => [path, renderPage(locale, name)]))
  files.set(NOT_FOUND, renderPage('en', '404'))
  files.set('docs/site/site.css', styleSheet())
  files.set('docs/site/site.js', script('site.js'))
  files.set('docs/site/install.js', installScript(script('install.js')))
  files.set('docs/llms.txt', plainSummary())
  files.set(`docs/${INDEXNOW_KEY}.txt`, INDEXNOW_KEY)
  files.set('docs/robots.txt', `User-agent: *\nAllow: /\nSitemap: ${ADDRESS}/sitemap.xml\n`)
  files.set('docs/sitemap.xml', `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:xhtml="http://www.w3.org/1999/xhtml">
${PAGES.map(({ locale, name }) => `<url><loc>${addressOf(locale, name)}</loc><lastmod>${messagesOf('en').news.later.date}</lastmod>${LOCALES.map((other) => `<xhtml:link rel="alternate" hreflang="${other}" href="${addressOf(other, name)}"/>`).join('')}</url>`).join('\n')}
</urlset>
`)
  for (const [name, { from }] of Object.entries(FONTS)) files.set(`docs/site/fonts/${name}`, readFileSync(join(from, name)))
  files.set('docs/site/fonts/LICENSE', readFileSync(join(PANEL_FONTS, 'LICENSE')))
  files.set('docs/site/fonts/LICENSE-Tajawal', readFileSync(join(SOURCE, 'fonts/LICENSE')))
  return files
}

const isMain = process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const command = process.argv[2]
  if (command === 'page') {
    for (const [path, content] of writtenFiles()) {
      mkdirSync(dirname(join(ROOT, path)), { recursive: true })
      writeFileSync(join(ROOT, path), content)
    }
  } else if (command === 'check') {
    const stale = [...writtenFiles()].filter(([path, content]) => !existsSync(join(ROOT, path)) || !readFileSync(join(ROOT, path)).equals(Buffer.from(content))).map(([path]) => path)
    if (stale.length) {
      console.error(`out of date, run node scripts/site.mjs page: ${stale.join(', ')}`)
      process.exitCode = 1
    }
  } else if (command === 'announce') {
    const body = JSON.stringify({ host: new URL(ADDRESS).host, key: INDEXNOW_KEY, urlList: PAGES.map(({ locale, name }) => addressOf(locale, name)) })
    const answer = await fetch('https://api.indexnow.org/indexnow', { method: 'POST', headers: { 'content-type': 'application/json; charset=utf-8' }, body })
    console.log(`IndexNow answered ${answer.status}`)
    if (!answer.ok) process.exitCode = 1
  } else {
    console.error('usage: node scripts/site.mjs page | check | announce')
    process.exitCode = 2
  }
}
