import { RefreshCw } from 'lucide-react'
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
  if (!form.changedUnderneath) return null
  return (
    <div
      role="status"
      className={`rounded-card border bg-warn-soft border-warn-line px-4 py-2 flex flex-wrap items-center justify-between gap-4 ${className}`.trim()}
    >
      <p className="text-[13px] leading-[20px] text-text min-w-0">{t('live.changedUnderneath')}</p>
      <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={form.discard}>
        {t('live.loadLatest')}
      </Button>
    </div>
  )
}
