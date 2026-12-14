import { dnsEditorTemplates } from '../../../client-templates/data-workspaces.ts'
import type { PanelSurfaceProps } from '../../../../contract.ts'
import { v2Messages } from '../../../messages.ts'
import { card, statusPill, tabPanel, tabs } from '../../../components/index.ts'
import { escapeHtml } from '../../../html.ts'
import { renderV2DnssecCard } from './dnssec.ts'
import { listFilter, listFilterEmpty, missingServiceAccount, phoneLabels, serviceButton, serviceFacts, serviceField, serviceHeader, serviceSelect, technical, type PanelServiceAuthority } from './common.ts'

/** Desired-state editor. Public DNS answers and mail delivery are separate observations. */
export function renderV2DnsPage(props: PanelSurfaceProps, authority: PanelServiceAuthority = { canManage: false }): string {
  const t = v2Messages.translator(props.locale ?? 'en')
  const readOnly = authority.presentation === 'read-only'
  const missing = readOnly ? undefined : missingServiceAccount(t, props)
  if (missing) return missing
  const principal = props.visibility?.principal
  const account = !readOnly || authority.canReadFacts === true && principal?.kind === 'user' && props.account?.id === principal.accountId ? props.account : undefined
  const domains = (account && (!readOnly || authority.authorizedTools?.has('domains')) ? props.domains ?? [] : []).filter(domain => domain.accountId === (account?.id ?? ''))
  const selected = domains.find(domain => domain.name === props.activeDomain)
    ?? domains.find(domain => domain.name === (account?.primaryDomain ?? '')) ?? domains[0]
  const canManage = !!account && !readOnly && authority.canManage && domains.length > 0
  const disabled = canManage ? '' : ' disabled'
  const zoneOptions = domains.map(domain => `<option value="${escapeHtml(domain.name)}"${domain.id === selected?.id ? ' selected' : ''}>${escapeHtml(domain.name)}</option>`).join('')
  // Board header: the zone picker and Add record. They stay inside the editor scope the controller reads.
  const zonePicker = `<div class="v2-panel-service__head-field"><label for="v2-dns-zone">${escapeHtml(t('Zone'))}</label>${serviceSelect(`<select id="v2-dns-zone" data-dns-zone dir="ltr"${disabled}>${zoneOptions}</select>`)}</div>`
  const heads = [t('Name'), t('Type'), 'TTL', t('Content'), t('Priority'), t('Actions')]
  // Board record filter: each record row names its type through the type select (data-list-field="type").
  const filter = listFilter(t, { id: 'v2-dns-filter', label: t(msgctxt('theme:v2', 'Filter records')), group: t('Record type'), key: 'type', open: canManage,
    options: [['', t('All')], ...['A', 'AAAA', 'CNAME', 'MX', 'TXT', 'NS', 'SRV', 'CAA'].map(type => [type, type] as const)] })
  const accountPicker = serviceField('v2-dns-account', t('Account'), serviceSelect(`<select id="v2-dns-account" data-dns-account disabled><option value="${escapeHtml((account?.id ?? ''))}">${escapeHtml((account?.username ?? ''))}</option></select>`))
  const newZone = serviceField('v2-dns-new-name', t('New zone name'), `<input id="v2-dns-new-name" data-dns-new-name dir="ltr" type="text" autocomplete="off" disabled>`)
  const table = `<div class="v2-panel-service__table" tabindex="0" role="region" aria-label="${escapeHtml(t('DNS records'))}"><table class="v2-table"${phoneLabels(heads)}><thead><tr>${heads.map(label => `<th scope="col">${escapeHtml(label)}</th>`).join('')}</tr></thead><tbody data-dns-records><tr><td colspan="6">${escapeHtml(t('Pending'))}</td></tr></tbody></table></div>`
  const editor = card({
    flush: true,
    hooks: { 'data-list-filter': true },
    bodyHtml: `<div class="v2-panel-service__inset">${filter}</div>${table}${listFilterEmpty(t('No records match the current filter.'))}<div class="v2-panel-service__inset v2-panel-service__inset--foot"><p data-dns-status data-state="unread" role="status">${escapeHtml(canManage ? t('Pending') : t('Zone editing is unavailable here. Saved zone records were not read and no change is possible.'))}</p><div class="v2-panel-service__actions">${serviceButton(t('Save zone'), { 'data-dns-save': true }, true, true)}${serviceButton(t('Delete zone'), { 'data-dns-delete': true }, true)}</div><details class="v2-panel-service__disclosure"><summary>${escapeHtml(t('Add zone'))}</summary><fieldset><legend>${escapeHtml(t('Add zone'))}</legend><div class="v2-panel-service__fields">${accountPicker}${newZone}</div><div class="v2-panel-service__actions">${serviceButton(t('Add zone'), { 'data-dns-add-zone': true }, true)}</div></fieldset></details></div>${dnsEditorTemplates(message => escapeHtml(t(message)))}`,
  })
  const summary = card({
    title: selected?.name ?? t('Zone'), titleId: 'v2-dns-summary-heading',
    actionsHtml: statusPill({ tone: 'neutral', label: t('Pending') }),
    bodyHtml: serviceFacts([
      { label: t('Zone'), valueHtml: selected ? technical(selected.name) : '—' },
      { label: t(msgctxt('theme:v2', 'Name servers')), valueHtml: '—' },
      { label: t('Serial'), valueHtml: '—' },
      { label: t(msgctxt('theme:v2', 'Last update')), valueHtml: '—' },
    ]),
  })
  const delivery = card({
    title: t('Email deliverability'), titleId: 'v2-dns-delivery-heading',
    description: t(msgctxt('theme:v2', 'Public SPF, DKIM, DMARC and reverse DNS have not been checked by this page.')),
    bodyHtml: `<div class="v2-panel-service__fields">${['SPF', 'DKIM', 'DMARC'].map(label => `<div class="v2-panel-service__note"><h3>${label}</h3>${statusPill({ tone: 'neutral', label: t('Pending') })}</div>`).join('')}</div>`,
  })
  const process = card({
    title: t('How a change is applied'), titleId: 'v2-dns-how-heading',
    bodyHtml: `<div class="v2-panel-service__note"><p>${escapeHtml(t(msgctxt('theme:v2', 'The saved desired state is checked and reconciled on the host. A refused request keeps the draft for review; an uncertain result is read back before another change.')))}</p><p>${escapeHtml(t(msgctxt('theme:v2', 'Resolvers can continue serving a cached answer until its TTL expires. Saving records does not confirm what public resolvers serve.')))}</p></div>`,
  })
  const reference = card({
    title: t(msgctxt('theme:v2', 'Record types')), titleId: 'v2-dns-types-heading',
    bodyHtml: `<div class="v2-panel-service__note"><p>${escapeHtml(t(msgctxt('theme:v2', 'A and AAAA point to addresses. CNAME points to another host name. MX and SRV include a priority; TXT and CAA store their record content.')))}</p><p>${escapeHtml(t(msgctxt('theme:v2', 'The row editor validates the name, type, content, TTL and priority before saving the zone.')))}</p></div>`,
  })
  const dnssecCard = account ? renderV2DnssecCard(t, { zones: domains.map(domain => domain.name), ...(selected ? { selected: selected.name } : {}), connected: !readOnly && authority.qualifiedTools?.has('dnssec') === true }) : ''
  const dnsTabs: readonly (readonly [string, string, string])[] = [
    ['summary', t('Zone'), `<div class="v2-panel-service__pair">${summary}${delivery}</div>`],
    ...(dnssecCard ? [['dnssec', 'DNSSEC', dnssecCard] as const] : []),
    ['reference', t('Workspace information'), `<div class="v2-panel-service__pair">${process}${reference}</div>`],
  ]
  const detailsTabs = `<div class="v2-panel-service__tabs" data-presentation-tabs="panels">${tabs({ label: t('Zone editor'), tabs: dnsTabs.map(([key, label], index) => ({ id: `v2-dns-tab-${key}`, label, panelId: `v2-dns-panel-${key}`, selected: index === 0, hooks: { 'data-presentation-tab': key } })) })}${dnsTabs.map(([key, , bodyHtml], index) => tabPanel({ id: `v2-dns-panel-${key}`, tabId: `v2-dns-tab-${key}`, hidden: index > 0, sectionSpacing: true, bodyHtml })).join('')}</div>`
  return `<section class="v2-panel-service"${readOnly || !account ? ' data-readonly="true"' : ''} data-v2-panel-service="dns"><div class="v2-panel-service__editor" data-dns-editor${canManage ? '' : ' data-readonly="true"'}>${serviceHeader(t, '/domains/zone-editor', t('Zone editor'), t('Review records and check deliverability separately.'), { actionsHtml: zonePicker + serviceButton(t('Add record'), { 'data-dns-add-record': true }, true, true) })}${editor}</div>${detailsTabs}</section>`
}
