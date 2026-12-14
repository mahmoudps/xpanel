import { mailxCollectionsClientTemplates } from './mailx-collection-client-templates.ts'
import { accountCollaborationClientTemplates } from './routing-client-templates.ts'
import type { PanelSurfaceProps } from '../../../../contract.ts'
import { DESIGN_TOKENS } from '../../../../../design-system/tokens.ts'
import { tabPanel, tabs } from '../../../components/tabs.ts'
import { v2DavConnection } from '../files/dav-connection.ts'
import { actions, button, emailContext, esc, field, fields, header, input, missingAccount, page, section, select, state, table, unread, type PanelEmailAuthority } from './common.ts'

export function renderV2PanelCalendarsContacts(props: PanelSurfaceProps, authority?: PanelEmailAuthority): string {
  const { locale, t, account, canManage } = emailContext(props, authority)
  const route = '/email/calendars-contacts', title = t(msgid('Calendars and contacts'))
  const empty = t(msgid('Pending'))
  const owned = section('v2-collaboration-collections', t(msgid('Mailbox collections')),
    actions(button(t(msgid('Read saved collections')), { 'data-collaboration-refresh': true }, !canManage))
    + state(empty, { 'data-collaboration-status': true })
    + table('v2-collaboration-records', t(msgid('Saved mailbox collections')), [t(msgid('Mailbox')), t(msgid('Name')), t(msgid('Type')), t(msgid('Saved items')), t(msgid('Settings'))], unread(t, 5), { 'data-collaboration-collections': true })
    + `<p>${esc(t(msgid('This account overview includes only current owned mailbox metadata. Event bodies and contact details are managed in an independently authenticated xMail session.')))}</p>`)
  const creation = section('v2-collaboration-create', t(msgid('Create a calendar')),
    fields(field('collaboration-mailbox', t(msgid('Owner mailbox')), select('collaboration-mailbox', [['', t(msgid('Read mailboxes first'))]], { 'data-collaboration-mailbox': true }, true, ' dir="ltr"'))
      + field('collaboration-type', t(msgid('Collection type')), select('collaboration-type', [['calendar', t(msgctxt('account-collaboration-workspace', 'Calendar'))]]))
      + field('collaboration-name', t(msgid('Calendar name')), input('collaboration-name', { 'data-collaboration-name': true }, ' type="text" maxlength="200" autocomplete="off"'))
      + field('collaboration-color', t(msgid('Color (HEX)')), input('collaboration-color', { 'data-collaboration-color': true }, ` type="text" dir="ltr" maxlength="7" value="${esc(DESIGN_TOKENS.colors.light.accent)}" autocomplete="off" spellcheck="false"`))
      + field('collaboration-timezone', t(msgid('Time zone')), input('collaboration-timezone', { 'data-collaboration-timezone': true }, ' type="text" dir="ltr" maxlength="100" value="UTC" autocomplete="off" spellcheck="false"')))
    + `<p>${esc(t(msgid('Creates a real saved calendar for the selected mailbox using its existing writer and current ownership. Calendar edit and delete, defaults, descriptions, address books and task lists are in Collection settings below.')))}</p>`
    + actions(button(t(msgid('Create calendar')), { 'data-collaboration-create': true }, true, true)))
  const sharing = section('v2-collaboration-sharing', t(msgid('Current calendar sharing')),
    table('v2-collaboration-shares', t(msgid('Current same-account sharing')), [t(msgid('Owner')), t(msgid('Calendar')), t(msgid('Recipient')), t(msgctxt('account-collaboration-workspace', 'Permission'))], unread(t, 4), { 'data-collaboration-shares': true })
    + `<p>${esc(t(msgid('Only currently bound grants between mailboxes in this account appear here. Sharing changes require the existing xMail owner workflow; this portal does not change its permissions.')))}</p>`)
  const handoff = (landing: 'calendar' | 'contacts', label: string): string => `<span class="v2-panel-extra__handoff" data-handoff-control>${button(label, { 'data-handoff': 'xmail', 'data-handoff-mailbox-select': 'collaboration-mailbox', 'data-handoff-landing': landing, 'data-handoff-state': 'idle' }, !canManage)}<span data-handoff-status role="status" aria-live="polite" hidden></span></span>`
  const clients = section('v2-collaboration-clients', t(msgid('xMail and device setup')),
    actions(handoff('calendar', t(msgid('Open xMail calendars'))) + handoff('contacts', t(msgid('Open xMail contacts'))))
    + `<p>${esc(t(msgid('Opens the selected mailbox in xMail in a new tab with a sign-in link that works once. The account session and password are not transferred; reading messages there still requires the mailbox password.')))}</p>`
    + `<p>${esc(t(msgid('Calendar and contact apps sync these same collections. Connect them with the details under Calendar and contact sync.')))}</p>`)
  const tag = canManage ? 'form' : 'div'
  const calendarEditor = section('v2-mailx-calendar', t(msgid('Edit or delete a calendar')),
    `<${tag} class="v2-panel-extra__editor" data-mailx-calendar-editor${canManage ? ' novalidate' : ''}>`
    + fields(field('mailx-calendar-mailbox', t(msgid('Owner mailbox')), select('mailx-calendar-mailbox', [], { 'data-mailx-calendar-mailbox': true }, true, ' dir="ltr"'))
      + field('mailx-calendar-target', t(msgid('Calendar')), select('mailx-calendar-target', [], { 'data-mailx-calendar-target': true }, true, ' dir="ltr"'))
      + field('mailx-calendar-name', t(msgid('Calendar name')), input('mailx-calendar-name', { 'data-mailx-calendar-name': true }, ' type="text" maxlength="200" autocomplete="off"'))
      + field('mailx-calendar-color', t(msgid('Color (HEX)')), input('mailx-calendar-color', { 'data-mailx-calendar-color': true }, ' type="text" dir="ltr" maxlength="7" autocomplete="off" spellcheck="false"'))
      + field('mailx-calendar-timezone', t(msgid('Time zone')), input('mailx-calendar-timezone', { 'data-mailx-calendar-timezone': true }, ' type="text" dir="ltr" maxlength="100" autocomplete="off" spellcheck="false"')))
    + state(t(msgid('Pending')), { 'data-mailx-calendar-status': true })
    + actions(button(t(msgid('Edit collection')), { 'data-mailx-calendar-save': true }, true, true) + button(t(msgid('Delete collection')), { 'data-mailx-calendar-delete': true })) + `</${tag}>`)
  const collectionList = (kind: 'address-books' | 'task-lists', label: string, add: string): string =>
    `<section class="v2-panel-extra__groups"${!authority?.canRead || authority.presentation === 'read-only' || !account ? ' data-readonly="true"' : ''}><h3>${esc(label)}</h3>${table(`v2-${kind}`, label, [t(msgid('Name')), t(msgid('Description')), t(msgid('Default')), t(msgid('Actions'))], unread(t, 4), { [`data-mailx-${kind}`]: true })}${actions(button(add, { 'data-mailx-add': kind }))}</section>`
  const settings = section('v2-mailx-settings', t(msgid('Collection settings')),
    `<${tag} class="v2-panel-extra__editor" data-mailx-collections-form${canManage ? ' novalidate' : ''}><p>${esc(t(msgid('Calendar and contact apps sync these same address books, task lists and descriptions. Defaults are saved for each mailbox.')))}</p>`
    + fields(field('mailx-collections-mailbox', t(msgid('Mailbox')), select('mailx-collections-mailbox', [], { 'data-mailx-collections-mailbox': true }, true, ' dir="ltr"'))
      + field('mailx-collections-default', t(msgid('Default calendar')), select('mailx-collections-default', [], { 'data-mailx-collections-default': true }, true, ' dir="ltr"')))
    + `<div class="v2-panel-extra__fields" data-mailx-descriptions><p>${esc(t(msgid('Nothing has been read.')))}</p></div>`
    + collectionList('address-books', t(msgid('Address books')), t(msgid('Add address book'))) + collectionList('task-lists', t(msgid('Task lists')), t(msgid('Add task list')))
    + state(t(msgid('Pending')), { 'data-mailx-collections-status': true })
    + actions(`<button type="${canManage ? 'submit' : 'button'}" class="v2-btn v2-btn--primary" data-mailx-collections-save disabled>${esc(t(msgid('Save collection settings')))}</button>` + button(t(msgid('Refresh')), { 'data-mailx-collections-refresh': true }, !canManage)) + `</${tag}>`)
  const davReadable = canManage && props.catalog?.some(tool => tool.id === 'calendars-contacts-config' && tool.status === 'verified') === true
  const dav = section('v2-mailx-dav', t(msgid('Calendar and contact sync (CalDAV and CardDAV)')), v2DavConnection({ t, factsClass: 'v2-panel-extra__facts', actionsClass: 'v2-panel-extra__actions', accountId: account?.id ?? '', canRead: davReadable,
    table: (columns, body) => table('v2-dav-principals', t(msgid('Device connection')), columns, body, { 'data-dav-rows': true }) }))
  const ro = !authority?.canRead || authority.presentation === 'read-only' || !account ? ' data-readonly="true"' : ''
  const collabTabs: readonly (readonly [string, string, string])[] = [
    ['collections', t(msgid('Mailbox collections')), `<div class="v2-panel-extra__groups"${ro} data-account-collaboration data-collaboration-enabled="${canManage}">${owned}${creation}${sharing}${clients}${accountCollaborationClientTemplates()}</div>`],
    ['settings', t(msgid('Collection settings')), `<div class="v2-panel-extra__groups"${ro} data-mailx-collections data-mailx-collections-can-read="${canManage}" data-mailx-can-manage="${canManage}">${calendarEditor}${settings}${mailxCollectionsClientTemplates()}</div>`],
    ['sync', t(msgid('Calendar and contact sync (CalDAV and CardDAV)')), dav],
  ]
  const workspaceTabs = `<div class="v2-panel-extra__groups" data-presentation-tabs="panels">${tabs({ label: title, tabs: collabTabs.map(([key, label], index) => ({ id: `v2-collab-tab-${key}`, label, panelId: `v2-collab-panel-${key}`, selected: index === 0, hooks: { 'data-presentation-tab': key } })) })}${collabTabs.map(([key, , bodyHtml], index) => tabPanel({ id: `v2-collab-panel-${key}`, tabId: `v2-collab-tab-${key}`, hidden: index > 0, sectionSpacing: true, bodyHtml })).join('')}</div>`
  return page(locale, route, header(t, route, title, t(msgctxt('theme:v2', 'Manage saved mailbox collections and open their independent xMail workflows.'))) + workspaceTabs)
}
