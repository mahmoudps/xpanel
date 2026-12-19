import { describe, expect, it } from 'vitest'
import { newDisplayReports } from './ReceiptNotice.tsx'
import type { FolderListResponse, MailMessageSummary } from './types.ts'

const receipt: MailMessageSummary = {
  uid: 3, uidValidityObserved: true, uidValidity: 8, unread: true, receiptCandidate: true,
  readReceipt: { recipient: 'reader@example.test', originalMessageId: 'original@example.test' },
  from: 'sender@example.test', to: 'box@example.test', subject: '', receivedAt: '', sizeBytes: 348,
}
const inbox: FolderListResponse = {
  mailbox: receipt.to, folder: 'INBOX', complete: true, capabilities: { move: true }, messages: [receipt],
}

describe('display report notifications', () => {
  it('only counts unread parsed reports with an observed mailbox identity', () => {
    const seen = new Set<string>()
    for (const change of [
      { unread: false }, { readReceipt: null }, { receiptCandidate: false }, { uidValidityObserved: false },
    ]) {
      expect(newDisplayReports({ ...inbox, messages: [{ ...receipt, ...change }] }, seen)).toBe(0)
    }
    expect(newDisplayReports({ ...inbox, folder: 'Sent' }, seen)).toBe(0)
    expect(seen.size).toBe(0)
  })

  it('groups new arrivals and deduplicates refreshes within the same mailbox and UID generation', () => {
    const seen = new Set<string>()
    expect(newDisplayReports({ ...inbox, messages: [receipt, { ...receipt, uid: 5 }] }, seen)).toBe(2)
    expect(newDisplayReports(inbox, seen)).toBe(0)
    expect(newDisplayReports({ ...inbox, messages: [{ ...receipt, uidValidity: 9 }] }, seen)).toBe(1)
    expect(newDisplayReports({ ...inbox, mailbox: 'other@example.test' }, seen)).toBe(1)
    for (let uid = 10; uid < 200; uid++) {
      newDisplayReports({ ...inbox, messages: [{ ...receipt, uid }] }, seen)
    }
    expect(seen.size).toBe(128)
  })
})
