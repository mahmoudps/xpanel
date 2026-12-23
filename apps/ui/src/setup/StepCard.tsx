import { ChevronLeft, ChevronRight, type LucideIcon } from 'lucide-react'
import type { ReactNode } from 'react'
import { Button } from '../components/Button.tsx'
import { Card, CardFooter } from '../components/Card.tsx'
import { useI18n } from '../lib/i18n.tsx'

/** One step: what it asks, its fields, and Back and Next in the same place on every step. */
export function StepCard({ icon: Icon, title, text, children, onBack, onNext, nextLabel, nextIcon, busy = false, aside }: {
  readonly icon: LucideIcon
  readonly title: string
  readonly text: string
  readonly children: ReactNode
  readonly onBack?: () => void
  readonly onNext?: () => void
  readonly nextLabel?: string
  readonly nextIcon?: ReactNode
  readonly busy?: boolean
  /** A second, optional way on, beside Next. */
  readonly aside?: ReactNode
}) {
  const { t } = useI18n()
  return (
    <Card>
      <div className="flex items-start gap-4">
        <span className="inline-flex size-12 shrink-0 items-center justify-center rounded-card bg-accent-soft text-accent"><Icon className="size-6" aria-hidden="true" /></span>
        <div className="min-w-0">
          <h2 className="text-[20px] leading-(--ds-lh-20) font-semibold text-balance">{title}</h2>
          <p className="mt-1 text-[14px] leading-(--ds-lh-14) text-pretty text-text-2">{text}</p>
        </div>
      </div>
      <div className="mt-6">{children}</div>
      <CardFooter>
        {onBack && <Button className="me-auto" onClick={onBack} disabled={busy} leadingIcon={<ChevronLeft className="size-4 rtl:-scale-x-100" />}>{t('common.back')}</Button>}
        {aside}
        {onNext && (
          <Button variant="primary" onClick={onNext} loading={busy} leadingIcon={nextIcon} trailingIcon={nextIcon ? undefined : <ChevronRight className="size-4 rtl:-scale-x-100" />}>
            {nextLabel ?? t('common.next')}
          </Button>
        )}
      </CardFooter>
    </Card>
  )
}
