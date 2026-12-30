import { useCallback, useState } from 'react'
import { useToast } from '../../../../components/index.ts'
import { describeApiError, useSecurityText } from '../i18n.ts'
import '../messages.ts'
import type { Change } from './firewall.ts'

/** Runs one change at a time, reads the page again after it and says how it went. */
export function useChange(reload: () => Promise<unknown>): { readonly saving: boolean; readonly change: Change } {
  const { locale, t } = useSecurityText()
  const { pushToast } = useToast()
  const [saving, setSaving] = useState(false)
  const change = useCallback<Change>(async (send, done) => {
    setSaving(true)
    try {
      await send()
      await reload()
      pushToast(done ? { tone: 'ok', title: done } : { tone: 'warn', title: t('xwhmSecurity.protection.confirmToKeep') })
      return true
    } catch (err) {
      await reload()
      pushToast({ tone: 'bad', title: t('xwhmSecurity.protection.changeRefused'), description: describeApiError(err, locale).message })
      return false
    } finally {
      setSaving(false)
    }
  }, [reload, pushToast, t, locale])
  return { saving, change }
}
