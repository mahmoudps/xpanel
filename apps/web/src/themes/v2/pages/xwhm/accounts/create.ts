import type { SurfaceAuthority } from '../../../../../models/theme-surface.ts'
import type { Translate } from '../../../../../i18n.ts'
import { formatAsciiRate, formatQuotaMib } from '../../../../../display-format.ts'
import { accountPlanPreviewModel } from '../../../../../models/account-list.ts'
import { canCreate, principalOf } from '../../../../../models/whm-account-access.ts'
import type { WhmSurfaceProps } from '../../../../contract.ts'
import { card } from '../../../components/card.ts'
import { formField } from '../../../components/form-field.ts'
import { pageHeader } from '../../../components/page-header.ts'
import { escapeHtml } from '../../../html.ts'
import { factList } from '../../../layouts/common.ts'

const ltr = (value: string | number): string => `<bdi dir="ltr">${escapeHtml(value)}</bdi>`
const json = (value: unknown): string => JSON.stringify(value).replaceAll('<', '\\u003c').replaceAll('>', '\\u003e').replaceAll('&', '\\u0026')

function identity(t: Translate, enabled: boolean): string {
  return `<fieldset class="v2-whm-create__section" id="v2-create-identity" data-wizard-step="1" data-wizard-hidden="false" data-wizard-current="true"><legend>${escapeHtml(t(msgctxt('theme:v2', 'Identity and domain')))}</legend><div class="v2-fields"><div class="v2-field"><label for="new-acc-username">${escapeHtml(t('Username'))}</label><input id="new-acc-username" name="username" type="text" dir="ltr" required pattern="[a-z][a-z0-9]{0,15}" maxlength="16" autocomplete="off" autocapitalize="none" spellcheck="false"${enabled ? '' : ' disabled'}><span class="v2-field__help">${escapeHtml(t(msgctxt('theme:v2', 'Lowercase letters and digits, starting with a letter.')))}</span></div>${formField({ id: 'new-acc-domain', label: t('Primary domain'), help: t(msgctxt('theme:v2', 'A DNS zone and a mail domain are requested for this domain.')), control: { kind: 'input', name: 'primaryDomain', required: true, dir: 'ltr', disabled: !enabled } })}</div>${formField({ id: 'new-acc-contact', label: t('Contact email'), help: t(msgctxt('theme:v2', 'Use an address outside this account for quota, suspension and certificate notices.')), control: { kind: 'input', name: 'contactEmail', type: 'email', inputmode: 'email', dir: 'ltr', autocomplete: 'email', disabled: !enabled } })}<div class="v2-field"><label for="new-acc-password">${escapeHtml(t('Password'))}</label><div class="v2-whm-create__password"><input id="new-acc-password" name="password" type="password" required minlength="8" autocomplete="new-password" aria-describedby="new-acc-password-help"${enabled ? '' : ' disabled'}><button type="button" class="v2-btn" data-account-toggle-password data-password-target="new-acc-password" aria-pressed="false" aria-controls="new-acc-password"${enabled ? '' : ' disabled'}>${escapeHtml(t('Reveal password'))}</button><button type="button" class="v2-btn" data-account-generate-password data-password-target="new-acc-password"${enabled ? '' : ' disabled'}>${escapeHtml(t('Generate password'))}</button></div><span id="new-acc-password-help" class="v2-field__help">${escapeHtml(t('At least 8 characters.'))}</span></div></fieldset>`
}

function planSection(t: Translate, props: WhmSurfaceProps, enabled: boolean): string {
  const principal = principalOf(props)
  const plans = principal ? props.plans?.filter(plan => principal.kind === 'root' || plan.ownerId === null || plan.ownerId === principal.id) : undefined
  const preview = principal ? accountPlanPreviewModel({ principal, activeReseller: props.activeReseller, accounts: props.accounts, plans, resellers: props.resellers }) : { plans: [] }
  // Owner choices are saved records: a closed form still lists them, disabled.
  const owners = principal?.kind === 'root' ? [{ id: '', username: 'root' }, ...(props.resellers ?? [])] : principal?.kind === 'reseller' ? [principal] : []
  const ownerChoices = owners.map((owner, index) => `<label class="v2-whm-create__choice" for="whm-create-owner-${index}"><input type="radio" id="whm-create-owner-${index}" name="ownerId" value="${escapeHtml(owner.id)}"${index === 0 ? ' checked' : ''}${enabled ? '' : ' disabled'} data-review-label="${escapeHtml(owner.username)}"><span><strong>${ltr(owner.username)}</strong><small>${escapeHtml(t(owner.id === '' ? 'No reseller allocation cap' : 'The server checks this reseller’s capacity when submitted.'))}</small></span></label>`).join('')
  const cap = (value: number | 'unlimited' | undefined, unit = ''): string => value === undefined ? '—' : value === 'unlimited' ? escapeHtml(t('Unlimited')) : ltr(`${value}${unit}`)
  const mib = (value: number | 'unlimited' | undefined): string => value === undefined ? '—' : value === 'unlimited' ? escapeHtml(t('Unlimited')) : ltr(formatQuotaMib(value))
  const rate = (value: number | 'unlimited' | undefined): string => typeof value === 'number' ? ltr(formatAsciiRate(value)) : cap(value)
  const limitRows: readonly { label: string; read: (plan: NonNullable<WhmSurfaceProps['plans']>[number]) => string }[] = [
    { label: t('Disk'), read: plan => mib(plan.resources.diskMb) },
    { label: t('Bandwidth per month'), read: plan => mib(plan.resources.bandwidthMbMonth) },
    { label: t('CPU'), read: plan => cap(plan.resources.cpuPercent, '%') },
    { label: t('Memory'), read: plan => mib(plan.resources.memoryMb) },
    { label: t('Processes'), read: plan => cap(plan.resources.maxProcesses) },
    { label: t('Read bandwidth'), read: plan => rate(plan.resources.ioReadBps) },
    { label: t(msgctxt('theme:v2', 'Write bandwidth')), read: plan => rate(plan.resources.ioWriteBps) },
    { label: t(msgctxt('theme:v2', 'Read IOPS')), read: plan => cap(plan.resources.ioReadIops) },
    { label: t(msgctxt('theme:v2', 'Write IOPS')), read: plan => cap(plan.resources.ioWriteIops) },
    { label: t('Addon domains'), read: plan => cap(plan.caps.addonDomains) },
    { label: t('Subdomains'), read: plan => cap(plan.caps.subdomains) },
    { label: t('Mailboxes'), read: plan => cap(plan.caps.mailboxes) },
    { label: t('Databases'), read: plan => cap(plan.caps.databases) },
    { label: t('FTP accounts'), read: plan => cap(plan.caps.ftpAccounts) },
  ]
  // Plan choices are saved records: one card per plan, the first one selected, as the select used to default.
  const planChoices = (plans ?? []).map((plan, index) => `<label class="v2-whm-create__choice" for="new-acc-plan-${index}"><input type="radio" id="new-acc-plan-${index}" name="planId" value="${escapeHtml(plan.id)}" required${index === 0 ? ' checked' : ''}${enabled ? '' : ' disabled'} data-review-label="${escapeHtml(plan.name)}"><span><strong>${escapeHtml(plan.name)}</strong><small>${escapeHtml(t('Disk'))} ${mib(plan.resources.diskMb)} · ${escapeHtml(t('Bandwidth per month'))} ${mib(plan.resources.bandwidthMbMonth)}</small></span></label>`).join('')
  const comparison = plans?.length ? `<div class="v2-table-scroll" role="region" aria-labelledby="v2-plan-comparison" tabindex="0"><table class="v2-table"><caption id="v2-plan-comparison">${escapeHtml(t(msgctxt('theme:v2', 'Configured plan limits')))}</caption><thead><tr><th scope="col">${escapeHtml(t('Limit'))}</th>${plans.map(plan => `<th scope="col">${escapeHtml(plan.name)}</th>`).join('')}</tr></thead><tbody>${limitRows.map(row => `<tr><th scope="row">${escapeHtml(row.label)}</th>${plans.map(plan => `<td${plans.length > 1 ? ` data-phone-label="${escapeHtml(plan.name)}"` : ''}>${row.read(plan)}</td>`).join('')}</tr>`).join('')}</tbody></table></div>` : ''
  return `<section class="v2-whm-create__section" id="v2-create-plan" data-wizard-step="2" data-wizard-hidden="true" data-wizard-current="false" aria-labelledby="v2-create-plan-heading"><h2 id="v2-create-plan-heading">${escapeHtml(t(msgctxt('theme:v2', 'Plan and resources')))}</h2><fieldset class="v2-whm-create__owners" id="new-acc-plan"><legend>${escapeHtml(t('Hosting plan'))}</legend><div class="v2-whm-create__choices v2-whm-create__choices--fit">${planChoices || `<label class="v2-whm-create__choice" for="new-acc-plan-empty"><input type="radio" id="new-acc-plan-empty" name="planId" value="" disabled><span role="status">${escapeHtml(t(msgctxt('theme:v2', 'Hosting plans have not been read.')))}</span></label>`}</div></fieldset>${comparison}<p class="v2-muted">${escapeHtml(t(msgctxt('theme:v2', 'Configured limits are desired state. Their active host enforcement must be verified after apply.')))}</p><fieldset class="v2-whm-create__owners"><legend>${escapeHtml(t('Owner'))}</legend><div class="v2-whm-create__choices">${ownerChoices || `<label class="v2-whm-create__choice" for="new-acc-owner-empty"><input type="radio" id="new-acc-owner-empty" name="ownerId" value="" disabled><span>${escapeHtml(t('Owner unavailable'))}</span></label>`}</div></fieldset><section data-create-owner-capacity aria-labelledby="v2-create-owner-capacity"><h3 id="v2-create-owner-capacity">${escapeHtml(t('Owner after this account'))}</h3>${factList([{ label: t('Accounts after creation'), value: t('Pending'), hooks: { 'data-create-owner-fact': 'accountsAfter' } }, { label: t('Assigned disk after creation'), value: t('Pending'), hooks: { 'data-create-owner-fact': 'assignedDiskAfter' } }, { label: t('Configured owner caps'), value: t('Pending'), hooks: { 'data-create-owner-fact': 'limitsSummary' } }])}<p class="v2-muted">${escapeHtml(t(msgctxt('theme:v2', 'The server checks the selected owner and rejects capacity violations when creating the account.')))}</p></section><section class="v2-stack" data-create-plan-preview aria-labelledby="v2-create-plan-preview-heading"><h3 id="v2-create-plan-preview-heading">${escapeHtml(t('Selected plan'))}</h3><script type="application/json" data-plan-preview-model>${json(preview)}</script><dl class="v2-whm-create__preview"><div><dt>${escapeHtml(t('Plan'))}</dt><dd data-preview-plan-name></dd></div>${(['disk', 'memory', 'cpu'] as const).map(key => `<div><dt>${escapeHtml(t(key === 'disk' ? 'Disk (MiB)' : key === 'memory' ? 'Memory (MiB)' : 'CPU (%)'))}</dt><dd><bdi dir="ltr" data-preview-plan-${key}></bdi></dd></div>`).join('')}</dl><p data-preview-plan-capacity role="status" aria-live="polite"></p></section></section>`
}

function network(t: Translate, enabled: boolean): string {
  return `<fieldset class="v2-whm-create__section" id="v2-create-network" data-wizard-step="3" data-wizard-hidden="true" data-wizard-current="false"><legend>${escapeHtml(t(msgctxt('theme:v2', 'Network and access')))}</legend><fieldset class="v2-whm-create__owners"><legend>${escapeHtml(t('IP address'))}</legend><div class="v2-whm-create__choices">${([{ value: 'shared', title: t('Default shared'), text: t(msgctxt('theme:v2', 'The default IPv4 of the server, shared with other accounts.')) }, { value: 'dedicated:auto', title: t('Dedicated · Automatic'), text: t(msgctxt('theme:v2', 'The next unallocated IPv4 that this plan may use.')) }] as const).map((item, index) => `<label class="v2-whm-create__choice" for="new-acc-ip-mode-${index}"><input type="radio" id="new-acc-ip-mode-${index}" name="ipMode" value="${item.value}" data-account-ip-mode${item.value === 'shared' ? ' checked' : ''}${enabled && item.value === 'shared' ? '' : ' disabled'}><span><strong>${escapeHtml(item.title)}</strong><small>${escapeHtml(item.text)}</small></span></label>`).join('')}</div><div class="v2-fields"><div class="v2-field"><label for="new-acc-ipv4">${escapeHtml(t('IPv4 assignment'))}</label><select id="new-acc-ipv4" name="ipAssignment" required aria-describedby="new-acc-ipv4-address new-acc-ipv4-status"${enabled ? '' : ' disabled'}><option value="shared">${escapeHtml(t('Default shared'))}</option><option value="dedicated:auto" disabled>${escapeHtml(t('Dedicated · Automatic'))}</option></select></div>${formField({ id: 'new-acc-ipv6', label: t('IPv6 address (optional)'), control: { kind: 'input', name: 'ipv6', dir: 'ltr', disabled: !enabled } })}</div><div class="v2-whm-create__ip"><output data-account-ip-preview hidden><bdi id="new-acc-ipv4-address" dir="ltr" data-account-ip-address></bdi></output><p id="new-acc-ipv4-status" data-account-ip-status role="status" aria-live="polite">${escapeHtml(t(msgctxt('theme:v2', 'IP availability has not been read.')))}</p><button type="button" class="v2-btn" data-account-ip-refresh${enabled ? '' : ' disabled'}>${escapeHtml(t('Refresh IP availability'))}</button></div></fieldset><fieldset class="v2-whm-create__owners"><legend>${escapeHtml(t('Shell access'))}</legend><div class="v2-whm-create__choices">${([{ value: 'none', title: t('No shell'), text: t('Web, mail, databases and file access remain subject to the account’s plan.') }, { value: 'jailed', title: t('Jailed shell'), text: t('Requires a plan that permits a jailed shell. The server checks eligibility.') }] as const).map(item => `<label class="v2-whm-create__choice" for="whm-create-shell-${item.value}"><input type="radio" id="whm-create-shell-${item.value}" name="shell" value="${item.value}"${item.value === 'jailed' ? ' checked' : ''}${enabled ? '' : ' disabled'} data-review-label="${escapeHtml(item.title)}"><span><strong>${escapeHtml(item.title)}</strong><small>${escapeHtml(item.text)}</small></span></label>`).join('')}</div></fieldset></fieldset>`
}

/** Live summary: the shared controller mirrors each named form field into its data-create-review cell. */
function accountReview(t: Translate, props: WhmSurfaceProps, plans: WhmSurfaceProps['plans']): string {
  const principal = principalOf(props)
  const blank = t('Not entered')
  const groups: readonly { title: string; rows: readonly (readonly [label: string, field: string, initial: string])[] }[] = [
    { title: t(msgctxt('theme:v2', 'Identity and domain')), rows: [[t('Username'), 'username', blank], [t('Primary domain'), 'primaryDomain', blank], [t('Contact email'), 'contactEmail', blank]] },
    { title: t(msgctxt('theme:v2', 'Plan and resources')), rows: [[t('Hosting plan'), 'planId', plans?.[0]?.name ?? t('Pending')], [t('Owner'), 'ownerId', principal?.kind === 'root' ? 'root' : principal?.kind === 'reseller' ? principal.username : t('Owner unavailable')]] },
    { title: t('Network'), rows: [[t('IPv4 assignment'), 'ipAssignment', t('Default shared')], [t('IPv6 address (optional)'), 'ipv6', blank], [t('Shell access'), 'shell', t('Jailed shell')]] },
  ]
  const review = groups.map((group, index) => `<section class="v2-whm-create__review" aria-labelledby="v2-whm-create-review-${index}"><h3 id="v2-whm-create-review-${index}">${escapeHtml(group.title)}</h3><dl class="v2-whm-create__preview">${group.rows.map(([label, field, initial]) => `<div><dt>${escapeHtml(label)}</dt><dd><bdi data-create-review="${field}">${escapeHtml(initial)}</bdi></dd></div>`).join('')}</dl></section>`).join('')
  const later = escapeHtml(t(msgctxt('theme:v2', 'Validating on input...')))
  const checkItems: readonly (readonly [string, string])[] = [
    ['username', t('Username')],
    ['primaryDomain', t('Primary domain')],
    ['capacity', t(msgctxt('theme:v2', 'Plan and owner capacity'))],
  ]
  const checks = `<ul class="v2-whm-create__checks">${checkItems.map(([key, label]) => `<li><span>${escapeHtml(label)}</span><span class="v2-muted" data-account-preflight-check="${key}">${later}</span></li>`).join('')}<li><span>${escapeHtml(t('IPv4 assignment'))}</span><span class="v2-muted" data-account-ip-check>${escapeHtml(t(msgctxt('theme:v2', 'Checking IPv4 availability...')))}</span></li></ul>`
  return card({ title: t(msgctxt('theme:v2', 'Account review')), titleId: 'v2-whm-create-review', description: t(msgctxt('theme:v2', 'Live summary of the form.')), bodyHtml: review }) + card({ title: t(msgctxt('theme:v2', 'Availability checks')), titleId: 'v2-whm-create-checks', bodyHtml: checks })
}

function observations(t: Translate, props: WhmSurfaceProps, plans: WhmSurfaceProps['plans']): string {
  const createRoute = '/whm/accounts/new?' + new URLSearchParams({ lang: props.locale ?? 'en', theme: props.theme ?? 'dark', density: props.density ?? 'comfortable' }).toString()
  const steps = ['Reserve account identity and assign UID', 'Prepare private home and filesystem quotas', 'Prepare resource slice and plan limits', 'Prepare web virtual host and PHP handler', 'Prepare DNS zone and mail domain', 'Apply configuration and verify the target host']
  const progress = `<p data-account-creation-observation role="status">${escapeHtml(t(msgctxt('theme:v2', 'No account-creation operation has been observed.')))}</p><ol class="v2-whm-create__progress" data-account-creation-progress>${steps.map((label, index) => `<li data-account-creation-step="${index + 1}"><span>${escapeHtml(t(label))}</span><span class="v2-muted" data-account-creation-step-state>${escapeHtml(t('Pending'))}</span></li>`).join('')}</ol><button type="button" class="v2-btn" data-account-create-another data-create-route="${escapeHtml(createRoute)}" disabled>${escapeHtml(t('Create another account'))}</button>`
  const artifacts: readonly (readonly [string, string | undefined])[] = [
    ['Linux user', 'linuxUser'],
    ['Home', 'home'],
    ['Slice', undefined],
    ['Apache vhost', 'apacheVhost'],
    ['Nginx server', 'nginxServer'],
    ['PHP-FPM pool', 'phpPool'],
    ['DNS zone', 'dnsZone'],
    ['Mail domain', 'mailDomain'],
    ['Databases', undefined],
  ]
  const configPreview = `<details class="v2-whm-create__config-preview"><summary>${escapeHtml(t(msgctxt('theme:v2', 'Configuration preview')))}</summary><div class="v2-whm-create__config-fields">${['slice', 'apache', 'nginx'].map(key => formField({ id: `v2-create-config-${key}`, label: t(msgctxt('theme:v2', 'Configuration preview: {kind}'), { kind: key }), help: t('Pending'), control: { kind: 'textarea', dir: 'ltr', mono: true, readonly: true, disabled: true, rows: 5 } })).join('')}</div></details>`
  return `<aside class="v2-whm-create__aside" data-approved-account-create-status aria-label="${escapeHtml(t(msgctxt('theme:v2', 'Creation result')))}">${accountReview(t, props, plans)}${card({ title: t('Creation progress'), titleId: 'v2-whm-create-progress', bodyHtml: progress })}${card({ title: t('What will be created'), titleId: 'v2-whm-create-artifacts', bodyHtml: `<p>${escapeHtml(t(msgctxt('theme:v2', 'Expected components, not completed resources. The server allocates identities and paths.')))}</p>${factList(artifacts.map(([label, key]) => ({ label: t(label), value: '—', ...(key ? { hooks: { 'data-create-artifact': key } } : {}) })))}${configPreview}` })}</aside>`
}

/** Native create-controller hooks are preserved; server allocation and results remain authoritative. */
export function renderV2WhmAccountCreate(t: Translate, props: WhmSurfaceProps, authority?: SurfaceAuthority): string {
  const enabled = canCreate(props) && (authority === undefined || authority.presentation === 'live' && authority.canManage)
  if (authority?.presentation === 'read-only' && (!authority.canReadFacts || !authority.authorizedTools.has('create-account'))) props = { ...props, plans: undefined, accounts: undefined, resellers: undefined }
  const principal = principalOf(props)
  const plans = principal ? props.plans?.filter(plan => principal.kind === 'root' || plan.ownerId === null || plan.ownerId === principal.id) : undefined
  const submit = enabled && plans !== undefined && plans.length > 0
  const anchors = [['identity', t(msgctxt('theme:v2', 'Identity and domain'))], ['plan', t(msgctxt('theme:v2', 'Plan and resources'))], ['network', t('Network')], ['review', t('Review')]] as const
  const review = `<section class="v2-whm-create__section" id="v2-create-review" data-wizard-step="4" data-wizard-hidden="true" data-wizard-current="false" aria-labelledby="v2-create-review-heading"><h2 id="v2-create-review-heading">${escapeHtml(t('Review'))}</h2><p>${escapeHtml(t(msgctxt('theme:v2', 'The server checks capacity, permissions, address availability and the submitted plan.')))}</p><p data-account-create-status role="status" aria-live="polite" tabindex="-1" hidden></p><div class="v2-whm-create__actions"><button type="reset" class="v2-btn"${enabled ? '' : ' disabled'}>${escapeHtml(t('Discard'))}</button><button type="submit" class="v2-btn v2-btn--primary"${submit ? '' : ' disabled'}>${escapeHtml(t('Create account'))}</button></div></section>`
  const wizardFooter = `<div class="v2-wizard-nav"><button type="button" class="v2-btn" data-wizard-prev hidden${enabled ? '' : ' disabled'}>${escapeHtml(t('Previous'))}</button><button type="button" class="v2-btn v2-btn--primary" data-wizard-next${enabled ? '' : ' disabled'}>${escapeHtml(t('Next'))}</button></div>`
  return `<div class="v2-layout v2-whm-create" data-accounts-workspace data-approved-account-create-fields data-wizard="stepped"${enabled ? ' data-account-preflight-url="/api/accounts/preflight"' : ''} data-capability-state="${enabled ? 'authorized' : 'unavailable'}">${pageHeader(t, { breadcrumb: [{ label: t('Home'), href: '/whm' }, { label: t('Accounts'), href: '/whm/accounts' }, { label: t('Create account') }], route: '/whm/accounts/new', title: t('Create account'), description: t(msgctxt('theme:v2', 'The account gets its own UID, slice and quotas. Nothing is created until the server applies the request.')), status: { tone: 'neutral', label: t(msgctxt('theme:v2', 'Not created yet')) }, actionsHtml: `<button type="button" class="v2-btn" data-wizard-toggle aria-pressed="true"${enabled ? '' : ' disabled'}>${escapeHtml(t(msgid('Show all steps')))}</button>` })}<nav class="v2-whm-create__steps" aria-label="${escapeHtml(t(msgctxt('theme:v2', 'Create account progress')))}"><ol>${anchors.map(([key, label], index) => `<li><a href="#v2-create-${key}" data-wizard-go="${index + 1}"${index === 0 ? ' aria-current="step"' : ''}><span class="v2-num">${index + 1}</span>${escapeHtml(label)}</a></li>`).join('')}</ol></nav>${!enabled ? `<p class="v2-muted" role="status">${escapeHtml(t(msgctxt('theme:v2', 'Account creation is not qualified for this host or caller.')))}</p>` : ''}<div class="v2-whm-create__columns"><form class="v2-whm-create__form" id="whm-create-account-drawer" method="post" action="/api/accounts" data-create-account-form data-account-create-actor="${escapeHtml(principal ? principal.kind + ':' + principal.username : '')}">${identity(t, enabled)}${planSection(t, props, enabled)}${network(t, enabled)}${review}${wizardFooter}</form>${observations(t, props, plans)}</div></div>`
}

export const WHM_ACCOUNT_CREATE_CSS = `@media(max-width:600px){.v2-whm-create .v2-table tr:has(>td[data-phone-label])>th{grid-column:1/-1}.v2-whm-create .v2-table tr>td[data-phone-label]:nth-child(n){grid-column:1/-1;grid-row:auto;display:flex;align-items:baseline;justify-content:space-between;gap:var(--space-2);justify-self:stretch}.v2-whm-create td[data-phone-label]::before{content:attr(data-phone-label);font-size:13px;color:var(--muted)}}
.v2-whm-create .v2-btn,.v2-whm-create__steps a{min-inline-size:var(--target);min-block-size:var(--target)}
.v2-whm-create :is(.v2-btn,.v2-whm-create__steps a,.v2-whm-create__choice){transition:background-color 140ms ease-out,border-color 140ms ease-out,color 140ms ease-out,box-shadow 140ms ease-out,opacity 140ms ease-out,transform 140ms ease-out}
@media(prefers-reduced-motion:reduce){.v2-whm-create :is(.v2-btn,.v2-whm-create__steps a,.v2-whm-create__choice){transition:none}}
.v2-whm-create .v2-num,.v2-whm-create .v2-table td,.v2-whm-create__preview dd,.v2-whm-create__aside .v2-facts dd,.v2-whm-create [data-account-ip-address]{font-variant-numeric:tabular-nums}
.v2-whm-create__columns{display:grid;grid-template-columns:minmax(0,1.55fr) minmax(340px,1fr);align-items:stretch;gap:var(--space-3)}
.v2-whm-create__form,.v2-whm-create__aside{display:flex;flex-direction:column;gap:var(--space-3);min-inline-size:0}
@media(min-width:1241px){.v2-whm-create__aside>.v2-card:last-child,.v2-whm-create__form>.v2-whm-create__section:last-child{flex:1}.v2-whm-create__aside>.v2-card:last-child{display:flex;flex-direction:column}.v2-whm-create__aside>.v2-card:last-child>.v2-card__body{flex:1}}
.v2-whm-create__section{display:flex;flex-direction:column;gap:var(--space-3);padding:var(--space-3);margin:0;border:1px solid var(--line);border-radius:var(--radius-card);background:var(--surface);box-shadow:var(--shadow);min-inline-size:0}
.v2-whm-create__section>legend{float:inline-start;inline-size:100%;padding:0;margin:0}
.v2-whm-create__section>:is(legend,h2){font-size:16px;line-height:1.4;font-weight:600}
.v2-whm-create__section h3{font-size:14px;font-weight:600}
.v2-whm-create .v2-fields{align-items:start}
.v2-whm-create__password,.v2-whm-create__actions{display:flex;flex-wrap:wrap;align-items:center;gap:var(--space-2)}
.v2-whm-create__password>input{flex:1 1 200px;min-inline-size:0}
.v2-whm-create__steps{padding:var(--space-2) var(--space-3);border:1px solid var(--line);border-radius:var(--radius-card);background:var(--surface);box-shadow:var(--shadow)}
.v2-whm-create__steps>ol{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(180px,100%),1fr));list-style:none;padding:0;margin:0;gap:var(--space-1) var(--space-2)}
.v2-whm-create__steps a{display:flex;align-items:center;gap:12px;padding:6px 10px;border:1px solid transparent;border-radius:var(--radius-control);color:var(--text-2);font-size:13px;font-weight:600;text-decoration:none}
.v2-whm-create__steps a:hover{background:var(--subtle);border-color:var(--line);color:var(--accent)}
.v2-whm-create__steps a>span{flex:none;display:grid;place-items:center;inline-size:26px;block-size:26px;border-radius:var(--radius-pill);background:var(--sunken);color:var(--text-2);font-size:12px;font-weight:700}
.v2-whm-create__choices,.v2-whm-create__preview{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:var(--space-2)}
.v2-whm-create__choices--fit{grid-template-columns:repeat(auto-fit,minmax(200px,1fr))}
.v2-whm-create__ip{display:flex;flex-wrap:wrap;align-items:center;gap:var(--space-1) var(--space-2)}
.v2-whm-create__ip>output{padding-inline:13px}
.v2-whm-create__ip>p{flex:1 1 200px;min-inline-size:0;font-size:13px;color:var(--muted)}
.v2-whm-create__owners{display:flex;flex-direction:column;gap:var(--space-2);padding:0;border:0;margin:0;min-inline-size:0}
.v2-whm-create__owners>legend{float:inline-start;inline-size:100%;padding:0;font-size:14px;font-weight:600}
.v2-whm-create__choice{display:flex;align-items:flex-start;gap:12px;min-block-size:64px;padding:14px var(--space-2);border:1px solid var(--line);border-radius:var(--radius-notice);background:var(--surface);cursor:pointer}
.v2-whm-create__choice:hover{border-color:var(--line-strong);background:var(--subtle)}
.v2-whm-create__choice:has(input:checked){border-color:var(--accent-fill);background:var(--accent-soft);box-shadow:inset 0 0 0 1px var(--accent-fill)}
.v2-whm-create__choice:has(input:focus-visible){outline:2px solid var(--focus);outline-offset:2px}
.v2-whm-create__choice:has(input:disabled){cursor:not-allowed}
.v2-whm-create__choice:has(input:disabled:not(:checked)){background:var(--sunken);color:var(--muted)}
.v2-whm-create__choice>input{flex:none;margin-block-start:2px}
.v2-whm-create__choice>span,.v2-whm-create__preview>div{display:flex;flex-direction:column;min-inline-size:0;text-align:start}
.v2-whm-create__choice>span{gap:2px;font-size:14px}
.v2-whm-create__preview>div{gap:var(--space-1)}
.v2-whm-create__choice small{font-size:12px;line-height:1.5;color:var(--muted)}
.v2-whm-create__preview dt{font-size:12px;color:var(--muted)}
.v2-whm-create__preview dd{margin:0;font-size:13px;overflow-wrap:anywhere;unicode-bidi:plaintext}
.v2-whm-create .v2-field>label,.v2-whm-create__preview dt,.v2-whm-create__aside .v2-facts dt{text-box-trim:trim-end;text-box-edge:text}
.v2-whm-create__preview dd,.v2-whm-create__aside .v2-facts dd{text-box-trim:trim-start;text-box-edge:text}
.v2-whm-create .v2-table-scroll{border:1px solid var(--line);border-radius:var(--radius-notice)}
.v2-whm-create__steps a[aria-current=step]{border-color:var(--accent-line);background:var(--accent-soft);color:var(--accent)}
.v2-whm-create__steps a[aria-current=step]>span{background:var(--accent-fill);color:var(--on-accent)}
.v2-whm-create__steps a[data-step-state=done]{border-color:var(--ok-line);background:var(--ok-soft);color:var(--ok)}
.v2-whm-create__steps a[data-step-state=done]>span{background:var(--ok);color:var(--on-accent)}
.v2-whm-create :is(td,th){text-align:start}
.v2-whm-create__form :is([data-create-owner-capacity],[data-create-plan-preview]){display:flex;flex-direction:column;gap:var(--space-2);padding:var(--space-2);border:1px solid var(--line);border-radius:var(--radius-notice);background:var(--subtle)}
.v2-whm-create__form [data-create-plan-preview]>.v2-whm-create__preview{grid-template-columns:repeat(auto-fit,minmax(min(100px,100%),1fr))}
.v2-whm-create__form [data-create-owner-capacity]>.v2-facts{grid-template-columns:repeat(auto-fit,minmax(min(130px,100%),1fr))}
.v2-whm-create__form :is([data-create-owner-capacity],[data-create-plan-preview])>p{font-size:13px}
.v2-whm-create__form [data-create-plan-preview]>p:empty{display:none}
.v2-whm-create__review{display:flex;flex-direction:column;gap:var(--space-1);padding-block-start:12px;border-block-start:1px solid var(--line);min-inline-size:0}
.v2-whm-create__review>h3{font-size:14px;line-height:1.45;font-weight:600}
.v2-whm-create__review>.v2-whm-create__preview,.v2-whm-create__aside .v2-facts{display:flex;flex-direction:column;gap:6px}
.v2-whm-create__review>.v2-whm-create__preview>div,.v2-whm-create__aside .v2-facts>div{flex-direction:row;align-items:baseline;justify-content:space-between;gap:var(--space-2)}
.v2-whm-create__aside :is(.v2-whm-create__preview,.v2-facts) dt{flex:0 1 auto;min-inline-size:0;font-size:12px;color:var(--muted)}
.v2-whm-create__aside :is(.v2-whm-create__preview,.v2-facts) dd{min-inline-size:0;font-size:13px;text-align:end;overflow-wrap:anywhere;unicode-bidi:plaintext}
.v2-whm-create__aside .v2-card__body>p{font-size:13px;color:var(--muted)}
.v2-whm-create__checks{display:flex;flex-direction:column;list-style:none;margin:0;padding:0}
.v2-whm-create__checks>li{display:flex;align-items:baseline;justify-content:space-between;gap:12px;padding-block:10px;font-size:13px}
.v2-whm-create__checks>li+li{border-block-start:1px solid var(--line)}
.v2-whm-create__checks>li>span:first-child{min-inline-size:0;font-weight:600}
.v2-whm-create__checks>li>span:last-child{min-inline-size:0;font-size:12px;text-align:end;overflow-wrap:anywhere}
.v2-whm-create__progress{display:flex;flex-direction:column;gap:12px;margin:0;padding-inline-start:24px;font-size:13px}
.v2-whm-create__progress>li{padding-inline-start:var(--space-1)}
.v2-whm-create__progress>li::marker{color:var(--muted);font-variant-numeric:tabular-nums}
.v2-whm-create__progress>li>span{display:block}
.v2-whm-create__progress>li>span+span{font-size:12px}
.v2-whm-create__config-preview{border:1px solid var(--line);border-radius:var(--radius-notice);background:var(--surface)}
.v2-whm-create__config-preview>summary{display:flex;align-items:center;min-block-size:var(--target);padding-inline:var(--space-2);font-size:13px;font-weight:600;cursor:pointer}
.v2-whm-create__config-preview[open]>summary{border-block-end:1px solid var(--line)}
.v2-whm-create__config-fields{display:flex;flex-direction:column;gap:var(--space-2);padding:var(--space-2)}
@media(max-width:1240px){.v2-whm-create__columns{grid-template-columns:minmax(0,1fr);align-items:start}.v2-whm-create__aside{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(300px,100%),1fr));align-items:start}}
@media(max-width:640px){.v2-whm-create__section{padding:var(--space-2)}.v2-whm-create__steps{padding:var(--space-1) var(--space-2)}}
@media(max-width:600px){.v2-whm-create__choices,.v2-whm-create__preview{grid-template-columns:minmax(0,1fr)}.v2-whm-create__actions>.v2-btn,.v2-whm-create__password>.v2-btn{flex:1 1 auto}}
`
