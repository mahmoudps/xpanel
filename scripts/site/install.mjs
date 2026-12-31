// The install page: the choices as a form, and the command they make. scripts/site/install.js keeps the two in step in the browser.
import { buildCommand, defaultChoices, readInstallerModel } from '../install-command.mjs'
import { code, cover, named, needs } from './pages.mjs'

const model = readInstallerModel()
const { oneLine, steps } = buildCommand(model, defaultChoices(model))
/** What each text field may hold, for its hint and its error. */
const EXAMPLES = { hostname: 'panel.example.com', dnsAddress: '192.0.2.10', addresses: '192.0.2.10', version: '0.1.284', archiveKey: '/root/xpanel-trust/archive.key' }

/** The script of the page: the builder itself, what it knows about the installer, and the form's behaviour. */
export const installScript = (behaviour) => {
  const { installerOptions, bootstrapOptions, ...known } = model
  return `const MODEL = ${JSON.stringify(known)}\nconst buildCommand = ${buildCommand.toString()}\n${behaviour}`
}

export function installPage(kit) {
  const { t, ltr, link, file, page } = kit
  const choice = (id, key, { type = 'checkbox', extra = '', hint = false } = {}) => `<div class="choice"><input type="${type}" id="${id}"${extra}${hint ? ` aria-describedby="${id}-hint"` : ''}><label for="${id}">${t(key)}</label>${hint ? `<p class="hint" id="${id}-hint">${t(`${key}Hint`)}</p>` : ''}</div>`
  const text = (id, key) => `<div class="entry"${id === 'dnsAddress' ? ' id="dns-field" hidden' : ''}>
<label for="${id}">${t(key)}</label>
<input type="text" id="${id}" dir="ltr" autocomplete="off" autocapitalize="off" spellcheck="false" aria-describedby="${id}-hint ${id}-error">
<p class="hint" id="${id}-hint">${t(`${key}Hint`, { example: ltr(EXAMPLES[id]) })}</p>
<p class="error" id="${id}-error" hidden>${t(`builder.errors.${id}`, { example: ltr(EXAMPLES[id]) })}</p>
</div>`
  const bar = `<span>${t('shell.terminal')}</span>`
  const command = (id, lines) => `<div class="command" id="${id}">
<h2>${t(`builder.command.${id}`)}</h2>
<p class="hint">${t(`builder.command.${id}Hint`, { script: ltr('xpanel-install.sh'), sums: ltr('SHA256SUMS') })}</p>
${code(kit, [['', lines]], bar)}
</div>`
  return `${cover(kit, 'builder')}
<div class="wrap builder">
<form class="card" id="options" aria-label="${t('builder.form')}">
<fieldset>
<legend>${t('builder.server.legend')}</legend>
${choice('fresh', 'builder.server.fresh', { type: 'radio', extra: ' name="mode" value="fresh" checked', hint: true })}
${choice('convert', 'builder.server.convert', { type: 'radio', extra: ' name="mode" value="convert"', hint: true })}
${choice('dryRun', 'builder.server.dryRun', { hint: true })}
</fieldset>
<fieldset>
<legend>${t('builder.name.legend')}</legend>
${text('hostname', 'builder.name.host')}
${choice('tls', 'builder.name.tls', { hint: true })}
<div class="nested" id="tls-fields" hidden>
${text('addresses', 'builder.name.addresses')}
${choice('acceptAcmeTerms', 'builder.name.accept')}
</div>
</fieldset>
<fieldset>
<legend>${t('builder.services.legend')}</legend>
<div class="two">
${['mariadb', 'mail', 'dns', 'ftp'].map((id) => choice(id, `builder.services.${id}`)).join('\n')}
</div>
${text('dnsAddress', 'builder.services.dnsAddress')}
${choice('modsecurity', 'builder.services.modsecurity', { hint: true })}
</fieldset>
<fieldset>
<legend>${t('builder.php.legend')}</legend>
<div class="entry">
<label for="php">${t('builder.php.version')}</label>
<select id="php" aria-describedby="php-hint">
${model.phpVersions.map(({ version, aptOnly }) => `<option value="${version}"${version === model.defaultPhp ? ' selected' : ''}>${aptOnly ? t('builder.php.aptOnly', { version }) : version}</option>`).join('\n')}
</select>
<p class="hint" id="php-hint">${t('builder.php.versionHint')}</p>
</div>
</fieldset>
<details>
<summary>${t('builder.release.legend')}</summary>
<div class="two">
${text('version', 'builder.release.version')}
${text('archiveKey', 'builder.release.archiveKey')}
</div>
</details>
</form>
<section class="card output" aria-label="${t('builder.command.label')}">
<p class="needed" id="needed" role="status" hidden>${t('builder.command.needed', { fields: '<span id="needed-fields"></span>' })}</p>
${command('oneLine', oneLine)}
${command('steps', steps.join('\n'))}
</section>
</div>
<section class="band">
<div class="wrap split">
<div class="story-text">
<h2>${t('builder.next.heading')}</h2>
<p>${t('builder.next.text')}</p>
<p class="links">${link(file('docs/INSTALL.md'), t('install.guide'))} ${link(page('questions'), t('answers.link'))} ${link(page('moving'), t('nav.moving'))}</p>
</div>
<ol class="steps">
${kit.groups('builder.next').map((key) => named(kit, 'li')(key)).join('\n')}
</ol>
</div>
</section>
<section class="wrap">
<h2 class="sr-only">${t('install.needs')}</h2>
${needs(kit)}
</section>`
}
