import { Save } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Button } from '../../components/Button.tsx'
import { Form } from '../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../components/Card.tsx'
import { Columns } from '../../components/Columns.tsx'
import { Field } from '../../components/Field.tsx'
import { Input } from '../../components/Input.tsx'
import { Switch } from '../../components/Switch.tsx'
import { useToast } from '../../components/Toast.tsx'
import { ApiError, apiPut } from '../../lib/api-client.ts'
import { useI18n } from '../../lib/i18n.tsx'
import { ruleTitle } from './labels.ts'
import type { AlertingScope, AlertPolicy, RuleSpec } from './types.ts'

const HH_MM = /^([01]\d|2[0-3]):[0-5]\d$/

/** Quiet hours, escalation and muted rules: what this owner wants sent, and when. */
export function QuietHoursTab({ base, scope, policy, catalog, onChanged }: {
  readonly base: string
  readonly scope: AlertingScope
  readonly policy: AlertPolicy
  readonly catalog: readonly RuleSpec[]
  readonly onChanged: () => void
}) {
  const { t } = useI18n()
  const { pushToast } = useToast()
  const [quietOn, setQuietOn] = useState(policy.quiet !== null)
  const [start, setStart] = useState(policy.quiet?.start ?? '22:00')
  const [end, setEnd] = useState(policy.quiet?.end ?? '07:00')
  const [allowCritical, setAllowCritical] = useState(policy.quiet?.allowCritical ?? true)
  const [escalate, setEscalate] = useState(policy.escalateAfterMinutes === null ? '' : String(policy.escalateAfterMinutes))
  const [muted, setMuted] = useState<readonly string[]>(policy.muted)
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    setQuietOn(policy.quiet !== null)
    setStart(policy.quiet?.start ?? '22:00')
    setEnd(policy.quiet?.end ?? '07:00')
    setAllowCritical(policy.quiet?.allowCritical ?? true)
    setEscalate(policy.escalateAfterMinutes === null ? '' : String(policy.escalateAfterMinutes))
    setMuted(policy.muted)
  }, [policy])

  const timeError = quietOn && (!HH_MM.test(start) || !HH_MM.test(end) || start === end)
    ? t('alerting.quiet.timeError') : null
  const minutes = Number(escalate)
  const escalateError = escalate.trim() !== '' && (!Number.isInteger(minutes) || minutes < 5 || minutes > 1440)
    ? t('alerting.quiet.escalateError') : null

  const save = async () => {
    setSaving(true)
    try {
      await apiPut(`${base}/policy`, {
        quiet: quietOn ? { start, end, allowCritical } : null,
        escalateAfterMinutes: escalate.trim() === '' ? null : minutes,
        muted,
      })
      pushToast({ tone: 'ok', title: t('alerting.quiet.saved') })
      onChanged()
    } catch (err) {
      pushToast({
        tone: err instanceof ApiError && err.unknownOutcome ? 'warn' : 'bad',
        title: t('alerting.quiet.saveFailed'),
        description: err instanceof ApiError ? err.message : t('states.errorDefaultBody'),
      })
    } finally {
      setSaving(false)
    }
  }

  const mutable = catalog.filter(r => scope === 'server' || r.accounts)

  return (
    <Form className="flex flex-col gap-6" onSubmit={e => { e.preventDefault(); void save() }}>
      <Columns>
        <Card>
          <CardHeader title={t('alerting.quiet.title')} subtitle={t('alerting.quiet.subtitle')} />
          <CardBody className="flex flex-col gap-4">
            {/* The switch brings 12px of its own above and below its words. */}
            <div className="flex flex-col gap-2">
              <Switch checked={quietOn} onCheckedChange={setQuietOn} label={t('alerting.quiet.enabled')} />
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <Field label={t('alerting.quiet.start')} hint={t('alerting.quiet.utc')} error={timeError}>
                  {({ id, describedBy, invalid }) => (
                    <Input id={id} aria-describedby={describedBy} aria-invalid={invalid} technicalLtr inputMode="numeric"
                      placeholder="22:00" disabled={!quietOn} value={start} onChange={e => setStart(e.target.value)} />
                  )}
                </Field>
                <Field label={t('alerting.quiet.end')} hint={t('alerting.quiet.utc')}>
                  {({ id, describedBy }) => (
                    <Input id={id} aria-describedby={describedBy} technicalLtr inputMode="numeric"
                      placeholder="07:00" disabled={!quietOn} value={end} onChange={e => setEnd(e.target.value)} />
                  )}
                </Field>
              </div>
            </div>
            <Switch checked={allowCritical} disabled={!quietOn} onCheckedChange={setAllowCritical}
              label={t('alerting.quiet.allowCritical')} description={t('alerting.quiet.allowCriticalHelp')} />
          </CardBody>
        </Card>
        <Card>
          <CardHeader title={t('alerting.quiet.escalationTitle')} subtitle={t('alerting.quiet.escalationSubtitle')} />
          <CardBody className="flex flex-col gap-4">
            <Field label={t('alerting.quiet.escalateAfter')} hint={t('alerting.quiet.escalateHint')} error={escalateError}>
              {({ id, describedBy, invalid }) => (
                <Input id={id} aria-describedby={describedBy} aria-invalid={invalid} technicalLtr inputMode="numeric"
                  className="w-32" value={escalate} onChange={e => setEscalate(e.target.value)} />
              )}
            </Field>
          </CardBody>
        </Card>
      </Columns>
      <Card>
        <CardHeader title={t('alerting.quiet.mutedTitle')} subtitle={t('alerting.quiet.mutedSubtitle')} />
        <CardBody>
          <ul className="grid grid-cols-1 gap-x-12 gap-y-4 md:grid-cols-2 xl:grid-cols-3">
            {mutable.map(r => (
              <li key={r.id}>
                <Switch checked={muted.includes(r.id)} label={ruleTitle(t, r.id)}
                  description={t(`alerting.category.${r.category}`)}
                  onCheckedChange={on => setMuted(m => on ? [...m, r.id] : m.filter(x => x !== r.id))} />
              </li>
            ))}
          </ul>
        </CardBody>
      </Card>
      <div className="flex justify-end">
        <Button type="submit" variant="primary" leadingIcon={<Save className="size-4" aria-hidden="true" />}
          loading={saving} disabled={timeError !== null || escalateError !== null}>
          {t('alerting.quiet.save')}
        </Button>
      </div>
    </Form>
  )
}
