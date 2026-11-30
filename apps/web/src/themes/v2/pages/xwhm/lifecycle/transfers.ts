import { localeDirection } from '../../../../../i18n.ts'
import { renderGuidedWizard } from '../../../../../features/wizards/flow.ts'
import { v2Messages } from '../../../messages.ts'
import { escapeHtml } from '../../../html.ts'
import { icon } from '../../../icons.ts'
import { lifecycleButton, lifecycleCard, lifecycleField, lifecycleHeader, lifecycleLink, lifecycleRules, lifecycleStatus, lifecycleTable, phoneColumns, text, type LifecycleAccess } from './shared.ts'
import { renderV2TransferCredentials, v2TransferClientTemplates } from './client-templates.ts'

export interface V2TransferPageProps extends LifecycleAccess {
  readonly scope?: 'accounts' | 'server'
  /** Already authorized credential labels, never raw credentials. IDs are only option values. */
  readonly credentials?: readonly { readonly id: string; readonly label: string; readonly kind: 'ssh-key' | 'api-token' }[]
}

/** The persisted transfer controller fills every observation and enables actions after its own admission checks. */
export function renderV2TransferPage(props: V2TransferPageProps): string {
  const t = v2Messages.translator(props.locale)
  const scope = props.scope ?? 'accounts'
  const route = scope === 'server' ? '/whm/transfers/server' : '/whm/transfers'
  const button = (action: string, label: string, primary = false): string => lifecycleButton(t, label, { [`data-transfer-${action}`]: true }, primary)
  const input = (key: string, label: string, type = 'text', extra = ''): string => lifecycleField(t, key, label,
    `<input id="${key}" type="${type}" data-transfer-field="${key}" dir="ltr"${extra} disabled>`)
  const select = (id: string, label: string, hook: string, options = ''): string => lifecycleField(t, id, label,
    `<select id="${id}" data-transfer-${hook} disabled>${options}</select>`)
  const status = (label: string, hook: string): string => lifecycleStatus(t, label, { [`data-transfer-${hook}`]: true })
  const fields = (body: string): string => `<div class="v2-lifecycle__fields">${body}</div>`
  const actions = (body: string): string => `<div class="v2-lifecycle__actions">${body}</div>`
  const source = lifecycleCard(t, 'transfer-source', msgctxt('theme:v2', 'Connect source'), `
${status(msgid('No authenticated source inventory has been read.'), 'source-observation')}
${fields(select('transfer-session', msgid('Saved session'), 'session'))}
<dl class="v2-lifecycle__fields"><div class="v2-lifecycle__field"><dt>${text(t, msgid('Source'))}</dt><dd data-transfer-source>${text(t, msgid('Loading...'))}</dd></div><div class="v2-lifecycle__field"><dt>${text(t, msgid('State'))}</dt><dd data-transfer-state>${text(t, msgid('Loading...'))}</dd></div></dl>
${actions(button('refresh', msgid('Read saved sessions')) + button('discover', msgid('Connect and discover')) + button('cancel', msgid('Cancel pending session')))}
<h3>${text(t, msgid('Create a source review'))}</h3>
${fields(input('transfer-host', msgid('Source host or HTTPS API URL'), 'text', ' maxlength="1024"')
    + select('transfer-credential', msgid('Stored credential'), 'credential', (props.canRead ? props.credentials ?? [] : []).map(credential => `<option value="${escapeHtml(credential.id)}" data-kind="${credential.kind}">${escapeHtml(credential.label)}</option>`).join(''))
    + input('transfer-port', msgid('SSH port'), 'number', ' min="1" max="65535" value="22"')
    + input('transfer-user', msgid('SSH user'), 'text', ' maxlength="16" value="root"')
    + input('transfer-fingerprint', msgid('Pinned host key or TLS fingerprint'), 'text', ' maxlength="128"')
    + select('transfer-node', msgid('Linked server'), 'node'))}
<label class="v2-lifecycle__choice"><input type="checkbox" data-transfer-live checked disabled> ${text(t, msgid('Live transfer: final sync, then cut over'))}</label>
<p class="v2-muted">${text(t, msgid('Choose a named credential already stored on this server. Source passwords, private keys and raw API tokens are never entered or stored here.'))}</p>
<p class="v2-muted">${text(t, msgid('A linked server needs no credential here. A live transfer suspends the source account for the final sync, then its sites and mail pass through to this server and its zones point here.'))}</p>
${actions(button('create', msgid('Save source review'), true))}
`, { 'data-whm-detail-section': 'transfer-source' })

  const selectAllHeader = `<label class="v2-lifecycle__choice"><input type="checkbox" data-transfer-select-all aria-label="${text(t, msgid('Select all accounts'))}" disabled><span class="v2-sr">${text(t, msgid('Select'))}</span></label>`
  const inventoryTable = lifecycleTable(t, msgctxt('theme:v2', 'Source accounts'), [{ label: msgid('Select'), headerHtml: selectAllHeader }, msgid('Account'), msgid('Plan'), msgid('Disk'), msgid('Databases'), msgid('Mailboxes'), msgid('Conflict'), msgid('Resolution')], { 'data-transfer-inventory-rows': true, 'data-transfer-accounts': true }, msgid('No observed records are available for this saved session.'), { name: 2, value: 1 })
  const selection = lifecycleCard(t, 'transfer-selection', msgctxt('theme:v2', 'Select accounts'), `
${scope === 'server' ? `<p>${text(t, msgid('Whole-server migration selects every source account and plan. An account with a conflict can be skipped when you resolve it.'))}</p>` : ''}
<div class="v2-lifecycle__choices" data-transfer-plans></div>
${status(msgid('No authenticated source inventory has been read.'), 'inventory-note')}
${status(msgctxt('theme:v2', 'Authenticated source inventory has not been read.'), 'identities-observation')}
<ul class="v2-transfer-discovery-pills" data-transfer-discovery-pills hidden></ul>
${inventoryTable}
${actions(button('select', msgid('Save selection'), true))}
`, { 'data-whm-detail-section': 'transfer-identities' })

  const buildTable = lifecycleTable(t, msgid('What will be built here'), [msgid('From source'), msgid('New account'), msgid('New UID'), msgid('Slice'), msgid('Vhost'), msgid('PHP')], { 'data-transfer-build-rows': true }, msgid('Build preview appears once source inventory or review is read.'), { name: 2, value: 3 })
  const mapping = lifecycleCard(t, 'transfer-plans', msgctxt('theme:v2', 'Plans and conflicts'), `
${status(msgctxt('theme:v2', 'The source plans and their destination mappings have not been read.'), 'plan-observation')}
${lifecycleTable(t, msgid('Plan mapping'), [msgid('Source plan'), msgid('Plan here'), msgid('Owner'), msgid('Review')], { 'data-transfer-plan-rows': true }, msgid('No observed records are available for this saved session.'), { value: 4 })}
${fields(select('transfer-conflict', msgid('Conflict'), 'conflict')
    + select('transfer-resolution', msgid('Resolution'), 'resolution')
    + input('transfer-resolution-target', msgid('Destination name'), 'text', ' maxlength="128"'))}
${actions(button('resolve', msgid('Save resolution')) + button('review', msgid('Build current review'), true))}
<div data-transfer-review-results${phoneColumns([msgid('Source account'), msgid('Destination account'), msgid('Plan'), msgid('Domains'), msgid('Mailboxes')].map(label => t(label)))}></div>
<h3>${text(t, msgid('What will be built here'))}</h3>
${buildTable}
<div class="v2-transfer-slice-box" data-transfer-slice-box hidden><span class="v2-transfer-slice-box__label" data-transfer-slice-label></span><pre class="v2-lifecycle__key" dir="ltr" data-transfer-slice-unit></pre></div>
`, { 'data-whm-detail-section': 'transfer-plans' })

  const execution = lifecycleCard(t, 'transfer-run', msgctxt('theme:v2', 'Run transfer'), `
${status(msgctxt('theme:v2', 'No transfer has been started.'), 'execution-note')}
${status(msgctxt('theme:v2', 'No transfer progress has been read.'), 'progress-state')}
${lifecycleTable(t, msgctxt('theme:v2', 'Account transfer progress'), [msgid('Account'), msgid('Home'), msgid('Databases'), msgid('Mail'), msgid('DNS'), msgid('Apply')], { 'data-transfer-progress-rows': true }, msgctxt('theme:v2', 'No transfer progress has been read.'), { value: 6 })}
${actions(button('run', msgid('Run reviewed transfer'), true) + button('stop', msgid('Stop after the current account')))}
<h3>${text(t, msgid('Revert a cutover'))}</h3>
${fields(select('transfer-revert-account', msgid('Moved account'), 'revert-account'))}
<p>${text(t, msgid('Revert first reads what changed here since the cutover and asks you to confirm that list. None of it is carried back to the source.'))}</p>
<div data-transfer-revert-loss></div>
${actions(button('revert', msgid('Revert cutover')))}
`)

  const importDetails = (key: string, title: string): string => `<details data-transfer-import-part="${key}"><summary>${text(t, title)}</summary>${lifecycleTable(t, title, [msgid('Source'), msgid('Proposed'), msgid('Detail'), msgid('State')], { [`data-transfer-import-${key}`]: true }, msgid('No parsed archive review was returned.'), { value: 4 })}</details>`
  const archive = lifecycleCard(t, 'transfer-import', msgid('Import a cPanel backup'), `
${status(msgid('No parsed archive review was returned.'), 'import-observation')}
${fields(input('transfer-archive', msgid('Backup file'), 'file', ' accept=".tar.gz,.tgz"')
    + input('transfer-archive-target', msgid('Destination username (optional)'), 'text', ' maxlength="16"'))}
<div class="v2-dropzone" data-file-dropzone role="button" tabindex="0" aria-label="${text(t, msgid('Drop a cPanel backup archive (.tar.gz or .tgz) here'))}"><span class="v2-dropzone__title">${text(t, msgid('Drop a cPanel backup archive (.tar.gz or .tgz) here'))}</span><span class="v2-dropzone__hint">${text(t, msgid('Or click to choose a local archive for inspection before import.'))}</span></div>
${status(msgid('The import limit has not been read.'), 'archive-limit')}
${actions(button('inspect', msgid('Upload and read')))}
<h3>${text(t, msgid('Or fetch it from the cPanel server over SSH'))}</h3>
${fields(input('transfer-cpanel-host', 'cPanel host', 'text', ' maxlength="253"')
    + input('transfer-cpanel-port', msgid('SSH port'), 'number', ' min="1" max="65535" value="22"')
    + input('transfer-cpanel-user', 'cPanel username', 'text', ' maxlength="16"')
    + input('transfer-cpanel-fingerprint', msgid('Pinned host key'), 'text', ' maxlength="128"'))}
<p class="v2-muted">${text(t, msgid('The cPanel server runs pkgacct as root with this server\'s transfer key; add its public key there first.'))} <bdi dir="ltr" data-transfer-ssh-key-value></bdi></p>
${actions(button('ssh-key', msgid('Show transfer key')) + button('fetch', msgid('Fetch over SSH')))}
${fields(select('transfer-import', msgid('Archive'), 'import') + select('transfer-import-plan', msgid('Plan here'), 'import-plan'))}
<div data-transfer-archive-review${phoneColumns([msgid('Not imported or changed'), msgid('Detail'), msgid('Path')].map(label => t(label)))}></div>
${importDetails('domains', msgid('Domains'))}${importDetails('home', msgid('Home files'))}${importDetails('databases', msgid('Databases and users'))}${importDetails('mail', msgid('Mailboxes'))}${importDetails('dns', msgid('DNS zones'))}
${lifecycleTable(t, msgid('Not imported or changed'), [msgid('State'), msgid('Detail'), msgid('Path')], { 'data-transfer-import-warnings': true }, msgid('No parsed archive review was returned.'))}
<p>${text(t, msgid('The import builds a new UID, slice and vhost, then restores files, SQL, zones and mail into them. Zones get this server\'s name servers. It runs as its own job.'))}</p>
${actions(button('import-discard', msgid('Discard archive')) + button('import-run', msgid('Import account'), true))}
`, { 'data-whm-detail-section': 'transfer-import' })

  const note = lifecycleCard(t, 'transfer-boundary', msgctxt('theme:v2', 'Transfer review'), lifecycleRules(t, [
    msgid('Resume a saved review, inspect actual source inventory and resolve conflicts. Connection and execution results are accepted only from the trusted server adapter.'),
    msgctxt('theme:v2', 'No destination account is created until the current review is confirmed. Source identity, resource limits and proposed changes must be checked before running.'),
  ]))
  const summary = `<dl class="v2-lifecycle__summary">${([['source', msgid('Source server'), 'server'], ['accounts', msgid('Selected accounts'), 'users'], ['conflicts', msgid('Conflicts'), 'shield'], ['ready', msgid('Ready to build'), 'check']] as const).map(([key, label, glyph]) => `<div class="v2-lifecycle__field"><dt><span>${text(t, label)}</span><span class="v2-tile v2-tile--neutral" aria-hidden="true">${icon(glyph)}</span></dt><dd data-transfer-kpi="${key}">${text(t, msgid('Loading...'))}</dd></div>`).join('')}</dl>`
  const stepAnchors = [
    ['source', text(t, msgctxt('theme:v2', 'Connect source')), 'transfer-source'],
    ['selection', text(t, msgctxt('theme:v2', 'Select accounts')), 'transfer-selection'],
    ['plans', text(t, msgctxt('theme:v2', 'Plans and conflicts')), 'transfer-plans'],
    ['run', text(t, msgctxt('theme:v2', 'Run transfer')), 'transfer-run'],
  ] as const
  let wizard = renderGuidedWizard({
    id: 'whm-transfers-wizard',
    activeStepIndex: 0,
    disabled: !(props.canRead && props.canManage),
    locale: props.locale,
    copy: t,
    submitLabel: text(t, msgid('Run reviewed transfer')),
    submitTarget: '[data-transfer-run]',
    changePlan: [
      { label: text(t, msgid('Source accounts')), before: text(t, msgid('Source server')), after: text(t, msgid('New local UID, slice, vhost, zones, mail')) },
    ],
    steps: [
      { id: 'source', label: stepAnchors[0][1], bodyHtml: note + source },
      { id: 'selection', label: stepAnchors[1][1], bodyHtml: selection },
      { id: 'plans', label: stepAnchors[2][1], bodyHtml: mapping },
      { id: 'run', label: stepAnchors[3][1], bodyHtml: execution },
    ],
  })
  stepAnchors.forEach(([, label, anchor], index) => {
    wizard = wizard.replace(
      `data-ds-wizard-goto="${index}"${index === 0 ? ' aria-current="step"' : ''}><span class="ds-num">${index + 1}</span><span>${label}</span>`,
      `data-ds-wizard-goto="${index}"${index === 0 ? ' aria-current="step"' : ''}><span class="ds-num">${index + 1}</span><a href="#v2-lifecycle-${anchor}">${label}</a>`,
    )
  })
  const headerActions = lifecycleLink(t, msgid('Audit log'), `/whm/audit?lang=${props.locale}`) + (scope === 'server' ? '' : lifecycleLink(t, msgid('Import a cPanel backup'), '#v2-lifecycle-transfer-import'))
  return `<div class="v2-lifecycle" data-whm-detail-route="${route}" data-capability-state="${props.canRead ? 'authorized' : 'unavailable'}" lang="${props.locale}" dir="${localeDirection(props.locale)}">
${lifecycleHeader(t, scope === 'server' ? msgid('Server migration') : msgid('Transfer tool'), route, msgctxt('theme:v2', 'Move accounts from a verified source or inspect a cPanel archive before importing.'), headerActions)}
${scope === 'server' ? renderV2TransferCredentials(t, props.canRead && props.canManage) : ''}
<section class="v2-lifecycle__column" data-transfer-workspace data-transfer-inventory-layout="comparison" data-transfer-can-read="${props.canRead && props.canManage}" data-transfer-manage="${props.canRead && props.canManage}" data-transfer-scope="${scope}"${props.canRead ? ' data-transfer-credentials="read"' : ''} aria-label="${text(t, msgid('Saved transfer sessions and archive review'))}">
${summary}
${wizard}
${scope === 'server' ? `<div hidden>${archive}</div>` : archive}
<p class="v2-lifecycle__status" role="status" data-transfer-status data-state="unread">${text(t, props.canRead ? msgid('Saved transfer state has not been read.') : msgid('Transfer review is unavailable here. Nothing was read or changed.'))}</p>
${v2TransferClientTemplates(t)}
</section></div>`
}
