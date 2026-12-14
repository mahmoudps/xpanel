import { type Locale, type MessageValues, translator, localeDirection } from '../i18n.ts'
import { escapeHtml } from '../tokens.ts'
import { renderMailSearchWorkspace } from './xmail-search.ts'
import { renderMailAttachments } from './xmail-attachments.ts'
import { renderClassicMailCards } from './mail-cards.ts'
import { mailCardsFor } from '../mail-cards.ts'

export const MAIL_TOOLS_STYLE = `<style>.xp-mail-tools{display:grid;gap:32px;min-inline-size:0;text-align:start}.xp-mail-tools :is(h2,h3,p,dl,dd,ul){margin:0}.xp-mail-tools__card{display:grid;gap:24px;padding:16px;min-inline-size:0}.xp-mail-tools__group{display:grid;gap:16px;min-inline-size:0}.xp-mail-tools__fields,.xp-mail-tools__facts{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,220px),1fr));gap:16px;min-inline-size:0}.xp-mail-tools .xp-field,.xp-mail-tools__facts>div{display:flex;flex-direction:column;gap:8px;min-inline-size:0}.xp-mail-tools .xp-field :is(input,select,textarea){box-sizing:border-box;inline-size:100%;min-inline-size:0;min-block-size:44px}.xp-mail-tools .xp-field textarea{min-block-size:144px;resize:vertical}.xp-mail-tools__actions{display:flex;flex-wrap:wrap;align-items:center;gap:16px}.xp-mail-tools__check{display:flex;align-items:center;gap:8px;min-block-size:44px}.xp-mail-tools__check input{inline-size:16px;block-size:16px;flex:none}.xp-mail-tools :is(button,a.xp-btn){min-block-size:44px}.xp-mail-tools :is(dd,p,td,bdi){overflow-wrap:anywhere}.xp-mail-tools[dir=rtl] :is(input,textarea)[dir=ltr]{text-align:right}.xp-mail-tools__links{display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,220px),1fr));gap:16px;list-style:none;padding:0}.xp-mail-tools__links li{display:grid;gap:8px;min-inline-size:0}.xp-mail-tools__links a{display:flex;align-items:center}.xp-mail-tools__table{overflow-x:auto;min-inline-size:0}.xp-mail-tools__table table{inline-size:100%;min-inline-size:760px}.xp-mail-tools [hidden]{display:none}@media(min-width:601px){.xp-mail-tools__card{padding:24px}}@media(max-width:639px){.xp-mail-tools__actions>*{flex:1 1 auto}}</style>`

/** Real mailbox search/attachment bindings and read-only quota; links retain existing workflows. */
export function renderMailTools(input: { locale: Locale; mailbox: string; canManage: boolean; searchAvailable?: boolean; attachmentsAvailable?: boolean; quotaAvailable?: boolean; searchIndexAvailable?: boolean }): string {
  const t = (message: string, values?: MessageValues): string => translator(input.locale)(message, values), locale = '?lang=' + input.locale
  const [toolsBefore = '', toolsAfter = ''] = t('Tools for {mailbox}').split('{mailbox}')
  const links = [
    ['/mail/inbox', t('Reply or forward'), t('Open a message in Inbox to reply or forward it.')],
    ['/mail/compose', t('Compose with attachments'), t('Use the existing message composer and attachment controls.')],
    ['/mail/tools/disk-usage', t('Mailbox storage'), t('Read folder usage and review cleanup before applying it.')],
    ['/mail/settings/forwarders', t('Mailbox forwarding'), t('Manage copies sent from this mailbox.')],
    ['/mail/settings/spam', t('Spam preferences'), t('Inspect inherited policy and mailbox-only preferences.')],
    ['/mail/tools/mailing-lists', t('Mailing lists'), t('Inspect your own memberships and allowed subscriptions.')],
  ]
  return `<div class="xp-mail-tools" lang="${input.locale}" dir="${localeDirection(input.locale)}">${MAIL_TOOLS_STYLE}
    <section class="xp-card xp-mail-tools__card" aria-labelledby="mail-tools-heading"><h2 id="mail-tools-heading">${t('More mail tools')}</h2><p class="xp-help">${escapeHtml(toolsBefore)}<bdi dir="ltr">${escapeHtml(input.mailbox)}</bdi>${escapeHtml(toolsAfter)}</p><ul class="xp-mail-tools__links">${links.map(([route, label, help]) => `<li><a class="xp-btn"${input.canManage ? ` href="${route}${locale}"` : ' aria-disabled="true"'}>${label}</a><p class="xp-help">${help}</p></li>`).join('')}</ul><p class="xp-help">${t('Mark a message as junk or not junk from its toolbar in Inbox; that also trains the spam filter.')}</p></section>
    <section class="xp-card xp-mail-tools__card" data-mail-tools-quota data-tools-mailbox="${escapeHtml(input.mailbox)}" data-tools-available="${input.canManage && input.quotaAvailable === true}" aria-labelledby="mail-tools-quota-heading"><h2 id="mail-tools-quota-heading">${t('Mailbox quota')}</h2><dl class="xp-mail-tools__facts"><div><dt>${t('Used bytes')}</dt><dd><bdi dir="ltr" data-tools-used>${t(msgid('Pending'))}</bdi></dd></div><div><dt>${t('Storage limit (bytes)')}</dt><dd><bdi dir="ltr" data-tools-limit>${t(msgid('Pending'))}</bdi></dd></div><div><dt>${t(msgctxt('xmail-tools', 'Observed at'))}</dt><dd><bdi dir="ltr" data-tools-observed>${t(msgid('Pending'))}</bdi></dd></div></dl><p class="xp-help" data-tools-status role="status">${t('Read the current quota from the mailbox server.')}</p><div class="xp-mail-tools__actions"><button class="xp-btn" type="button" data-tools-refresh disabled>${t('Read quota')}</button></div></section>
    ${renderMailSearchWorkspace({ locale: input.locale, mailbox: input.mailbox, available: input.canManage && input.searchAvailable === true, attachmentPanel: renderMailAttachments({ lang: input.locale, mailbox: input.mailbox, canRead: input.canManage && input.searchAvailable === true && input.attachmentsAvailable === true }) })}
    ${renderClassicMailCards(mailCardsFor('/mail/later', translator(input.locale), { canRead: input.canManage, canAct: () => input.canManage && input.searchIndexAvailable === true }), input.locale)}
  </div>`
}
