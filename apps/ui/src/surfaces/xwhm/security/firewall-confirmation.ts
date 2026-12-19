import { useEffect, useState } from 'react'
import { apiPost } from '../../../lib/api-client.ts'
import { useSecurityText } from './i18n.ts'

export interface PendingChange {
  readonly kind: 'rules' | 'flood'
  readonly id: string
  readonly deadline: string
  readonly canConfirm: boolean
}

/** Keep a pending change visible even if the server omitted the session permission. */
export function hasPendingState(change: PendingChange | null | undefined): boolean {
  return change === null || Boolean(change && (change.kind === 'flood' || change.kind === 'rules')
    && typeof change.id === 'string' && change.id.trim()
    && typeof change.deadline === 'string' && Number.isFinite(Date.parse(change.deadline)))
}

function allowed(change: PendingChange, kind: PendingChange['kind']) {
  return change.kind === kind && change.canConfirm === true && Date.parse(change.deadline) > Date.now()
}

/** Check again at the time of the click, including when a browser suspended the deadline timer. */
export async function confirmChange(change: PendingChange, kind: PendingChange['kind']) {
  if (!hasPendingState(change) || !allowed(change, kind)) return false
  const result = await apiPost<{ confirmed: boolean; pending: unknown }>('/api/firewall/confirm', { id: change.id })
  return result?.confirmed === true && result.pending === null
}

export function useConfirmationWindow(change: PendingChange | null | undefined, kind: PendingChange['kind'], reload: () => Promise<void>) {
  const { text } = useSecurityText()
  const id = change?.id
  const deadline = Date.parse(change?.deadline ?? '')
  const [expiredId, setExpiredId] = useState<string>()

  useEffect(() => {
    if (!id || !Number.isFinite(deadline)) return
    // Keep checking for rollback even after a dropped response.
    const poll = window.setInterval(() => { void reload() }, 5000)
    const timer = window.setTimeout(() => {
      setExpiredId(id)
      void reload()
    }, Math.max(0, deadline - Date.now()))
    return () => {
      window.clearTimeout(timer)
      window.clearInterval(poll)
    }
  }, [id, deadline, reload])

  const expired = id === expiredId || deadline <= Date.now()
  const canConfirm = Boolean(change && !expired && allowed(change, kind))
  const notice = expired
    ? text('The confirmation window has closed. Check the current settings.', 'انتهت مهلة التأكيد. راجع الإعدادات الحالية.')
    : text('Only the xWHM session that applied this change can confirm it.', 'يمكن تأكيد التغيير من جلسة xWHM التي طبّقته فقط.')
  return { canConfirm, notice }
}
