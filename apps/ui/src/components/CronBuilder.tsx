import { useMemo, useState } from 'react'
import { useI18n } from '../lib/i18n.tsx'
import { Button } from './Button.tsx'
import { Field } from './Field.tsx'
import { Input } from './Input.tsx'
import { Select } from './Select.tsx'

export interface CronBuilderProps {
  readonly value: string
  readonly onChange: (expression: string) => void
  readonly disabled?: boolean
}

const PRESETS = [
  { id: 'everyMinute', expr: '* * * * *' },
  { id: 'hourly', expr: '0 * * * *' },
  { id: 'dailyMidnight', expr: '0 0 * * *' },
  { id: 'weeklySunday', expr: '0 0 * * 0' },
  { id: 'monthlyFirst', expr: '0 0 1 * *' },
] as const

function parseParts(expr: string): [string, string, string, string, string] {
  const parts = expr.trim().split(/\s+/)
  return [
    parts[0] ?? '*',
    parts[1] ?? '*',
    parts[2] ?? '*',
    parts[3] ?? '*',
    parts[4] ?? '*',
  ]
}

export function describeCronExpression(expr: string, locale: 'en' | 'ar'): string {
  const clean = expr.trim()
  if (clean === '* * * * *') return locale === 'ar' ? 'كل دقيقة' : 'Every minute'
  if (clean === '0 * * * *') return locale === 'ar' ? 'عند الدقيقة 0 من كل ساعة' : 'At minute 0 of every hour'
  if (clean === '0 0 * * *') return locale === 'ar' ? 'يوميًا عند 00:00' : 'Daily at 00:00'
  if (clean === '0 0 * * 0') return locale === 'ar' ? 'أسبوعيًا يوم الأحد عند 00:00' : 'Weekly on Sunday at 00:00'
  if (clean === '0 0 1 * *') return locale === 'ar' ? 'شهريًا في اليوم 1 عند 00:00' : 'Monthly on day 1 at 00:00'

  const [min, hour, dom, month, dow] = parseParts(clean)
  if (locale === 'ar') {
    return `دقيقة: ${min}، ساعة: ${hour}، يوم: ${dom}، شهر: ${month}، أسبوع: ${dow}`
  }
  return `Minute ${min}, hour ${hour}, day ${dom}, month ${month}, weekday ${dow}`
}

export function CronBuilder({ value, onChange, disabled = false }: CronBuilderProps) {
  const { locale, t } = useI18n()
  const [rawMode, setRawMode] = useState(false)

  const [minute, hour, dayOfMonth, month, dayOfWeek] = useMemo(() => parseParts(value), [value])
  const matchedPreset = PRESETS.find(p => p.expr === value.trim())?.id ?? 'custom'

  const updatePart = (index: 0 | 1 | 2 | 3 | 4, nextPart: string) => {
    const parts = parseParts(value)
    parts[index] = nextPart.trim() || '*'
    onChange(parts.join(' '))
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-end justify-between gap-4">
        <div className="min-w-[220px] flex-1">
          <Field label={t('cron.presetLabel')}>
            {({ id }) => (
              <Select
                id={id}
                value={matchedPreset}
                disabled={disabled}
                onValueChange={(nextId) => {
                  const found = PRESETS.find(p => p.id === nextId)
                  if (found) onChange(found.expr)
                }}
                options={[
                  ...PRESETS.map(p => ({ value: p.id, label: t(`cron.${p.id}`) })),
                  { value: 'custom', label: t('cron.custom') },
                ]}
              />
            )}
          </Field>
        </div>
        <Button
          variant="ghost"
          size="sm"
          onClick={() => setRawMode(prev => !prev)}
          disabled={disabled}
        >
          {rawMode ? t('cron.visualToggle') : t('cron.rawToggle')}
        </Button>
      </div>

      {rawMode ? (
        <Field label={t('cron.expressionLabel')}>
          {({ id }) => (
            <Input
              id={id}
              value={value}
              onChange={(e) => onChange(e.target.value)}
              disabled={disabled}
              technicalLtr
            />
          )}
        </Field>
      ) : (
        <div className="grid grid-cols-2 sm:grid-cols-5 gap-3">
          <Field label={t('cron.minute')}>
            {({ id }) => (
              <Input id={id} value={minute} onChange={(e) => updatePart(0, e.target.value)} disabled={disabled} technicalLtr />
            )}
          </Field>
          <Field label={t('cron.hour')}>
            {({ id }) => (
              <Input id={id} value={hour} onChange={(e) => updatePart(1, e.target.value)} disabled={disabled} technicalLtr />
            )}
          </Field>
          <Field label={t('cron.dayOfMonth')}>
            {({ id }) => (
              <Input id={id} value={dayOfMonth} onChange={(e) => updatePart(2, e.target.value)} disabled={disabled} technicalLtr />
            )}
          </Field>
          <Field label={t('cron.month')}>
            {({ id }) => (
              <Input id={id} value={month} onChange={(e) => updatePart(3, e.target.value)} disabled={disabled} technicalLtr />
            )}
          </Field>
          <Field label={t('cron.dayOfWeek')}>
            {({ id }) => (
              <Input id={id} value={dayOfWeek} onChange={(e) => updatePart(4, e.target.value)} disabled={disabled} technicalLtr />
            )}
          </Field>
        </div>
      )}

      <div className="rounded-control bg-subtle border border-line px-3 py-2 text-[13px] leading-[20px] text-text-2 flex flex-wrap items-center justify-between gap-2">
        <span>
          <strong className="font-semibold text-text">{t('cron.summaryPrefix')}:</strong>{' '}
          {describeCronExpression(value, locale)}
        </span>
        <code dir="ltr" className="font-mono text-[12px] text-muted">
          {value}
        </code>
      </div>
    </div>
  )
}
