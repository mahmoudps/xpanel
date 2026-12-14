// Board sample data for tests and the local fidelity script only.
// Product code must not import this module.
import type { Locale } from '../i18n.ts'
import { inlinePageScripts } from '../page-scripts.ts'
import { type FolderLink, type ComposeModel, renderCompose, xmailComposeFromProps } from './xmail-compose.ts'

const FIXTURE_BODY = '<p class="xp-mc-draft-p">Hi Layla,</p><p class="xp-mc-draft-p">Thanks, the staging checkout looks good. Karim and I went through the test plan this morning and everything passed except two points:</p><ol class="xp-mc-fixture-ol"><li>On phones, the coupon field hides the <strong>Pay</strong> button while the keyboard is open.</li><li>The shipping estimate shows the price without VAT; it should include it.</li></ol><p class="xp-mc-draft-p">Once both are fixed, go ahead with the switch on 2026-10-26 at 07:00 UTC. Karim\'s annotated screenshot is attached.</p><p class="xp-mc-draft-p">Best,<br>Alice</p><p class="xp-mc-fixture-sig xp-bp-fs-13">--<br>Alice Shop · alice-shop.com</p><blockquote class="xp-mc-fixture-quote xp-bp-fs-13"><p class="xp-mc-fixture-quote__hdr">On 2026-10-22 13:48 UTC, Layla Haddad &lt;layla@nour.dev&gt; wrote:</p><p class="xp-mc-fixture-quote__p">The new checkout is live on staging.alice-shop.com. It sits behind the Staging preview password you set up, so only the team can open it.</p></blockquote>'

const FIXTURE_RULES = '<li class="xp-mc-rule-item xp-bp-fs-13"><span aria-hidden="true" class="xp-mc-rule-num xp-bp-fs-12">1</span><span>From ends with <code class="xp-mc-rule-code xp-bp-mono">@atlas-pack.example</code>, move to <strong class="xp-mc-rule-strong">Suppliers</strong></span></li><li class="xp-mc-rule-item xp-bp-fs-13"><span aria-hidden="true" class="xp-mc-rule-num xp-bp-fs-12">2</span><span>Subject contains <code class="xp-mc-rule-code xp-bp-mono">Invoice</code>, move to <strong class="xp-mc-rule-strong">Invoices 2026</strong></span></li><li class="xp-mc-rule-item xp-bp-fs-13"><span aria-hidden="true" class="xp-mc-rule-num xp-bp-fs-12">3</span><span>To is <code class="xp-mc-rule-code xp-bp-mono">orders@alice-shop.com</code>, move to <strong class="xp-mc-rule-strong">Orders</strong></span></li>'


const fixtureFolders = (): FolderLink[] => [
  { label: 'Inbox', href: 'MailInbox.dc.html', icon: 'inbox', current: false, count: { text: '12', kind: 'pill' }, aria: 'Inbox, 12 unread' },
  { label: 'Sent', href: 'MailInbox.dc.html', icon: 'sent', current: false },
  { label: 'Drafts', href: 'MailCompose.dc.html', icon: 'drafts', current: false, count: { text: '2', kind: 'muted' }, aria: 'Drafts, 2 messages' },
  { label: 'Junk', href: 'MailInbox.dc.html', icon: 'junk', current: false, count: { text: '3', kind: 'strong' }, aria: 'Junk, 3 unread' },
  { label: 'Trash', href: 'MailInbox.dc.html', icon: 'trash', current: false },
  { label: 'Archive', href: 'MailInbox.dc.html', icon: 'archive', current: false },
]

const fixtureModel = (): ComposeModel => ({
  feedback: { sendOk: 'Sent to 3 recipients at 14:06 UTC and signed with DKIM for alice-shop.com. A copy is in Sent.', saved: 'Draft saved 14:06 UTC', savedNote: 'Draft saved to Drafts at 14:06 UTC.' },
  locale: 'en',
  product: false,
  mailbox: 'info@alice-shop.com',
  quotaText: '1.2 / 5 GB',
  quotaPct: 24,
  quotaMeasured: true,
  composeHref: 'MailCompose.dc.html',
  inboxHref: 'MailInbox.dc.html',
  folders: fixtureFolders(),
  custom: [
    { label: 'Orders', href: 'MailInbox.dc.html', icon: 'folder', current: false, count: { text: '4', kind: 'strong' }, aria: 'Orders, 4 unread' },
    { label: 'Suppliers', href: 'MailInbox.dc.html', icon: 'folder', current: false },
    { label: 'Invoices 2026', href: 'MailInbox.dc.html', icon: 'folder', current: false },
  ],
  vacationHref: '#vacation',
  vacationShort: 'Off',
  filtersHref: '#filters',
  filtersShort: '3 active',
  savedText: 'Draft saved 14:03 UTC',
  fromOptions: [
    { value: 'info@alice-shop.com', label: 'Alice Shop <info@alice-shop.com>' },
    { value: 'orders@alice-shop.com', label: 'Alice Shop Orders <orders@alice-shop.com>' },
    { value: 'alice@alice-shop.com', label: 'Alice <alice@alice-shop.com>' },
  ],
  fromValue: 'info@alice-shop.com',
  fromAddr: 'info@alice-shop.com',
  chips: [
    { field: 'to', name: 'Layla Haddad', addr: 'layla@nour.dev', invalid: false },
    { field: 'cc', name: 'Karim Mansour', addr: 'karim@alice-shop.com', invalid: false },
    { field: 'bcc', name: '', addr: 'accounts@alice-shop.com', invalid: false },
  ],
  subject: 'Re: Checkout redesign \u2014 staging build ready',
  bodyHtml: FIXTURE_BODY,
  numbersOn: true,
  attachments: [
    { name: 'checkout-phone-annotated.png', ext: 'PNG', state: '1.6 MB', stateColor: '#5D6B7E', uploading: false, pct: '0%', removeLabel: 'Remove checkout-phone-annotated.png' },
    { name: 'copy-changes.txt', ext: 'TXT', state: '4 KB', stateColor: '#5D6B7E', uploading: false, pct: '0%', removeLabel: 'Remove copy-changes.txt' },
    { name: 'shipping-banner.pdf', ext: 'PDF', state: 'Uploading 68% of 290 KB', stateColor: '#1D5BD6', uploading: true, pct: '68%', removeLabel: 'Cancel upload of shipping-banner.pdf' },
  ],
  attachSummary: '3 files, 1.9 MB',
  attachHelp: 'Sent size is about 2.6 MB of the 10 MB limit, because attachments grow by about a third in transit.',
  identityDkim: 'Signed for <span class="xp-mc-rule-code xp-bp-mono">alice-shop.com</span>, selector <span class="xp-mc-rule-code xp-bp-mono">xp2026</span>',
  identitySpf: '<span class="xp-mc-spf-pill xp-bp-pill xp-bp-fs-12"><span aria-hidden="true" class="xp-mc-spf-dot"></span>Published</span>',
  identitySize: '10 MB per message on this server',
  vacationStatus: 'Off',
  vacationOn: false,
  vacationOpenLabel: 'Set up responder',
  filtersCanManage: true,
  filterCount: '3 Sieve rules · run in order',
  filterRules: FIXTURE_RULES,
  wsHtml: '',
  actionHtml: '',
  logoutAttr: '',
  routeAttr: '',
})

const documentShell = (body: string): string => inlinePageScripts(`<!doctype html>
<html lang="en" dir="ltr">
<head>
<meta charset="utf-8">
<title>Compose — xMail</title>
<link rel="preconnect" href="https://fonts.googleapis.com">
<link href="https://fonts.googleapis.com/css2?family=IBM+Plex+Mono:wght@400;500&amp;family=IBM+Plex+Sans:wght@400;500;600;700&amp;family=IBM+Plex+Sans+Arabic:wght@400;500;600;700&amp;display=swap" rel="stylesheet">
<style>
body{margin:0;background:#F5F6F8;color:#101828;font-family:'IBM Plex Sans',sans-serif}
*{box-sizing:border-box}
a{color:#1D5BD6}a:hover{color:#1546A8}
:focus-visible{outline:2px solid #1D5BD6;outline-offset:2px}
</style>
</head>
<body>
${body}
</body>
</html>`)


export const renderFidelityDocument = (): string => documentShell(renderCompose(fixtureModel()))
export const renderLiveDocument = (locale: Locale = 'en'): string => documentShell(renderCompose(xmailComposeFromProps({ locale, mailbox: 'owner@example.test' })))
