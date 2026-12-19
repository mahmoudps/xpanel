import { useState } from 'react'
import { toAsciiDigits } from '../lib/formatters.ts'
import { useI18n } from '../lib/i18n.tsx'
import { Bdi } from './Bdi.tsx'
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

const CRON_FIELDS = ['minute', 'hour', 'dayOfMonth', 'month', 'dayOfWeek'] as const

function normalizeCron(expr: string) {
  return toAsciiDigits(expr).trim().replace(/\s+/g, ' ')
}

export function describeCronExpression(expr: string, locale: 'en' | 'ar'): string {
  const clean = normalizeCron(expr)
  const parts = clean.split(' ')
  if (parts.length !== CRON_FIELDS.length) return clean || '—'
  if (clean === '* * * * *') return locale === 'ar' ? 'كل دقيقة' : 'Every minute'
  if (clean === '0 * * * *') return locale === 'ar' ? 'عند الدقيقة 0 من كل ساعة' : 'At minute 0 of every hour'
  if (clean === '0 0 * * *') return locale === 'ar' ? 'يوميًا عند 00:00' : 'Daily at 00:00'
  if (clean === '0 0 * * 0') return locale === 'ar' ? 'أسبوعيًا يوم الأحد عند 00:00' : 'Weekly on Sunday at 00:00'
  if (clean === '0 0 1 * *') return locale === 'ar' ? 'شهريًا في اليوم 1 عند 00:00' : 'Monthly on day 1 at 00:00'

  const [min, hour, dom, month, dow] = parts
  if (locale === 'ar') {
    return `دقيقة: ${min}، ساعة: ${hour}، يوم: ${dom}، شهر: ${month}، يوم الأسبوع: ${dow}`
  }
  return `Minute ${min}, hour ${hour}, day ${dom}, month ${month}, weekday ${dow}`
}

export function CronBuilder({ value, onChange, disabled = false }: CronBuilderProps) {
  const { locale, t } = useI18n()
  const clean = normalizeCron(value)
  const parts = clean.split(' ')
  const complete = parts.length === CRON_FIELDS.length
  // Preserve a cleared visual field during editing. An empty minute must never become "*".
  const visualParts = complete ? parts : toAsciiDigits(value).split(' ')
  const [rawMode, setRawMode] = useState(() => !complete)
  const editingRaw = rawMode || visualParts.length !== CRON_FIELDS.length
  const matchedPreset = PRESETS.find(p => p.expr === clean)?.id ?? 'custom'

  const updatePart = (index: number, nextPart: string) => {
    const next = [...visualParts]
    next[index] = toAsciiDigits(nextPart.trim())
    onChange(next.join(' '))
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-end gap-4">
        <div className="min-w-0 grow basis-48">
          <Field label={t('cron.presetLabel')}>
            {({ id }) => (
              <Select
                id={id}
                value={matchedPreset}
                disabled={disabled}
                onValueChange={(nextId) => {
                  const found = PRESETS.find(p => p.id === nextId)
                  if (found) onChange(found.expr)
                  else if (nextId === 'custom') setRawMode(true)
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
          onClick={() => setRawMode(!editingRaw)}
          disabled={disabled || (editingRaw && !complete)}
        >
          {editingRaw ? t('cron.visualToggle') : t('cron.rawToggle')}
        </Button>
      </div>

      {editingRaw ? (
        <Field label={t('cron.expressionLabel')} error={complete ? null : t('cron.fieldCount')}>
          {({ id, describedBy, invalid }) => (
            <Input
              id={id}
              value={toAsciiDigits(value)}
              aria-describedby={describedBy}
              aria-invalid={invalid || undefined}
              onChange={event => {
                setRawMode(true)
                onChange(toAsciiDigits(event.target.value))
              }}
              disabled={disabled}
              technicalLtr
            />
          )}
        </Field>
      ) : (
        <div className="grid grid-cols-2 sm:grid-cols-5 gap-4">
          {CRON_FIELDS.map((name, index) => (
            <Field key={name} label={t(`cron.${name}`)} error={visualParts[index] ? null : t('common.required')}>
              {({ id, describedBy, invalid }) => (
                <Input
                  id={id}
                  value={visualParts[index]}
                  aria-invalid={invalid || undefined}
                  aria-describedby={describedBy}
                  onChange={event => updatePart(index, event.target.value)}
                  disabled={disabled}
                  technicalLtr
                />
              )}
            </Field>
          ))}
        </div>
      )}

      {complete && (
        <div className="rounded-control bg-subtle border border-line px-3 py-2 text-[13px] leading-(--ds-lh-13) text-text-2 flex flex-wrap items-center gap-x-4 gap-y-2 wrap-anywhere">
          <span>
            <strong className="font-semibold text-text">{t('cron.summaryPrefix')} </strong>
            {describeCronExpression(clean, locale)}
          </span>
          <Bdi className="font-mono text-[13px] text-text">{clean}</Bdi>
        </div>
      )}
    </div>
  )
}
