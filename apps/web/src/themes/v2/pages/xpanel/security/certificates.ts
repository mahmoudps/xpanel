import type { PanelSurfaceProps } from '../../../../contract.ts'
import { formatAsciiDate } from '../../../../../display-format.ts'
import { renderGuidedWizard } from '../../../../../features/wizards/flow.ts'
import { actions, area, button, check, deniedPage, esc, facts, field, fields, input, note, page, pair, section, select, settingsContext, status, table, technical, unreadRow, NO_SETTINGS_AUTHORITY, type PanelSettingsAuthority } from '../settings/common.ts'

export function renderV2CertificateIssuePage(props: PanelSurfaceProps, authority: PanelSettingsAuthority = NO_SETTINGS_AUTHORITY): string {
  const c = settingsContext(props, authority), { t } = c, title = t(msgctxt('theme:v2', 'Certificate wizard')), description = t(msgid('Choose the certificate, names and validation, then review installation.'))
  const sources = section('v2-issue-source', t(msgctxt('theme:v2', 'Where does the certificate come from?')), `<fieldset class="v2-panel-settings__plain"><legend>${esc(t(msgid('Certificate source')))}</legend><div class="v2-panel-settings__choices"><label class="v2-panel-settings__choice"><input type="radio" name="v2-certificate-source" value="acme" checked disabled><span><strong>${esc(t(msgid('ACME (Let’s Encrypt)')))}</strong></span></label><label class="v2-panel-settings__choice"><input type="radio" name="v2-certificate-source" value="upload" disabled><span><strong>${esc(t(msgid('Uploaded')))}</strong></span></label><label class="v2-panel-settings__choice"><input type="radio" name="v2-certificate-source" value="self-signed" disabled><span><strong>${esc(t(msgid('Self-signed')))}</strong></span></label></div></fieldset>`
    + note(t(msgctxt('theme:v2', 'This operation issues or renews the selected domain through ACME. Other certificate sources remain visible and are managed in the certificate workspace.'))))
  const domain = section('v2-issue-names', t(msgid('Domain')), fields(field('v2-issue-domain', t(msgid('Domain')), select('v2-issue-domain', 'domain', (c.domains ?? []).map(item => [item.name, item.name]), ' required', !c.editable || !c.domains?.length, c.selected?.name)))
    + note(t(msgctxt('theme:v2', 'The certificate names are chosen by the server from the owned domain. Arbitrary names and wildcard requests are not submitted by this form.'))))
  const validation = section('v2-issue-validation', t(msgid('Validation')), `<fieldset class="v2-panel-settings__plain" disabled><legend>${esc(t(msgctxt('theme:v2', 'How should the authority check the names?')))}</legend><div class="v2-panel-settings__choices"><label class="v2-panel-settings__choice"><input type="radio" name="v2-certificate-validation" value="http-01" checked disabled><span><strong><bdi dir="ltr" class="v2-mono">HTTP-01</bdi></strong></span></label><label class="v2-panel-settings__choice"><input type="radio" name="v2-certificate-validation" value="dns-01" disabled><span><strong><bdi dir="ltr" class="v2-mono">DNS-01</bdi></strong></span></label></div></fieldset>`)
  const review = section('v2-issue-install', t(msgid('Install on')), facts([{ label: t(msgid('Account')), valueHtml: technical((c.account?.username ?? '')) }, { label: t(msgid('Domain')), valueHtml: `<bdi dir="ltr" class="v2-mono" data-form-review-field="domain">${c.selected ? esc(c.selected.name) : esc(t(msgid('Pending')))}</bdi>` }, { label: t(msgid('Result')), valueHtml: esc(t(msgctxt('theme:v2', 'No certificate request has run.'))) }])
    + '<p data-certificate-status role="status" hidden></p>'
    + `<div class="v2-panel-settings__foot"><span class="v2-muted">${esc(t(msgid('The server answers the HTTP-01 check on port 80. Application to the web server remains unverified until host reconciliation reports it.')))}</span><button type="submit" class="v2-btn v2-btn--primary"${!c.editable || !c.domains?.length ? ' disabled' : ''}>${esc(t(msgid('Issue or renew')))}</button></div>`)
  const choices = section('v2-issue-choices', t(msgctxt('theme:v2', 'Your choices')), facts([{ label: t(msgid('Certificate source')), valueHtml: esc(t(msgid('ACME (Let’s Encrypt)'))) }, { label: t(msgid('Validation')), valueHtml: technical('HTTP-01') }, { label: t(msgid('Domain')), valueHtml: `<bdi dir="ltr" class="v2-mono" data-form-review-field="domain">${c.selected ? esc(c.selected.name) : esc(t(msgid('Pending')))}</bdi>` }], { 'data-rows': true }))
  const wildcards = section('v2-issue-wildcards', t(msgctxt('theme:v2', 'About wildcard certificates')), note(t(msgctxt('theme:v2', 'Wildcard names require DNS validation. This form does not submit DNS-provider credentials or claim that DNS validation is available.'))))
  const wizard = renderGuidedWizard({
    id: 'panel-cert-issue-wizard',
    activeStepIndex: 0,
    disabled: !c.editable,
    locale: props.locale,
    copy: t,
    hideSubmit: true,
    preflightState: { tone: c.editable && c.domains?.length ? 'ok' : 'neutral', message: c.editable && c.domains?.length ? t(msgid('Domain selected for ACME validation')) : t(msgid('Select an owned domain')) },
    changePlan: [
      { label: t(msgid('Certificate source')), before: t(msgid('Existing certificate')), after: t(msgid('ACME (Let’s Encrypt)')) },
      { label: t(msgid('Validation')), before: '—', after: 'HTTP-01' },
    ],
    steps: [
      { id: 'source', label: t(msgid('Certificate source')), bodyHtml: pair(sources, domain) },
      { id: 'validation', label: t(msgid('Validation')), bodyHtml: pair(validation, wildcards) },
      { id: 'install', label: t(msgid('Install')), bodyHtml: pair(review, choices) },
    ],
  })
  const form = `<form class="v2-panel-settings__groups" data-certificate-form data-form-review data-account-username="${esc((c.account?.username ?? ''))}">${wizard}</form>`
  return page(props, authority, '/security/ssl/issue', title, description, form)
}

export function renderV2CertificateFilesPage(props: PanelSurfaceProps, authority: PanelSettingsAuthority = NO_SETTINGS_AUTHORITY): string {
  const c = settingsContext(props, authority), { t } = c, title = t(msgctxt('theme:v2', 'Certificate files')), description = t(msgctxt('theme:v2', 'Inspect certificate metadata and prepare certificate files without exposing saved private keys.'))
  // Every control starts disabled; the SSL storage client enables it after an authorized read.
  const off = true, unread = t(msgid('Pending'))
  const submit = (label: string): string => `<button type="submit" class="v2-btn v2-btn--primary"${off ? ' disabled' : ''}>${esc(label)}</button>`
  // Without authority the same layout renders with no live form, so nothing can submit.
  const form = (hook: string, body: string, label: string): string => c.editable ? `<form class="v2-panel-settings__groups" ${hook}>${body}${actions(submit(label))}</form>` : `<div class="v2-panel-settings__groups" ${hook.replace(/-form$/, '-layout')}>${body}${actions(submit(label))}</div>`
  const names = (id: string) => field(id, t(msgid('Names')), area(id, 'names', ' class="v2-mono" dir="ltr" rows="3" spellcheck="false" autocomplete="off" required', off), t(msgid('One host name per line. The first name is the common name.')))
  const subject = (id: string) => fields(field(id + '-org', t(msgid('Organization')), input(id + '-org', 'organization', 'text', ' dir="auto" maxlength="64"', off))
    + field(id + '-country', t(msgid('Country code')), input(id + '-country', 'country', 'text', ' class="v2-mono" dir="ltr" maxlength="2" pattern="[A-Z]{2}"', off)) + field(id + '-email', t(msgid('Contact email')), input(id + '-email', 'email', 'email', ' class="v2-mono" dir="ltr" maxlength="200"', off)))
  const keyType = (id: string) => field(id, t(msgid('Key type')), select(id, 'keyType', [], '', off))
  // Installed certificate records of this account, as saved in state; key material is never part of them.
  const stored = c.account ? props.certificates?.filter(item => item.accountId === c.account!.id) : undefined
  const installed = stored?.map(item => `<tr><td>${item.names.map(name => technical(name)).join('<br>')}</td><td>${technical(item.source)}</td><td class="v2-num">${technical(formatAsciiDate(item.notAfter, { includeTime: false }))}</td><td>${esc(t(msgctxt('theme:v2', 'Private key is never displayed.')))}</td></tr>`).join('')
    || unreadRow(4, stored ? t(msgctxt('theme:v2', 'No certificate records were returned.')) : t(msgid('Pending')))
  const inventory = section('v2-certificate-installed', t(msgid('Installed certificates')), table('v2-certificate-installed-table', t(msgid('Installed certificates')), [t(msgid('Names')), t(msgid('Source')), t(msgid('Expires')), t(msgid('Private key'))], installed)
    + note(t(msgctxt('theme:v2', 'Stored certificate records do not prove that a certificate is served by a website.'))))
  const certificates = section('v2-certificate-records', t(msgid('Certificates in SSL storage')), table('v2-certificate-files-table', t(msgid('Certificates in SSL storage')), [t(msgid('ID')), t(msgid('Names')), t(msgid('Issuer')), t(msgid('Expires')), t(msgid('Private key')), t(msgid('Public key')), t(msgid('Actions'))], unreadRow(7, unread), { 'data-ssl-store-certificates': true })
    + form('data-ssl-store-install-form', fields(field('v2-install-certificate', t(msgid('Stored certificate')), select('v2-install-certificate', 'storeCertificateId', [], ' required', off)) + field('v2-install-domain', t(msgid('Domain')), select('v2-install-domain', 'domain', [], ' dir="ltr" required', off)))
      + field('v2-install-bundle', t(msgid('CA bundle (optional)')), area('v2-install-bundle', 'caBundlePem', ' class="v2-mono" dir="ltr" rows="4" spellcheck="false" autocomplete="off"', off)), t(msgid('Install'))))
  const upload = section('v2-certificate-upload', t(msgid('Upload a private key and certificate')), form('data-ssl-store-import-form', fields(field('v2-cert-key', t(msgid('Private key')), area('v2-cert-key', 'keyPem', ' class="v2-mono" dir="ltr" rows="6" spellcheck="false" autocomplete="off"', off))
    + field('v2-cert-pem', t(msgid('Certificate')), area('v2-cert-pem', 'certificatePem', ' class="v2-mono" dir="ltr" rows="6" spellcheck="false" autocomplete="off"', off))), t(msgid('Save to SSL storage'))))
  const key = section('v2-certificate-key', t(msgctxt('theme:v2', 'Private keys')), form('data-ssl-store-key-form', fields(keyType('v2-key-type') + field('v2-key-label', t(msgid('Name')), input('v2-key-label', 'label', 'text', ' dir="auto" maxlength="64"', off))), t(msgctxt('theme:v2', 'Generate key')))
    + table('v2-certificate-key-table', t(msgctxt('theme:v2', 'Private keys')), [t(msgid('ID')), t(msgid('Type')), t(msgid('Public key')), t(msgid('Actions'))], unreadRow(4, unread), { 'data-ssl-store-keys': true }))
  const csr = section('v2-certificate-csr', t(msgctxt('theme:v2', 'Certificate signing request')), form('data-ssl-store-csr-form', fields(field('v2-csr-key', t(msgid('Private key')), select('v2-csr-key', 'keyId', [], '', off)) + keyType('v2-csr-key-type')) + names('v2-csr-names') + subject('v2-csr')
    + field('v2-csr-passphrase', t(msgid('Challenge passphrase (optional)')), input('v2-csr-passphrase', 'passphrase', 'password', ' dir="ltr" maxlength="64" autocomplete="off"', off), t(msgid('Some certificate authorities ask for it to revoke a certificate. It is written into the request and not stored anywhere else.'))), t(msgctxt('theme:v2', 'Generate CSR')))
    + table('v2-certificate-csr-table', t(msgctxt('theme:v2', 'Certificate signing request')), [t(msgid('ID')), t(msgid('Names')), t(msgid('Public key')), t(msgid('Actions'))], unreadRow(4, unread), { 'data-ssl-store-csrs': true }))
  const selfSigned = section('v2-certificate-self-signed', t(msgid('Self-signed certificate')), form('data-ssl-store-certificate-form', fields(field('v2-self-key', t(msgid('Private key')), select('v2-self-key', 'keyId', [], '', off)) + keyType('v2-self-key-type')
    + field('v2-self-days', t(msgid('Valid for (days)')), input('v2-self-days', 'days', 'number', ' class="v2-num" dir="ltr" min="1" max="3650" value="365" required', off))) + names('v2-self-names') + subject('v2-self'), t(msgid('Generate certificate'))))
  const viewer = `<section class="v2-card" data-ssl-store-viewer hidden aria-labelledby="v2-ssl-store-viewer-title"><h2 id="v2-ssl-store-viewer-title" data-ssl-store-viewer-title></h2><pre class="v2-mono" dir="ltr" data-ssl-store-pem></pre>${actions(button(t(msgid('Close')), { 'data-ssl-store-viewer-close': true }))}</section>`
  const limits = `<div class="v2-panel-settings__groups">${status(unread, { 'data-ssl-store-status': true })}${actions(button(t(msgid('Read SSL storage')), { 'data-ssl-store-refresh': true }, off))}<details class="v2-panel-settings__disclosure"><summary>${esc(t(msgid('Limits of this page')))}</summary>${note(t(msgid('Keys, signing requests and certificates are files in ~/ssl of this account, readable only by it, and account backups include them. A private key is shown only when you choose View.'))) + note(t(msgid('Requests and self-signed certificates are made with openssl on the server. Installing saves the certificate for the domain; the served certificate is not verified here.')))}</details></div>`
  const uploadDisclosure = `<details class="v2-card v2-panel-settings__disclosure"><summary>${esc(t(msgid('Upload a private key and certificate')))}</summary><div class="v2-panel-settings__groups">${upload}${selfSigned}</div></details>`
  const keysDisclosure = `<details class="v2-card v2-panel-settings__disclosure"><summary>${esc(t(msgctxt('theme:v2', 'Private keys')))}</summary><div class="v2-panel-settings__groups">${key}${csr}</div></details>`
  return page(props, authority, '/security/ssl/files', title, description, inventory + certificates + viewer + uploadDisclosure + keysDisclosure + limits + '<template data-xp-template="ssl-store-action"><button type="button" class="v2-btn" data-xp-slot="label" disabled></button></template>',
    { 'data-ssl-store': true, 'data-ssl-store-mode': 'account', 'data-ssl-store-username': c.account?.username ?? '', 'data-ssl-store-can-read': String(c.editable), 'data-ssl-store-can-manage': String(c.editable) })
}
