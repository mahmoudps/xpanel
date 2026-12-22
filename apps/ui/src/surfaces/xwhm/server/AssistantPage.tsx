import { RefreshCw } from 'lucide-react'
import { useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { blockedReason, draftFrom, manualModes, settingsRequest, type AssistantSnapshot, type ManualMode } from './assistant.ts'
import { AssistantHistory, PendingChanges } from './AssistantHistory.tsx'
import { AssistantReview } from './AssistantReview.tsx'
import { AssistantSettings } from './AssistantSettings.tsx'
import { usePageIdentity, type WorkspacePageProps } from './shared.tsx'
import './messages.ts'

const endpoint = '/api/server/assistant'

export function AssistantWorkspace({ snapshot, reload }: { snapshot: AssistantSnapshot; reload: () => Promise<void> }) {
  const { t, locale } = useI18n()
  const { settings, spend, history } = snapshot
  const reason = blockedReason(snapshot)
  const [tab, setTab] = useState(!settings.enabled || !snapshot.keyConfigured ? 'local' : 'task')
  const [mode, setMode] = useState<ManualMode>('chat')
  const [task, setTask] = useState('')
  const [reviewedRun, setReviewedRun] = useState('')
  const [pending, setPending] = useState<string | null>(null)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const draft = draftFrom(snapshot)
  const form = useLiveForm(draft, draft)
  const pendingCount = history.reduce((count, item) => count + item.run.proposals.filter(p => p.state === 'pending').length, 0)
  const usd = (value: number) => formatNumber(value / 1_000_000, locale, { maximumFractionDigits: 6 })
  const model = snapshot.providers.find(provider => provider.id === settings.provider)?.models.find(m => m.id === settings.model)

  const send = async (action: 'run' | 'settings' | 'decision' | 'review', body: unknown, runId = '') => {
    if (pending) return
    setPending(action)
    setError(null)
    try {
      await apiPost(`${endpoint}/${action}`, body)
      if (action === 'settings') form.discard()
      if (action === 'run') setTask('')
      if (action === 'run' || action === 'decision') {
        setReviewedRun(runId)
        setTab('history')
      }
    } catch (err) {
      // Avoid reflecting credentials or provider responses from an error body.
      const api = err instanceof ApiError ? err : null
      setError({
        message: api?.status === 409 ? t('xwhmServer.serverAssistant.conflict') :
          api?.status === 403 ? t('xwhmServer.serverAssistant.denied') : t('xwhmServer.serverAssistant.failed'),
        unknownOutcome: !api || api.unknownOutcome || api.verificationRequired,
      })
    } finally {
      await reload()
      setPending(null)
    }
  }

  return (
    <div className="space-y-6">
      {settings.enabled && <dl className="ds-card grid grid-cols-2 gap-4 lg:grid-cols-4">
        {[
          { id: 'model', label: t('xwhmServer.serverAssistant.model'), value: model?.label ?? settings.model,
            helper: <Bdi>{settings.provider}</Bdi> },
          { id: 'tokens', label: t('xwhmServer.serverAssistant.tokens'), value: formatNumber(spend.tokens, locale),
            helper: t('xwhmServer.serverAssistant.limit', { value: formatNumber(settings.budget.dailyTokens, locale) }) },
          { id: 'cost', label: t('xwhmServer.serverAssistant.cost'), value: usd(spend.cost),
            helper: t('xwhmServer.serverAssistant.limit', { value: usd(settings.budget.dailyCost) }) },
          { id: 'requests', label: t('xwhmServer.serverAssistant.requests'), value: formatNumber(spend.requests, locale),
            helper: <Bdi>{spend.day} UTC</Bdi> },
        ].map(stat => (
          <div key={stat.id} className="space-y-2 wrap-anywhere">
            <dt className="text-[13px] text-text-2">{stat.label}</dt>
            <dd>
              <Bdi className="font-semibold tabular-nums">{stat.value}</Bdi>
              <span className="block text-[12px] text-muted">{stat.helper}</span>
            </dd>
          </div>
        ))}
      </dl>}
      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}
      <Tabs value={tab} onValueChange={setTab} items={[
        { value: 'local', label: t('xwhmServer.serverAssistant.local.tab'), content: (
          <AssistantReview snapshot={snapshot} busy={pending !== null || reason === 'running' || form.dirty}
            running={pending === 'review'} run={() => void send('review', {})} configure={() => setTab('settings')} />
        ) },
        { value: 'task', label: t('xwhmServer.serverAssistant.taskTab'), content: (
          <Card>
            <CardHeader title={t('xwhmServer.serverAssistant.newTask')} subtitle={t('xwhmServer.serverAssistant.disclosure')} />
            <CardBody>
              {reason ? (
                <div className="flex flex-wrap gap-4 items-center" role="status">
                  {t(`xwhmServer.serverAssistant.blocked.${reason}`)}
                  <Button onClick={() => setTab(reason === 'running' ? 'history' : 'settings')}>
                    {reason === 'running' ? t('xwhmServer.serverAssistant.history') : t('xwhmServer.serverAssistant.settings')}
                  </Button>
                </div>
              ) : (
                <Form className="space-y-4" onSubmit={event => {
                  event.preventDefault()
                  if (pending || !task.trim() || form.dirty) return
                  void send('run', { mode, task: task.trim() })
                }}>
                  <div className="grid gap-4 md:grid-cols-2">
                    <Field label={t('xwhmServer.serverAssistant.chooseMode')} hint={t(`xwhmServer.serverAssistant.hint.${mode}`)} required>
                      {({ id, describedBy }) => <Select id={id} ariaDescribedBy={describedBy} value={mode}
                        options={manualModes.map(value => ({ value, label: t(`xwhmServer.serverAssistant.mode.${value}`) }))}
                        disabled={pending !== null} onValueChange={value => setMode(value as ManualMode)} />}
                    </Field>
                    <div className="space-y-2">
                      <p className="font-medium">{t('xwhmServer.serverAssistant.areas')}</p>
                      <p>{settings.specialties.map(area => t(`xwhmServer.serverAssistant.area.${area}`)).join(' · ')}</p>
                    </div>
                  </div>
                  <Field label={t('xwhmServer.serverAssistant.task')} hint={t('xwhmServer.serverAssistant.taskHint')} required>
                    {({ id, describedBy }) => <textarea id={id} className="ds-input" aria-describedby={describedBy}
                      rows={5} maxLength={4000} dir="auto" required value={task} disabled={pending !== null}
                      onChange={event => setTask(event.target.value)} />}
                  </Field>
                  {form.dirty && <p role="status">{t('xwhmServer.serverAssistant.unsaved')}</p>}
                  <Button variant="primary" type="submit" disabled={form.dirty || !task.trim() || pending !== null} loading={pending === 'run'}>
                    {pending === 'run' ? t('xwhmServer.serverAssistant.starting') : t(`xwhmServer.serverAssistant.action.${mode}`)}
                  </Button>
                </Form>
              )}
            </CardBody>
          </Card>
        ) },
        { value: 'history', label: t('xwhmServer.serverAssistant.history'), content: <AssistantHistory history={history} initialId={reviewedRun} /> },
        { value: 'changes', label: t('xwhmServer.serverAssistant.review', { count: pendingCount }),
          content: <PendingChanges snapshot={snapshot} decide={body => send('decision', body, body.runId)} /> },
        { value: 'settings', label: t('xwhmServer.serverAssistant.settings'),
          content: <AssistantSettings form={form} snapshot={snapshot} saving={pending !== null}
            onSave={() => void send('settings', settingsRequest(form.values))} /> },
      ]} />
    </div>
  )
}

export default function AssistantPage(props: WorkspacePageProps) {
  const { pageTitle, breadcrumbs, t } = usePageIdentity(props)
  const { data, loading, stale, error, reload } = useLiveResource(
    signal => apiGet<AssistantSnapshot>(endpoint, { signal }), { topics: ['state', 'job', 'host:metrics'] },
  )
  const snapshot = error || stale ? null : data
  return (
    <div className="space-y-6">
      <PageHeader title={pageTitle} breadcrumbs={breadcrumbs}
        statusPill={snapshot && <StatusBadge tone={snapshot.settings.enabled ? 'ok' : 'neutral'}
          label={snapshot.settings.enabled ? t('xwhmServer.serverAssistant.local.providerOn') : t('xwhmServer.serverAssistant.local.providerOff')} />}
        primaryAction={{ label: t('common.refresh'), icon: <RefreshCw className="size-4" />, onClick: reload, disabled: loading }} />
      {loading ? <TableSkeleton /> : snapshot ? <AssistantWorkspace snapshot={snapshot} reload={reload} /> :
        <ErrorState message={t('xwhmServer.serverAssistant.cannotLoad')} onRetry={reload} />}
    </div>
  )
}
