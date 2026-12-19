import { Bdi } from '../../../components/Bdi.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import { mailText } from './i18n-mail.ts'
import type { FolderListResponse, MailMessageSummary } from './types.ts'

// Deduplicate refreshes within this view. Never put message identifiers in browser storage.
export function newDisplayReports(response: FolderListResponse, seen: Set<string>): number {
  if (response.folder !== 'INBOX' || !response.mailbox || !Array.isArray(response.messages)) return 0
  let count = 0
  for (const message of response.messages) {
    if (!message.unread || !message.receiptCandidate || !message.readReceipt?.recipient ||
        !message.readReceipt.originalMessageId || !message.uidValidityObserved || !message.uidValidity) continue
    const key = JSON.stringify([response.mailbox, message.uidValidity, message.uid])
    if (seen.has(key)) continue
    seen.add(key)
    count++
    if (seen.size > 128) seen.delete(seen.values().next().value!)
  }
  return count
}

export function ReceiptNotice({ message, folder, locale }: {
  readonly message: MailMessageSummary
  readonly folder: string
  readonly locale: LocaleCode
}) {
  const report = message.readReceipt
  if (!report && !message.readReceiptRequested && !message.receiptCandidate) return null
  return (
    <section
      id="mail-receipt-notice"
      role="status"
      className="mx-4 sm:mx-6 mt-4 rounded-card border border-info-line bg-info-soft p-4 text-[13px] leading-[20px] text-text space-y-2"
    >
      {report ? (
        <>
          <p className="font-semibold">
            {mailText(locale, 'reportedDisplay')} <Bdi className="break-all">{report.recipient}</Bdi>
          </p>
          <p>
            {mailText(locale, report.matchesSent === true ? 'receiptMatched' : report.matchesSent === false
              ? 'receiptNotMatched' : 'receiptUnverified')}
            {' · '}<Bdi className="font-mono break-all">{report.originalMessageId}</Bdi>
          </p>
          <p>{mailText(locale, 'receiptLimits')}</p>
        </>
      ) : (
        <p>{mailText(locale, message.receiptCandidate ? 'receiptUnsupported' : folder === 'Sent'
          ? 'receiptSent' : folder === 'Drafts' ? 'receiptDraft' : 'receiptIncoming')}</p>
      )}
    </section>
  )
}
