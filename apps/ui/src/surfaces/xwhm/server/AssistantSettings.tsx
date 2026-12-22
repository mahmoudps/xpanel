import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { LiveForm } from '../../../lib/live-resource.ts'
import { changeProvider, changeScope, specialties, toggle, type AssistantDraft, type AssistantSnapshot } from './assistant.ts'
import { formatTimestamp } from './shared.tsx'
import './messages.ts'

interface SettingsProps {
  snapshot: AssistantSnapshot
  form: LiveForm<AssistantDraft>
  saving: boolean
  onSave: () => void
}

function Areas({ title, chosen, onChange }: { title: string; chosen: string[]; onChange: (areas: string[]) => void }) {
  const { t } = useI18n()
  return (
    <fieldset className="space-y-2">
      <legend className="font-medium">{title} <span aria-hidden="true" className="text-bad">*</span></legend>
      <div className="grid gap-x-4 sm:grid-cols-2 lg:grid-cols-3">
        {specialties.map(id => (
          <label key={id} className="flex items-center gap-2 min-h-[44px] cursor-pointer">
            <input type="checkbox" className="size-4" checked={chosen.includes(id)} onChange={() => onChange(toggle(chosen, id))} />
            {t(`xwhmServer.serverAssistant.area.${id}`)}
          </label>
        ))}
      </div>
      {chosen.length === 0 && <p role="alert" className="text-bad">{t('xwhmServer.serverAssistant.needArea')}</p>}
    </fieldset>
  )
}

function Access({ form, snapshot }: Pick<SettingsProps, 'form' | 'snapshot'>) {
  const { t } = useI18n()
  const draft = form.values
  return (
    <Card>
      <CardHeader title={t('xwhmServer.serverAssistant.access')} subtitle={t('xwhmServer.serverAssistant.accessHint')} />
      <CardBody className="space-y-6">
        <fieldset className="space-y-2">
          <legend className="font-medium">{t('xwhmServer.serverAssistant.scopes')} <Bdi>({draft.scopes.length})</Bdi></legend>
          <div className="grid gap-x-4 sm:grid-cols-2 lg:grid-cols-3 max-h-56 overflow-y-auto">
            {snapshot.scopes.map(scope => (
              <label key={scope} className="flex items-center gap-2 min-h-[44px] cursor-pointer">
                <input type="checkbox" className="size-4 shrink-0" checked={draft.scopes.includes(scope)}
                  onChange={() => form.setValues(changeScope(draft, scope, snapshot.allowList))} />
                <Bdi className="wrap-anywhere">{scope}</Bdi>
              </label>
            ))}
            {!snapshot.scopes.length && <p role="status">{t('xwhmServer.serverAssistant.noScopes')}</p>}
          </div>
        </fieldset>
        <fieldset className="space-y-2">
          <legend className="font-semibold">{t('xwhmServer.serverAssistant.allow')} <Bdi>({draft.allowList.length})</Bdi></legend>
          <p className="text-[13px] text-text-2">{t('xwhmServer.serverAssistant.allowHint')}</p>
          {snapshot.allowList.map(operation => (
            <label key={operation.id} className="flex items-start gap-2 min-h-[44px] py-2">
              <input type="checkbox" className="mt-1 shrink-0 size-4" checked={draft.allowList.includes(operation.id)}
                disabled={!draft.scopes.includes(operation.scope) && !draft.allowList.includes(operation.id)}
                onChange={() => form.set('allowList', toggle(draft.allowList, operation.id))} />
              <span className="space-y-1 wrap-anywhere">
                <Bdi className="block font-medium">{operation.id}</Bdi>
                <span className="block" dir="auto">{operation.summary}</span>
                <span className="block text-muted">{t('xwhmServer.serverAssistant.requiredScope')} <Bdi>{operation.scope}</Bdi></span>
              </span>
            </label>
          ))}
          {!snapshot.allowList.length && <p role="status">{t('xwhmServer.serverAssistant.noOps')}</p>}
        </fieldset>
      </CardBody>
    </Card>
  )
}

export function AssistantSettings({ snapshot, form, saving, onSave }: SettingsProps) {
  const { t, locale } = useI18n()
  const { values, set } = form
  const provider = snapshot.providers.find(item => item.id === values.provider)
  const model = provider?.models.find(item => item.id === values.model)
  const hasKey = snapshot.keyConfigured && values.provider === snapshot.settings.provider
  const numeric = (name: 'dailyUsd' | 'dailyTokens' | 'maxSteps' | 'maxOutputTokens' | 'everyHours' | 'reviewHours', min: number, max: number, step = 1) => (
    <Field required label={t(`xwhmServer.serverAssistant.${name}`)} hint={t('xwhmServer.serverAssistant.range', {
      min: formatNumber(min, locale), max: formatNumber(max, locale),
    })}>
      {({ id, describedBy }) => (
        <Input type="number" dir="ltr" id={id} aria-describedby={describedBy} required min={min} max={max} step={step}
          value={values[name]} onChange={event => set(name, event.target.value)} />
      )}
    </Field>
  )
  return (
    <Form className="space-y-6" onSubmit={event => {
      event.preventDefault()
      if (saving || form.changedUnderneath || !model) return
      if (!values.specialties.length || !values.scheduledAreas.length) {
        event.currentTarget.querySelector('[role="alert"]')?.closest('fieldset')?.querySelector('input')?.focus()
        return
      }
      onSave()
    }}>
      <LiveFormNotice form={form} />
      <fieldset disabled={saving} className="space-y-6 min-w-0">
        <Card>
          <CardHeader title={t('xwhmServer.serverAssistant.local.configure')} subtitle={t('xwhmServer.serverAssistant.local.privacy')} />
          <CardBody className="space-y-4">
            <div className="grid gap-4 md:grid-cols-2">
              <Switch checked={values.localSchedule} label={t('xwhmServer.serverAssistant.local.schedule')}
                onCheckedChange={value => set('localSchedule', value)} />
              {numeric('reviewHours', 1, 168)}
            </div>
            <Switch label={t('xwhmServer.serverAssistant.local.share')} description={t('xwhmServer.serverAssistant.local.sharing')}
              checked={values.shareReview} disabled={!values.enabled || !values.scopes.includes('server:read')}
              onCheckedChange={value => set('shareReview', value)} />
          </CardBody>
        </Card>
        <Card>
          <CardHeader title={t('xwhmServer.serverAssistant.connection')} subtitle={t('xwhmServer.serverAssistant.disclosure')} />
          <CardBody className="space-y-6">
            <Switch label={t('xwhmServer.serverAssistant.enable')} description={t('xwhmServer.serverAssistant.stopHint')}
              checked={values.enabled} onCheckedChange={value => form.setValues({ ...values, enabled: value, shareReview: value && values.shareReview })} />
            <div className="grid gap-4 md:grid-cols-2">
              <Field label={t('xwhmServer.serverAssistant.provider')} required>
                {({ id }) => <Select id={id} value={values.provider} options={snapshot.providers.map(item => ({
                  value: item.id, label: item.label, technical: true,
                }))} onValueChange={value => {
                  const next = snapshot.providers.find(item => item.id === value)
                  if (next && next.id !== values.provider) form.setValues(changeProvider(values, next))
                }} />}
              </Field>
              <Field label={t('xwhmServer.serverAssistant.model')} required hint={model && t('xwhmServer.serverAssistant.price', {
                input: formatNumber(model.inputPrice / 1_000_000, locale, { maximumFractionDigits: 6 }),
                output: formatNumber(model.outputPrice / 1_000_000, locale, { maximumFractionDigits: 6 }),
              })}>
                {({ id, describedBy }) => <Select id={id} ariaDescribedBy={describedBy} value={values.model}
                  options={(provider?.models ?? []).map(item => ({ value: item.id, label: item.label, technical: true }))}
                  onValueChange={value => set('model', value)} />}
              </Field>
              <Field label={t('xwhmServer.serverAssistant.key')} required={values.enabled && !hasKey}
                hint={hasKey ? t('xwhmServer.serverAssistant.keepKey') : t('xwhmServer.serverAssistant.newKey')}>
                {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} technicalLtr type="password"
                  required={values.enabled && !hasKey} autoComplete="new-password" spellCheck={false} minLength={16} maxLength={512}
                  pattern="[!-~]+" value={values.key} onChange={event => set('key', event.target.value)} />}
              </Field>
              <Field label={t('xwhmServer.serverAssistant.language')} required>
                {({ id }) => <Select id={id} value={values.language} options={['en', 'ar'].map(value => ({
                  value, label: t(`xwhmServer.serverAssistant.languages.${value}`),
                }))} onValueChange={value => set('language', value)} />}
              </Field>
            </div>
            <p className="text-[13px] text-text-2">{t('xwhmServer.serverAssistant.hermesHint')}</p>
            <Areas title={t('xwhmServer.serverAssistant.areas')} chosen={values.specialties} onChange={areas => set('specialties', areas)} />
          </CardBody>
        </Card>
        <Card>
          <CardHeader title={t('xwhmServer.serverAssistant.limits')} subtitle={t('xwhmServer.serverAssistant.reset')} />
          <CardBody className="grid gap-4 sm:grid-cols-2 lg:grid-cols-4">
            {numeric('dailyTokens', 10000, 100000000)}
            {numeric('dailyUsd', 0.01, 1000, 0.000001)}
            {numeric('maxSteps', 1, 60)}
            {numeric('maxOutputTokens', 1024, Math.min(model?.maxOutput ?? 64000, 64000))}
          </CardBody>
        </Card>
        <Access form={form} snapshot={snapshot} />
        <Card>
          <CardHeader title={t('xwhmServer.serverAssistant.schedule')} subtitle={t('xwhmServer.serverAssistant.scheduleHint')} />
          <CardBody className="space-y-6">
            <div className="grid gap-4 md:grid-cols-2">
              <div>
                <Switch checked={values.scheduled} label={t('xwhmServer.serverAssistant.autoCheck')}
                  onCheckedChange={value => set('scheduled', value)} />
                <p className="text-[13px] text-muted">{t('xwhmServer.serverAssistant.lastCheck')} <Bdi>{formatTimestamp(snapshot.settings.autorun.lastRunAt, locale)}</Bdi></p>
              </div>
              {numeric('everyHours', 1, 168)}
            </div>
            <Field label={t('xwhmServer.serverAssistant.autoTask')} hint={t('xwhmServer.serverAssistant.autoHint')}>
              {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} className="ds-input" rows={3}
                maxLength={2000} dir="auto" value={values.scheduledTask} onChange={event => set('scheduledTask', event.target.value)} />}
            </Field>
            <Areas title={t('xwhmServer.serverAssistant.autoAreas')} chosen={values.scheduledAreas} onChange={areas => set('scheduledAreas', areas)} />
          </CardBody>
        </Card>
      </fieldset>
      <div className="sticky bottom-0 flex flex-wrap items-center gap-4 bg-surface border-t border-line p-4">
        <Button type="submit" variant="primary" loading={saving} disabled={form.changedUnderneath || !model}>
          {saving ? t('common.saving') : t('common.save')}
        </Button>
        {form.dirty && <Button disabled={saving} onClick={form.discard}>{t('xwhmServer.serverAssistant.discard')}</Button>}
        {form.changedUnderneath && <p role="status">{t('live.changedUnderneath')}</p>}
      </div>
    </Form>
  )
}
