import { Fragment, useMemo, useState, type ReactNode } from 'react'
import { Button, Card, CardBody, CardFooter, CardHeader, ErrorState, LiveFormNotice, Skeleton, useToast } from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { RecordInput, type RecordField, type RecordValues } from './RecordList.tsx'
import { extractErrorInfo, parseCommaOrLineList } from './shared.tsx'
import './messages.ts'

export interface PolicyView {
  readonly revision: string
  readonly policy: Readonly<Record<string, unknown>>
}

interface PolicyCardProps<View extends PolicyView> {
  readonly endpoint: string
  readonly title: string
  readonly subtitle?: string
  readonly fields: (view: View) => readonly RecordField[]
  /** What the server reports now, beside the first field: the switch that decides it. */
  readonly observed?: (view: View) => ReactNode
  readonly actions?: (view: View, reload: () => Promise<void>) => ReactNode
  /** What the settings did so far, under their card. */
  readonly children?: (view: View) => ReactNode
}

const NO_VALUES: RecordValues = {}
// In a wide card three values share a row, or two lists; in half a page the fields stand in pairs.
const HALF = '@min-[48rem]:col-span-3'
const SPANS: Partial<Record<RecordField['kind'], string>> = { switch: HALF, lines: HALF }

/** The form edits a list as one entry per line. */
export function policyForm(policy: PolicyView['policy'], fields: readonly RecordField[]): RecordValues {
  return Object.fromEntries(fields.map(field => {
    const value = policy[field.id] ?? field.initial
    return [field.id, Array.isArray(value) ? value.join('\n') : value as RecordValues[string]]
  }))
}

export function policyOf(policy: PolicyView['policy'], fields: readonly RecordField[], values: RecordValues) {
  return Object.fromEntries(fields.map(field => {
    const value = values[field.id] ?? field.initial
    if (Array.isArray(policy[field.id])) return [field.id, parseCommaOrLineList(String(value))]
    return [field.id, typeof field.initial === 'number' ? Number(value) : value]
  }))
}

/** One saved set of server settings: what the server does now, the saved values, and their save. */
export function PolicyCard<View extends PolicyView = PolicyView>(props: PolicyCardProps<View>) {
  const { endpoint } = props
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource<View>(
    (signal) => apiGet<View>(endpoint, { signal }),
    { deps: [endpoint, locale], topics: ['state', 'job', 'host:services'] },
  )
  // The saved values follow the answer alone; the labels of the fields do not change them.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  const saved = useMemo(() => (data ? policyForm(data.policy, props.fields(data)) : null), [data])
  const form = useLiveForm(saved, NO_VALUES)
  const [saving, setSaving] = useState(false)

  if (!data) {
    return error
      ? <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
      : <Skeleton heightClass="h-60" />
  }
  const fields = props.fields(data).filter(field => field.when?.(form.values) ?? true)

  const save = async () => {
    setSaving(true)
    try {
      const policy = policyOf(data.policy, fields, form.values)
      await apiPut(endpoint, { policy, expectedRevision: data.revision })
      form.markSaved()
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.common.savedApplied') })
    } catch (err) {
      const { message, unknownOutcome } = extractErrorInfo(err, locale)
      pushToast({ tone: unknownOutcome ? 'warn' : 'bad', title: translate(locale, 'xwhmServer.policyCard.settingsNotSaved'), description: message })
    } finally {
      setSaving(false)
    }
    await reload()
  }

  return (
    <>
      <Card>
        <CardHeader title={props.title} subtitle={props.subtitle} actions={props.actions?.(data, reload)} />
        <CardBody className="space-y-6">
          <LiveFormNotice form={form} />
          <div className="@container">
            <div className="grid items-start gap-4 @min-[24rem]:grid-cols-2 @min-[48rem]:grid-cols-6">
              {fields.map((field, index) => (
                <Fragment key={field.id}>
                  <div className={SPANS[field.kind] ?? '@min-[48rem]:col-span-2'}>
                    <RecordInput field={field} value={form.values[field.id] ?? field.initial} onChange={(value) => form.set(field.id, value)} />
                  </div>
                  {index === 0 && props.observed && <div className={`flex min-h-11 items-center ${HALF}`}>{props.observed(data)}</div>}
                </Fragment>
              ))}
            </div>
          </div>
        </CardBody>
        <CardFooter>
          <Button variant="primary" loading={saving} disabled={!form.dirty} onClick={() => void save()}>{t('common.save')}</Button>
        </CardFooter>
      </Card>
      {props.children?.(data)}
    </>
  )
}
