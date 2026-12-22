import { describe, expect, it, vi } from 'vitest'
import { apiPost } from '../../../lib/api-client.ts'
import { translate } from '../../../lib/i18n.tsx'
import { prepareMessage } from './ComposePage.tsx'
import { saveMailDraft, sendMailMessage } from './mail-api.ts'

vi.mock('../../../lib/api-client.ts', async original => ({
  ...await original<typeof import('../../../lib/api-client.ts')>(),
  apiPost: vi.fn(),
}))

const first = { address: 'one@example.invalid', valid: true }
const second = { address: 'two@example.invalid', valid: true }
const message = {
  to: [first], cc: [], bcc: [], subject: '  Test  ', text: 'اختبار',
  attachments: [], identity: null, requestReadReceipt: false,
}

describe('xMail compose', () => {
  it('omits a disabled request and sends only the explicit boolean with the message and draft', async () => {
    const plain = prepareMessage(message, 1024).payload
    const optedIn = prepareMessage({ ...message, requestReadReceipt: true }, 1024).payload
    expect(plain).toEqual({ to: first.address, cc: '', bcc: '', subject: 'Test', text: message.text })
    expect(optedIn).toEqual({ ...plain, requestReadReceipt: true })
    const expectedDraft = { uid: 3, uidValidity: 8, revision: 'offline' }
    await saveMailDraft({ ...optedIn, expectedDraft })
    await sendMailMessage(optedIn)
    await sendMailMessage(plain)
    expect(vi.mocked(apiPost).mock.calls).toEqual([
      ['/api/webmail/drafts', { ...optedIn, expectedDraft }],
      ['/api/webmail/send', optedIn],
      ['/api/webmail/send', plain],
    ])
  })

  it('checks the complete encoded request including identity, attachments and receipt', () => {
    const fields = {
      ...message, requestReadReceipt: true, identity: { id: 'demo', computedRevision: 'offline' },
      attachments: [{ filename: 'example.txt', contentType: 'text/plain', contentBase64: 'YQ==' }],
    }
    const { bytes, payload } = prepareMessage(fields, 1024)
    expect(payload).toMatchObject({ identityId: 'demo', expectedIdentityRevision: 'offline', attachments: fields.attachments })
    expect(bytes).toBe(new TextEncoder().encode(JSON.stringify(payload)).length)
    expect(prepareMessage(fields, bytes).checks.every(check => !check.error)).toBe(true)
    expect(prepareMessage(fields, bytes - 1).checks.at(-1)?.error).toBe('attachmentRequestTooLarge')
  })

  it('shows missing fields and rejects invalid addresses and more than 100 recipients', () => {
    const blank = prepareMessage({ ...message, to: [], subject: ' ', text: '\n' }, 1024)
    expect(blank.checks.map(check => check.error)).toEqual([
      'validationNoRecipient', 'validationNoSubject', 'validationNoBody', null,
    ])
    const invalid = prepareMessage({ ...message, bcc: [{ address: 'invalid', valid: false }] }, 1024)
    expect(invalid.checks[0].error).toBe('validationInvalidRecipient')
    const cc = Array.from({ length: 99 }, (_, i) => ({ address: `test${i}@example.invalid`, valid: true }))
    expect(prepareMessage({ ...message, cc }, 4096).checks[0].error).toBeNull()
    expect(prepareMessage({ ...message, cc, bcc: [second] }, 4096).checks[0].error).toBe('validationTooManyRecipients')
  })

  it('warns about exposed recipients without moving addresses or putting them in the checklist', () => {
    expect(prepareMessage(message, 1024).privacy).toBeNull()
    expect(prepareMessage({ ...message, to: [], bcc: [first, second] }, 1024).privacy).toBeNull()
    expect(prepareMessage({ ...message, cc: [second] }, 1024).privacy).toBe('checkVisibility')
    expect(prepareMessage({ ...message, bcc: [second] }, 1024).privacy).toBe('checkVisibility')
    const { checks, privacy, payload } = prepareMessage({ ...message, cc: [second], bcc: [second] }, 1024)
    expect(privacy).toBe('checkDuplicate')
    expect(payload).toMatchObject({ to: first.address, cc: second.address, bcc: second.address })
    for (const locale of ['en', 'ar'] as const) {
      const copy = checks.map(check => translate(locale, `xmailMail.${check.error ?? check.label}`))
      copy.push(translate(locale, `xmailMail.${privacy!}`), translate(locale, 'xmailMail.receiptExplanation'))
      expect(copy.every(label => label.length > 0 && !label.includes('@'))).toBe(true)
    }
  })
})
