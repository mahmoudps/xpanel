import { Save } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { ConfirmDialog } from '../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../components/DataTable.tsx'
import { ErrorState } from '../../components/ErrorState.tsx'
import { Input } from '../../components/Input.tsx'
import { Select } from '../../components/Select.tsx'
import { StatusBadge } from '../../components/StatusBadge.tsx'
import { Switch } from '../../components/Switch.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiPut } from '../../lib/api-client.ts'
import { formatDateTime } from '../../lib/formatters.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { ruleDescription, ruleTitle, severityTone, unitLabel } from './labels.ts'
import { SEVERITIES, type AlertRule, type AlertSeverity, type RuleSpec, type RulesView } from './types.ts'

interface Row {
  readonly spec: RuleSpec
  readonly rule: AlertRule | null
}

/** Root edits every rule; a reseller or owner reads the ones that reach it. */
export function RulesTab({ base, view, onChanged }: {
  readonly base: string
  readonly view: RulesView
  readonly onChanged: () => void
}) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [draft, setDraft] = useState<readonly AlertRule[]>(view.rules)
  const [thresholds, setThresholds] = useState<Record<string, string>>({})
  const [saving, setSaving] = useState(false)
  const [confirmOff, setConfirmOff] = useState<readonly string[] | null>(null)

  useEffect(() => {
    setDraft(view.rules)
    setThresholds(Object.fromEntries(view.rules.map(r => [r.id, r.threshold === null ? '' : String(r.threshold)])))
  }, [view.rules])

  const rows = useMemo<Row[]>(() => view.catalog.map(spec => ({
    spec,
    rule: draft.find(r => r.id === spec.id) ?? null,
  })), [draft, view.catalog])

  const change = (id: string, next: Partial<AlertRule>) =>
    setDraft(list => list.map(r => (r.id === id ? { ...r, ...next } : r)))

  const invalid = (spec: RuleSpec): string | null => {
    if (!spec.bound) return null
    const raw = thresholds[spec.id] ?? ''
    const n = Number(raw)
    if (raw.trim() === '' || !Number.isFinite(n) || n < spec.bound.min || n > spec.bound.max
      || (spec.bound.decimals === 0 && !Number.isInteger(n))) {
      return t('alerting.rules.thresholdRange', { min: spec.bound.min, max: spec.bound.max })
    }
    return null
  }
  const hasErrors = view.catalog.some(s => draft.some(r => r.id === s.id) && invalid(s) !== null)
  const dirty = JSON.stringify(withThresholds(draft, thresholds, view.catalog))
    !== JSON.stringify(withThresholds(view.rules, {}, view.catalog))

  const save = async () => {
    setSaving(true)
    try {
      await apiPut(`${base}/rules`, { rules: withThresholds(draft, thresholds, view.catalog) })
      pushToast({ tone: 'ok', title: t('alerting.rules.saved') })
      onChanged()
    } catch (err) {
      pushToast({
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
        title: t('alerting.rules.saveFailed'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
      })
    } finally {
      setSaving(false)
    }
  }

  // Turning off a security rule is the one step here that asks first.
  const requestSave = () => {
    const off = view.rules
      .filter(r => r.enabled && draft.find(d => d.id === r.id)?.enabled === false)
      .filter(r => view.catalog.find(s => s.id === r.id)?.category === 'security')
      .map(r => ruleTitle(t, r.id))
    if (off.length > 0) setConfirmOff(off)
    else void save()
  }

  const severityOptions = (spec: RuleSpec) => [
    { value: '', label: spec.severity
      ? t('alerting.rules.severityDefault', { severity: t(`alerting.severity.${spec.severity}`) })
      : t('alerting.rules.severityFromCheck') },
    ...SEVERITIES.map(s => ({ value: s, label: t(`alerting.severity.${s}`) })),
  ]

  const columns: DataTableColumn<Row>[] = [
    {
      id: 'rule',
      header: t('alerting.rules.colRule'),
      mobileRole: 'primary',
      cell: ({ spec }) => (
        <div className="flex min-w-0 flex-col gap-1">
          <span className="font-medium text-text">{ruleTitle(t, spec.id)}</span>
          <span className="text-sm text-muted">{ruleDescription(t, spec.id)}</span>
        </div>
      ),
    },
    {
      id: 'category',
      header: t('alerting.rules.colCategory'),
      mobileRole: 'secondary',
      cell: ({ spec }) => <StatusBadge tone={spec.category === 'security' ? 'info' : 'neutral'} label={t(`alerting.category.${spec.category}`)} />,
    },
    {
      id: 'severity',
      header: t('alerting.rules.colSeverity'),
      cell: ({ spec, rule }) => {
        const own = rule?.severity ?? null
        if (!view.editable || !rule) {
          const shown: AlertSeverity | null = own ?? spec.severity
          return shown ? <StatusBadge tone={severityTone[shown]} label={t(`alerting.severity.${shown}`)} />
            : <span className="text-sm text-muted">{t('alerting.rules.severityFromCheck')}</span>
        }
        return (
          <Select value={own ?? ''} options={severityOptions(spec)}
            ariaLabel={t('alerting.rules.severityFor', { rule: ruleTitle(t, spec.id) })}
            onValueChange={v => change(spec.id, { severity: v === '' ? null : v as AlertSeverity })} />
        )
      },
    },
    {
      id: 'threshold',
      header: t('alerting.rules.colThreshold'),
      className: 'max-sm:col-span-full',
      cell: ({ spec, rule }) => {
        if (!spec.bound) {
          return spec.windowMinutes
            ? <span className="text-sm text-muted">{t('alerting.rules.window', { minutes: spec.windowMinutes })}</span>
            : <span className="text-sm text-muted">—</span>
        }
        const unit = unitLabel(t, spec.bound.unit)
        const direction = t(spec.bound.direction === 'above' ? 'alerting.rules.above' : 'alerting.rules.below')
        if (!view.editable || !rule) {
          return <span>{direction} <Bdi>{String(rule?.threshold ?? spec.bound.default)}</Bdi> {unit}</span>
        }
        const error = invalid(spec)
        return (
          <div className="flex flex-col gap-2">
            <div className="flex items-center gap-2">
              <span className="whitespace-nowrap text-sm text-muted">{direction}</span>
              <Input
                className="w-24"
                inputMode="decimal"
                technicalLtr
                value={thresholds[spec.id] ?? ''}
                aria-label={t('alerting.rules.thresholdFor', { rule: ruleTitle(t, spec.id), unit })}
                aria-invalid={error !== null}
                onChange={e => setThresholds(s => ({ ...s, [spec.id]: e.target.value }))}
              />
              <span className="whitespace-nowrap text-sm text-muted">{unit}</span>
            </div>
            {error ? <span className="text-sm text-bad" role="alert">{error}</span> : null}
          </div>
        )
      },
    },
    {
      id: 'enabled',
      header: t('alerting.rules.colEnabled'),
      align: 'end',
      mobileRole: 'metric',
      cell: ({ spec, rule }) => {
        if (spec.switch === 'ssh-login-alarm') {
          return (
            <div className="flex flex-col items-end gap-1">
              <StatusBadge tone={view.sshLoginAlarm ? 'ok' : 'neutral'} label={t(view.sshLoginAlarm ? 'alerting.rules.on' : 'alerting.rules.off')} />
              {view.editable ? <Link className="text-sm text-accent underline underline-offset-2" to="/whm/security/ssh">{t('alerting.rules.sshSwitch')}</Link> : null}
            </div>
          )
        }
        if (!view.editable || !rule) {
          const on = rule?.enabled ?? true
          return <StatusBadge tone={on ? 'ok' : 'neutral'} label={t(on ? 'alerting.rules.on' : 'alerting.rules.off')} />
        }
        return (
          <Switch checked={rule.enabled} onCheckedChange={v => change(spec.id, { enabled: v })} labelHidden
            label={t('alerting.rules.enabledFor', { rule: ruleTitle(t, spec.id) })} className="justify-end" />
        )
      },
    },
  ]

  return (
    <div className="flex flex-col gap-6">
      {view.state === 'invalid' ? (
        <ErrorState tone="warn" title={t('alerting.rules.invalidTitle')} message={t('alerting.rules.invalidBody')} />
      ) : null}
      <DataTable
        rows={rows}
        columns={columns}
        getRowId={r => r.spec.id}
        getRowLabel={r => ruleTitle(t, r.spec.id)}
        pageSize={50}
        toolbarExtra={(
          <>
            <p className="text-sm text-muted">
              {view.editable
                ? view.updatedAt
                  ? t('alerting.rules.updated', { at: formatDateTime(view.updatedAt, locale), by: view.updatedBy ?? '—' })
                  : t('alerting.rules.defaults')
                : t('alerting.rules.readOnly')}
            </p>
            {view.editable ? (
              <Button size="sm" variant="primary" leadingIcon={<Save className="size-4" aria-hidden="true" />}
                loading={saving} disabled={!dirty || hasErrors} onClick={requestSave}>
                {t('alerting.rules.save')}
              </Button>
            ) : null}
          </>
        )}
        scrollRegionLabel={t('alerting.tabs.rules')}
        emptyTitle={t('alerting.rules.emptyTitle')}
      />
      <ConfirmDialog
        reversible
        open={confirmOff !== null}
        onOpenChange={open => { if (!open) setConfirmOff(null) }}
        title={t('alerting.rules.offTitle')}
        description={t('alerting.rules.offBody')}
        targetLabel={confirmOff?.join(', ') ?? ''}
        confirmLabel={t('alerting.rules.offConfirm')}
        destructive
        onConfirm={async () => { setConfirmOff(null); await save() }}
      />
    </div>
  )
}

/** The draft with each threshold as a number, in the catalog's order. */
function withThresholds(draft: readonly AlertRule[], raw: Record<string, string>, catalog: readonly RuleSpec[]): AlertRule[] {
  return draft.map(r => {
    const spec = catalog.find(s => s.id === r.id)
    const threshold = spec?.bound ? Number(raw[r.id] ?? r.threshold) : r.threshold
    const next: AlertRule = { id: r.id, enabled: r.enabled, threshold: Number.isFinite(threshold) ? threshold : r.threshold }
    return r.severity ? { ...next, severity: r.severity } : next
  })
}
