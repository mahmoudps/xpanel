import { AlertTriangle, RefreshCw } from 'lucide-react'
import { useId } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import type { LiveForm } from '../lib/live-resource.ts'
import { Button } from './Button.tsx'

export interface LiveFormNoticeProps {
  readonly form: Pick<LiveForm<unknown>, 'changedUnderneath' | 'discard'>
  readonly className?: string
}

/** Tells the user the saved values changed on the server while they were editing. */
export function LiveFormNotice({ form, className = '' }: LiveFormNoticeProps) {
  const { t } = useI18n()
  const message = useId()
  if (!form.changedUnderneath) return null
  return (
    <div className={`rounded-card border bg-warn-soft border-warn-line p-4 flex flex-wrap items-center gap-4 wrap-anywhere ${className}`.trim()}>
      <p id={message} role="status" className="flex grow basis-64 min-w-0 items-start gap-2 text-pretty text-[14px] leading-(--ds-lh-14) text-text">
        <AlertTriangle className="size-5 shrink-0 text-warn" aria-hidden="true" />
        {t('live.changedUnderneath')}
      </p>
      <Button variant="secondary" size="sm" className="max-w-full" aria-describedby={message}
        leadingIcon={<RefreshCw className="size-4" />} onClick={form.discard}>
        {t('live.loadLatest')}
      </Button>
    </div>
  )
}
