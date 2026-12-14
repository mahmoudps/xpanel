/** Arabic-script type layer. LTR keeps the board stack, sizes, and tracking. */
import { LOCALES } from '@xpanel/core'

// Arabic-script locales from the registry; their pages and lang-tagged fragments use this layer.
const ARABIC_LANG = `:is(${LOCALES.filter(info => info.script === 'Arab').map(info => `[lang="${info.tag}"]`).join(', ')})`
const ARABIC_HTML = `html${ARABIC_LANG}`

export const BOARD_SANS_LTR = "'IBM Plex Sans', sans-serif"
export const BOARD_SANS_RTL = 'sans-serif'

const ARABIC_LETTER = /[\u0600-\u06FF\u0750-\u077F\u08A0-\u08FF\uFB50-\uFDFF\uFE70-\uFEFC]/

/** A whole sentence: Arabic words, digits, and punctuation, with no Latin identifier. */
export const isArabicSentence = (value: string): boolean => {
  const text = value.trim()
  if (!ARABIC_LETTER.test(text)) return false
  return !/[A-Za-z@/\\]/.test(text)
}

const ar = (selector: string): string => {
  const port = '.xp-board-port'
  const onPort = selector.startsWith(port)
    ? `.xp-board-port[dir=rtl]${selector.slice(port.length)}`
    : `[dir=rtl] ${selector}`
  return [`${ARABIC_HTML} ${selector}`, `html[dir=rtl] ${selector}`, onPort].join(',\n')
}

const size = (px: string): string => `.xp-bp-fs-${px.replace('px', '')}`

/** Body copy that is still 13–14px. Technical LTR islands, mono, controls, and pills stay put. */
const body13 = `:is(${size('13px')}, ${size('14px')}):not([dir="ltr"]):not(.xp-bp-mono):not(.xp-bp-pill):not(bdi[dir="ltr"]):not(code):not(kbd):not(dt):not(label):not(button):not(input):not(select):not(textarea):not(a):not(h1):not(h2):not(h3):not(h4):not(h5):not(h6):not(table):not(td):not(th)`

/** Section labels and captions. Pills and mono values are not captions. */
const caption = `:is(${size('11px')}, ${size('12px')}):not(p):not([dir="ltr"]):not(.xp-bp-mono):not(.xp-bp-pill):not(bdi[dir="ltr"]):not(code):not(kbd):not(button):not(h1):not(h2):not(h3):not(h4):not(h5):not(h6)`

const heading = (px: string, next: string): string => `${ar(`:is(h1, h2, h3, h4, h5, h6, [role="heading"]):is(${size(px)})`)} {
  font-size: ${next};
  line-height: 1.5;
}`

export const ARABIC_TYPE_CSS = `
.xp-board-port { font-family: ${BOARD_SANS_LTR}; }
${ARABIC_HTML} .xp-board-port,
html[dir=rtl] .xp-board-port,
.xp-board-port[dir=rtl] { font-family: ${BOARD_SANS_RTL}; }
${ARABIC_HTML} body,
html[dir=rtl] body { font-family: ${BOARD_SANS_RTL}; }
${ar('*')},
${ARABIC_HTML},
html[dir=rtl],
[dir=rtl] { letter-spacing: 0; }
${ar(caption)} {
  font-size: 12.5px;
  line-height: 1.6;
  overflow-wrap: anywhere;
  min-inline-size: 0;
}
${ar(`${caption}:is(nav span[id], .xp-nav-group__label, .xp-nav-section__title)`)},
${ar('.xp-nav-group__label')},
${ar('.xp-nav-section__title')} {
  font-size: 14px;
  line-height: 1.75;
}
${ar(`:is(${size('11px')}):is(.xp-bp-pill, .xp-nav-soon)`)},
${ar('.xp-nav-soon')} {
  font-size: 12px;
}
${ar(body13)},
${ar(`p:is(${size('12px')}, ${size('13px')}, ${size('14px')})`)} {
  font-size: 16px;
  line-height: 1.75;
  overflow-wrap: anywhere;
  min-inline-size: 0;
}
${heading('13px', '15px')}
${heading('15px', '17px')}
${heading('16px', '18px')}
${heading('20px', '22px')}
${heading('22px', '24px')}
${ar('.xp-page-title')} {
  font-size: calc(var(--xp-type-page) + 2px);
  line-height: 1.5;
}
${ar(':is(.xp-dialog__header, .xp-account-dialog__header) > h2')} {
  font-size: calc(var(--xp-type-card) + 2px);
  line-height: 1.5;
}
${ar('.xp-board-port nav a:not(.xp-mc-compose-cta)')},
${ar('.xp-nav-item')} {
  font-size: 16px;
  line-height: 1.75;
  font-weight: 500;
  min-inline-size: 0;
  height: auto;
  white-space: normal;
}
${ar('[data-tool="true"] > a')} {
  font-size: 16px;
  line-height: 1.75;
}
${ar('[data-tool="true"] > a > span:not([aria-hidden="true"]):not([data-meta])')} {
  flex: 0 0 auto;
  min-width: max-content;
  min-inline-size: max-content;
  white-space: nowrap;
}
${ar('[data-meta]')} {
  display: inline-flex;
  align-items: baseline;
  gap: 0.35em;
  overflow: visible;
}
${ar('[data-tool="true"] > a > [data-meta]')} {
  flex: 1 1 auto;
  min-width: 0;
  min-inline-size: 0;
}
${ar('[data-meta-label]')} {
  flex: 0 1 auto;
  min-width: 0;
  min-inline-size: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
${ar('[data-meta-value]')} {
  flex: none;
  min-inline-size: max-content;
}
/* LTR values keep their intrinsic width but break when a constrained field cannot hold them. */
${ar('bdi[dir="ltr"]')} {
  flex-shrink: 0;
  white-space: normal;
  overflow-wrap: break-word;
  overflow: visible;
  text-overflow: clip;
}
/* Technical table tokens stay whole; their table region scrolls instead. */
${ar('bdi[dir="ltr"]:is(.xp-chart-technical-value, .xp-plan-resource-value, .xp-technical-token)')} {
  white-space: nowrap;
  overflow-wrap: normal;
}
${ar('bdi[dir="ltr"].xp-bp-wrap')},
${ar('[aria-labelledby="host-title"] dd bdi[dir="ltr"]')} {
  white-space: normal;
  overflow-wrap: anywhere;
  flex-shrink: 1;
  min-inline-size: 0;
}
[aria-labelledby="host-title"] dd {
  min-inline-size: 0;
  max-inline-size: 100%;
}
${ar('.xp-bp-mono')},
${ar('.xp-mono')},
${ar('code')} {
  font-family: 'IBM Plex Mono', monospace;
}
.xp-ar-sentence,
${ARABIC_LANG}:not(code):not(pre):not(kbd):not(.xp-mono):not(.xp-bp-mono) {
  font-family: ${BOARD_SANS_RTL};
}
${ar('a[data-usage-link]')} {
  font-size: 14px;
  line-height: 1.75;
}
${ar('[data-board-port="xmail-inbox"] :is([data-mail-addr], [data-mail-mailbox], [data-mail-from], [data-mail-pane="reading-pane"] .xp-bp-pill) bdi[dir="ltr"]')} {
  white-space: normal;
  overflow-wrap: anywhere;
  flex-shrink: 1;
  min-inline-size: 0;
  max-inline-size: 100%;
}
${ar('[data-mail-name] bdi[dir="ltr"]')} {
  display: block;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  max-inline-size: 100%;
  min-inline-size: 0;
}
${ar('table')} {
  width: 100%;
  table-layout: auto;
}
/* Table text follows the typography roles: headers use the label role, cells the body role. */
${ar('table th')} {
  line-height: var(--xp-leading-label);
}
${ar('table td')} {
  line-height: var(--xp-leading-body);
}
/* Tokens in scrolling native tables stay on one line; .xp-table cells opt into wrapping below. */
${ar('table:not(.xp-table) td bdi[dir="ltr"]:not(.xp-bp-wrap)')} {
  white-space: nowrap;
}
${ar('table span.xp-bp-wrap bdi[dir="ltr"]:not(.xp-chart-technical-value):not(.xp-plan-resource-value):not(.xp-technical-token)')},
${ar('table div.xp-bp-cell-stack span bdi[dir="ltr"]:not(.xp-chart-technical-value):not(.xp-plan-resource-value):not(.xp-technical-token)')},
${ar('.xp-table td bdi[dir="ltr"]:not(.xp-chart-technical-value):not(.xp-plan-resource-value):not(.xp-technical-token)')} {
  white-space: normal;
  overflow-wrap: anywhere;
  flex-shrink: 1;
  min-inline-size: 0;
}
${ar('.xp-board-port nav a :is(span, bdi)')},
${ar('.xp-nav-item span')} {
  min-inline-size: 0;
  overflow-wrap: anywhere;
  white-space: normal;
}
${ar('.xp-board-port :is(th, td)')},
${ar('.xp-table :is(th, td)')} {
  overflow-wrap: anywhere;
  min-inline-size: 0;
  white-space: normal;
  height: auto;
}
${ar('.xp-table :is(th, td)')} { min-block-size: 44px; }
${ar('.xp-board-port th')},
${ar('.xp-table th')},
${ar('th')} {
  white-space: nowrap;
  overflow-wrap: normal;
}
${ar('.xp-board-port th.xp-bp-col-narrow')} { width: auto; }
${ar('.xp-board-port .xp-bp-pill')},
${ar('.xp-badge')} {
  max-inline-size: 100%;
  white-space: normal;
  overflow-wrap: anywhere;
}
${ar('table :is(.xp-bp-pill, .xp-badge)')} {
  white-space: nowrap;
  overflow-wrap: normal;
  max-inline-size: none;
}
${ARABIC_HTML} .xp-board-port[data-home-phone="true"],
.xp-board-port[dir=rtl][data-home-phone="true"] {
  overflow-x: hidden;
  overflow-y: auto;
}
[data-section="audit-log"] {
  display: grid;
  gap: var(--xp-space-card, 24px);
  padding: var(--xp-space-card, 24px);
}
[data-section="audit-log"] > .xp-card__header,
[data-section="audit-log"] .xp-page-title { margin: 0; }
@media (max-width: 640px) {
  [data-section="audit-log"] { padding: var(--xp-space-field, 16px); }
}
[data-section="audit-log"] .xp-audit-mobile-label {
  display: none;
  font-family: var(--xp-font-sans-ltr, ${BOARD_SANS_LTR});
  font-size: 14px;
  font-weight: 500;
  line-height: var(--xp-leading-label, 22px);
  color: var(--xp-text-muted);
}
${ar('[data-section="audit-log"] .xp-audit-mobile-label')} {
  font-family: var(--xp-font-sans-rtl, ${BOARD_SANS_RTL});
}
[data-section="audit-log"] .xp-audit-value { min-inline-size: 0; }
@media (min-width: 391px) {
  [data-section="audit-log"] th { text-align: start; }
}
[data-section="audit-log"] [data-audit-filters] input { min-block-size: 44px; }
@media (max-width: 390px) {
  :root:root:root:root body [data-section="audit-log"] :is(table, thead, tbody, tr) {
    display: block;
    width: 100%;
    min-inline-size: 0;
    box-sizing: border-box;
  }
  :root:root:root:root body [data-section="audit-log"] thead tr {
    display: flex;
    flex-wrap: wrap;
  }
  :root:root:root:root body [data-section="audit-log"] th {
    display: block;
    flex: 1 1 auto;
    width: auto;
    min-block-size: 44px;
    padding-inline: 4px;
  }
  :root:root:root:root body [data-section="audit-log"] tbody {
    display: grid;
    gap: var(--xp-space-card, 24px);
    margin-block-start: var(--xp-space-card, 24px);
  }
  :root:root:root:root body [data-section="audit-log"] tbody tr {
    display: grid;
    gap: var(--xp-space-field, 16px);
    padding: var(--xp-space-field, 16px);
  }
  :root:root:root:root body [data-section="audit-log"] td {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 8px;
    min-inline-size: 0;
    height: auto;
    padding: 0;
    font-size: 16px;
  }
  [data-section="audit-log"] .xp-audit-value > :is(time, bdi.xp-mono) { font-size: 14px; }
  [data-section="audit-log"] .xp-audit-mobile-label { display: block; }
  ${ar(':is(table, thead, tbody, tr, th, td):not(.xp-table):not(.xp-table *):not(.xp-accounts__table):not(.xp-accounts__table *):not([data-section="audit-log"] *)')} {
    display: block;
    width: 100%;
    min-width: 0;
    box-sizing: border-box;
  }
  ${ar('.xp-board-port')},
  .xp-board-port[dir=rtl] { max-inline-size: 100%; }
  ${ar('.xp-board-port > nav')},
  .xp-board-port[dir=rtl] > nav,
  ${ar('.xp-sidebar')} {
    flex-basis: 100%;
    max-inline-size: 100%;
    min-inline-size: 0;
  }
  ${ar('.xp-board-port :is(section, div):has(> table)')},
  .xp-board-port[dir=rtl] :is(section, div):has(> table) {
    overflow-x: auto;
    max-inline-size: 100%;
  }
}
`
