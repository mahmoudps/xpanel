import { formatBytes, formatDateTime, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { translate } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import './messages.ts'

export const STANDARD_MAIL_FOLDERS = ['INBOX', 'Sent', 'Drafts', 'Junk', 'Trash', 'Archive'] as const

export function mailFolderLabel(folder: string, locale: LocaleCode): string {
  switch (folder.toLowerCase()) {
    case 'inbox':
      return translate(locale, 'xmailMail.folderInbox')
    case 'sent':
      return translate(locale, 'xmailMail.folderSent')
    case 'drafts':
      return translate(locale, 'xmailMail.folderDrafts')
    case 'junk':
      return translate(locale, 'xmailMail.folderJunk')
    case 'trash':
      return translate(locale, 'xmailMail.folderTrash')
    case 'archive':
      return translate(locale, 'xmailMail.folderArchive')
    default:
      return folder
  }
}

export function formatMailTimestamp(
  raw: string | null | undefined,
  locale: LocaleCode,
  timeZone?: string | null,
): string {
  if (!raw) return '—'
  const formatted = formatDateTime(raw, locale, timeZone)
  return formatted === '—' ? toAsciiDigits(raw) : formatted
}

export function formatMailBytes(bytes: number, locale: LocaleCode): string {
  return formatBytes(bytes, locale, 'iec', 1)
}

export function formatMailCount(count: number, locale: LocaleCode): string {
  return formatNumber(count, locale)
}
