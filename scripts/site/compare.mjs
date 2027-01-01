// The comparison page: license, limits and systems of each panel, as its maker states them, with the page each line rests on.
import { CONVERSIONS, cover, more, points } from './pages.mjs'

/** Each panel and the maker's page its line was read from; `CHECKED` is the day all of them were read. */
const PANELS = {
  xpanel: { name: 'xPanel' },
  cpanel: { name: 'cPanel & WHM', source: 'https://cpanel.net/pricing/' },
  plesk: { name: 'Plesk', source: 'https://www.plesk.com/pricing/' },
  directadmin: { name: 'DirectAdmin', source: 'https://directadmin.com/pricing.php' },
  hestiacp: { name: 'HestiaCP', source: 'https://github.com/hestiacp/hestiacp' },
  cyberpanel: { name: 'CyberPanel', source: 'https://cyberpanel.net/pricing/' },
  aapanel: { name: 'aaPanel', source: 'https://www.aapanel.com/new/pricing.html' },
}
const CHECKED = '2026-12-31'
const COLUMNS = ['license', 'limit', 'systems']

export function comparePage(kit) {
  const { t, ltr, link, page, escape } = kit
  return `${cover(kit, 'compare')}
<section class="wrap">
<h2>${t('compare.table.heading')}</h2>
<p class="intro">${t('compare.table.lead')}</p>
<table class="panels">
<thead><tr><th scope="col">${t('compare.table.panel')}</th>${COLUMNS.map((column) => `<th scope="col">${t(`compare.table.${column}`)}</th>`).join('')}</tr></thead>
<tbody>
${Object.entries(PANELS).map(([id, { name, source }]) => `<tr${source ? '' : ' class="own"'}><th scope="row">${source ? link(source, ltr(name)) : ltr(name)}</th>${COLUMNS.map((column) => `<td data-label="${t(`compare.table.${column}`)}">${t(`compare.rows.${id}.${column}`).replace(/A?GPL-3\.0/, ltr)}</td>`).join('')}</tr>`).join('\n')}
</tbody>
</table>
<p class="note">${t('compare.table.note', { date: ltr(CHECKED) })}</p>
</section>
<section class="band">
<div class="wrap split">
<div class="story-text">
<h2>${t('compare.included.heading')}</h2>
<p>${t('compare.included.lead')}</p>
${more(kit, 'features', 'daily.more')}
</div>
${points(kit, 'compare.included.items', { sources: ltr(String(Object.keys(CONVERSIONS).length)), commands: kit.commands() })}
</div>
</section>
<section class="wrap split">
<div class="story-text">
<h2>${t('compare.check.heading')}</h2>
<p>${t('compare.check.lead')}</p>
<p class="links">${link(page('moving'), t('compare.check.moving'))} ${link(page('questions'), t('answers.link'))}</p>
</div>
${points(kit, 'compare.check.items', { panel: escape('xPanel') })}
</section>`
}
