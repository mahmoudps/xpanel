import { ApiError } from '../lib/api-client.ts'
import { loadNamespace } from '../lib/i18n.tsx'

// The words of the panels a mailbox has both in xPanel and in xMail (lib/locales/mailboxTools).
await loadNamespace('mailboxTools')

export function messageOf(err: unknown, fallback: string): string {
  return err instanceof ApiError || err instanceof Error ? err.message : fallback
}
