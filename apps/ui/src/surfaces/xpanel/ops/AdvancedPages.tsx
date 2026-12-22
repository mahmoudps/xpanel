import { useCallback, useEffect, useMemo, useState, type FormEvent } from 'react'
import {
  Activity,
  Clock,
  Code2,
  FileWarning,
  FolderTree,
  Globe,
  Mail,
  Network,
  Play,
  Plus,
  RefreshCw,
  Save,
  Send,
  Trash2,
} from 'lucide-react'
import { apiDelete, apiGet, apiPatch, apiPost, apiPut } from '../../../lib/api-client.ts'
import { toAsciiDigits } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { useToast } from '../../../components/Toast.tsx'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { CronBuilder, describeCronExpression } from '../../../components/CronBuilder.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { EmptyState } from '../../../components/EmptyState.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { FolderPathField } from '../files/FolderPathField.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import {
  FormattedTime,
  OpsPageShell,
  TechnicalCode,
  formatApiError,
  useOpsPageMeta,
  useOwnedDomains,
  type OwnedDomainItem,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

// =============================================================================
// 1. Cron Jobs (/advanced/cron)
// =============================================================================

interface CronJobRecord {
  readonly id: string
  readonly schedule: string
  readonly command: string
  readonly comment: string
  readonly enabled: boolean
  readonly maxRuntimeSec?: number
  readonly onCalendar: readonly string[]
  readonly scheduleSupported: boolean
}

interface CronWorkspaceResponse {
  readonly context: {
    readonly accountId: string
    readonly username: string
    readonly home: string
  }
  readonly revision: string
  readonly jobs: readonly CronJobRecord[]
  readonly capacity: {
    readonly maxJobs: number
    readonly used: number
    readonly maxRuntimeSec: number
  }
  readonly capabilities: {
    readonly runNow: boolean
    readonly observation: boolean
    readonly outputEmail: boolean
    readonly unitPreview: boolean
  }
}

interface CronPreviewResponse {
  readonly schedule: string
  readonly expandedSchedule: string
  readonly onCalendar: readonly string[]
  readonly nextRuns: readonly string[]
  readonly timezone: string
}

interface CronMailtoResponse {
  readonly mailto: string | null
  readonly mode: 'failures' | 'always' | 'never'
  readonly updatedAt: string | null
  readonly revision: string
}

export function CronPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()

  const { data: loaded, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const [cronRes, mailRes] = await Promise.allSettled([
      apiGet<CronWorkspaceResponse>('/api/account/cron', { signal }),
      apiGet<CronMailtoResponse>('/api/account/cron/mailto', { signal }),
    ])
    if (cronRes.status === 'rejected') throw cronRes.reason
    return {
      cronRes: cronRes.value,
      mailRes: mailRes.status === 'fulfilled' ? mailRes.value : null,
      mailFailure: mailRes.status === 'rejected' ? (mailRes.reason as unknown) : null,
    }
  })
  const error = loadError ? formatApiError(loadError, translate(locale, 'xpanelOps.advanced.couldNotLoadCronJobs')) : null
  const data = loaded?.cronRes ?? null
  const mailtoData = loaded?.mailRes ?? null
  const mailtoError = loaded?.mailFailure ? formatApiError(loaded.mailFailure, t('states.errorDefaultBody')) : null

  const [dialogOpen, setDialogOpen] = useState(false)
  // The revision the dialog's edits are based on; a change saved meanwhile is refused, never overwritten.
  const [dialogRevision, setDialogRevision] = useState<string | null>(null)
  const [editingJob, setEditingJob] = useState<CronJobRecord | null>(null)
  const [schedule, setSchedule] = useState('0 * * * *')
  const [command, setCommand] = useState('')
  const [comment, setComment] = useState('')
  const [enabled, setEnabled] = useState(true)
  const [maxRuntimeSec, setMaxRuntimeSec] = useState('')
  const [savingJob, setSavingJob] = useState(false)

  const [preview, setPreview] = useState<CronPreviewResponse | null>(null)
  const [previewing, setPreviewing] = useState(false)

  const savedMailto = useMemo(
    () => (mailtoData ? { mailtoAddress: mailtoData.mailto ?? '', mailtoMode: mailtoData.mode, revision: mailtoData.revision } : null),
    [mailtoData],
  )
  const mailtoForm = useLiveForm(savedMailto, {
    mailtoAddress: '',
    mailtoMode: 'failures' as 'failures' | 'always' | 'never',
    revision: '',
  })
  const { mailtoAddress, mailtoMode } = mailtoForm.values
  const setMailtoAddress = (value: string) => mailtoForm.set('mailtoAddress', value)
  const setMailtoMode = (value: 'failures' | 'always' | 'never') => mailtoForm.set('mailtoMode', value)
  const [savingMailto, setSavingMailto] = useState(false)

  const [confirmDelete, setConfirmDelete] = useState<CronJobRecord | null>(null)
  const [runningId, setRunningId] = useState<string | null>(null)

  const openCreate = () => {
    setEditingJob(null)
    setSchedule('0 * * * *')
    setCommand('')
    setComment('')
    setEnabled(true)
    setMaxRuntimeSec('')
    setPreview(null)
    setDialogRevision(data?.revision ?? null)
    setDialogOpen(true)
  }

  const openEdit = (job: CronJobRecord) => {
    setEditingJob(job)
    setSchedule(job.schedule)
    setCommand(job.command)
    setComment(job.comment)
    setEnabled(job.enabled)
    setMaxRuntimeSec(job.maxRuntimeSec ? String(job.maxRuntimeSec) : '')
    setPreview(null)
    setDialogRevision(data?.revision ?? null)
    setDialogOpen(true)
  }

  const runPreview = useCallback(async () => {
    setPreviewing(true)
    try {
      const res = await apiPost<CronPreviewResponse>('/api/account/cron/preview', {
        schedule,
        count: 5,
      })
      setPreview(res)
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.invalidCronExpression'))
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xpanelOps.advanced.schedulePreviewFailed'),
        description: formatted.message,
      })
    } finally {
      setPreviewing(false)
    }
  }, [schedule, locale, pushToast])

  const saveJob = async () => {
    if (!data || !dialogRevision) return
    setSavingJob(true)
    try {
      const parsedRuntime = maxRuntimeSec.trim() ? Number(maxRuntimeSec.trim()) : undefined
      if (editingJob) {
        await apiPatch(`/api/account/cron/${encodeURIComponent(editingJob.id)}`, {
          expectedRevision: dialogRevision,
          schedule: schedule.trim(),
          command: command.trim(),
          comment: comment.trim(),
          enabled,
          ...(parsedRuntime !== undefined && Number.isFinite(parsedRuntime) ? { maxRuntimeSec: parsedRuntime } : {}),
        })
      } else {
        await apiPost('/api/account/cron', {
          expectedRevision: dialogRevision,
          schedule: schedule.trim(),
          command: command.trim(),
          comment: comment.trim(),
          enabled,
          ...(parsedRuntime !== undefined && Number.isFinite(parsedRuntime) ? { maxRuntimeSec: parsedRuntime } : {}),
        })
      }
      setDialogOpen(false)
      pushToast({
        tone: 'ok',
        title: editingJob
          ? translate(locale, 'xpanelOps.advanced.cronJobUpdated')
          : translate(locale, 'xpanelOps.advanced.cronJobCreated'),
      })
      await load()
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotSaveCronJob'))
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xpanelOps.advanced.saveFailed'),
        description: formatted.message,
      })
    } finally {
      setSavingJob(false)
    }
  }

  const toggleEnabled = useCallback(
    async (job: CronJobRecord, nextEnabled: boolean) => {
      if (!data) return
      try {
        await apiPatch(`/api/account/cron/${encodeURIComponent(job.id)}`, {
          expectedRevision: data.revision,
          enabled: nextEnabled,
        })
        await load()
      } catch (err) {
        const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotToggleCronJob'))
        pushToast({
          tone: 'bad',
          title: translate(locale, 'xpanelOps.advanced.updateFailed'),
          description: formatted.message,
        })
      }
    },
    [data, load, locale, pushToast],
  )

  const runJobNow = useCallback(
    async (job: CronJobRecord) => {
      if (!data) return
      setRunningId(job.id)
      try {
        await apiPost(`/api/account/cron/${encodeURIComponent(job.id)}/run`, {
          expectedRevision: data.revision,
        })
        pushToast({
          tone: 'ok',
          title: translate(locale, 'xpanelOps.advanced.executionQueued'),
          description: job.command,
        })
      } catch (err) {
        const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotRunCronJob'))
        pushToast({
          tone: 'bad',
          title: translate(locale, 'xpanelOps.advanced.runFailed'),
          description: formatted.message,
        })
      } finally {
        setRunningId(null)
      }
    },
    [data, locale, pushToast],
  )

  const handleDelete = async () => {
    if (!data || !confirmDelete) return
    try {
      await apiDelete(`/api/account/cron/${encodeURIComponent(confirmDelete.id)}`, {
        expectedRevision: data.revision,
      })
      setConfirmDelete(null)
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xpanelOps.advanced.cronJobDeleted'),
      })
      await load()
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotDeleteCronJob'))
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xpanelOps.advanced.deleteFailed'),
        description: formatted.message,
      })
    }
  }

  const saveMailto = async () => {
    if (!mailtoData) return
    setSavingMailto(true)
    try {
      const cleaned = mailtoAddress.trim()
      await apiPut<CronMailtoResponse>('/api/account/cron/mailto', {
        expectedRevision: mailtoForm.values.revision,
        mailto: cleaned.length > 0 ? cleaned : null,
        mode: cleaned.length > 0 ? mailtoMode : 'never',
      })
      mailtoForm.markSaved()
      await load()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xpanelOps.advanced.notificationSettingsSaved'),
      })
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotSaveCronEmail'))
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xpanelOps.advanced.saveFailed'),
        description: formatted.message,
      })
    } finally {
      setSavingMailto(false)
    }
  }

  const columns: DataTableColumn<CronJobRecord>[] = useMemo(
    () => [
      {
        id: 'schedule',
        header: translate(locale, 'xpanelOps.advanced.schedule'),
        mobileRole: 'secondary',
        cell: row => (
          <div className="space-y-0.5">
            <TechnicalCode>{row.schedule}</TechnicalCode>
            <p className="text-xs text-muted">{toAsciiDigits(describeCronExpression(row.schedule, locale))}</p>
          </div>
        ),
      },
      {
        id: 'command',
        header: translate(locale, 'xpanelOps.advanced.command'),
        mobileRole: 'primary',
        cell: row => (
          <div className="space-y-0.5">
            <TechnicalCode>{row.command}</TechnicalCode>
            {row.comment && <p className="text-xs text-muted">{row.comment}</p>}
          </div>
        ),
      },
      {
        id: 'status',
        header: translate(locale, 'xpanelOps.advanced.state'),
        mobileRole: 'metric',
        cell: row => (
          <div className="flex items-center gap-2">
            <Switch
              checked={row.enabled}
              onCheckedChange={checked => void toggleEnabled(row, checked)}
              label={row.enabled ? translate(locale, 'common.enabled') : translate(locale, 'common.disabled')}
            />
            {!row.scheduleSupported && (
              <StatusBadge tone="warn" label={translate(locale, 'xpanelOps.advanced.unsupported')} />
            )}
          </div>
        ),
      },
      {
        id: 'actions',
        header: translate(locale, 'xpanelOps.advanced.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: row => (
          <div className="flex items-center justify-end gap-2">
            {data?.capabilities.runNow && (
              <Button
                size="sm"
                variant="secondary"
                disabled={runningId === row.id}
                onClick={() => void runJobNow(row)}
              >
                <Play className="size-3.5" />
                {translate(locale, 'xpanelOps.common.run')}
              </Button>
            )}
            <Button size="sm" variant="ghost" onClick={() => openEdit(row)}>
              {translate(locale, 'common.edit')}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              iconOnly
              aria-label={translate(locale, 'xpanelOps.advanced.deleteJob')}
              onClick={() => setConfirmDelete(row)}
            >
              <Trash2 className="size-4 text-bad" />
            </Button>
          </div>
        ),
      },
    ],
    [locale, data?.capabilities.runNow, runningId, toggleEnabled, runJobNow],
  )

  const stats: readonly StatItem[] = data
    ? [
        {
          id: 'active',
          label: translate(locale, 'xpanelOps.advanced.activeJobs'),
          value: `${data.jobs.filter(j => j.enabled).length} / ${data.jobs.length}`,
        },
        {
          id: 'quota',
          label: translate(locale, 'xpanelOps.advanced.quotaUsed'),
          value: `${data.capacity.used} / ${data.capacity.maxJobs}`,
        },
        {
          id: 'runtime',
          label: translate(locale, 'xpanelOps.advanced.maxRuntime'),
          value: `${data.capacity.maxRuntimeSec}s`,
        },
        {
          id: 'mailto',
          label: translate(locale, 'xpanelOps.advanced.outputEmail'),
          value: !data.capabilities.outputEmail ? (
            translate(locale, 'xpanelOps.advanced.noMailServerHost')
          ) : mailtoError ? (
            t('states.unavailable')
          ) : mailtoData?.mailto ? (
            <TechnicalCode>{mailtoData.mailto}</TechnicalCode>
          ) : (
            translate(locale, 'xpanelOps.advanced.none')
          ),
        },
      ]
    : []

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={loading}
      skeletonMode="table"
      error={error}
      onRetry={load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.advanced.addCronJob'),
        icon: <Plus className="size-4" />,
        onClick: openCreate,
        disabled: data ? data.capacity.used >= data.capacity.maxJobs : false,
      }}
      secondaryActions={[
        {
          id: 'refresh-cron',
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => void load(),
        },
      ]}
    >
      {data && (
        <div className="space-y-6">

          <DataTable
            columns={columns}
            rows={[...data.jobs]}
            getRowId={r => r.id}
            getRowLabel={r => r.command}
            searchable
            searchPlaceholder={translate(locale, 'xpanelOps.advanced.searchScheduleCommandNote')}
            searchMatcher={(row, q) =>
              row.command.toLowerCase().includes(q) ||
              row.schedule.toLowerCase().includes(q) ||
              row.comment.toLowerCase().includes(q)
            }
            emptyTitle={translate(locale, 'xpanelOps.advanced.noCronJobsConfigured')}
            emptyDescription={translate(locale, 'xpanelOps.advanced.createScheduledTaskUsingStandard')}
          />
          <StatStrip items={stats} />

          {data.capabilities.outputEmail && mailtoError && (
            <ErrorState
              tone="warn"
              title={t('states.partialDataTitle')}
              message={mailtoError.message}
              unknownOutcome={mailtoError.unknownOutcome}
              onRetry={load}
            />
          )}
          {data.capabilities.outputEmail && mailtoData && (
            <Card>
              <CardHeader
                title={translate(locale, 'xpanelOps.advanced.cronOutputNotificationEmail')}
                subtitle={translate(locale, 'xpanelOps.advanced.sendJobStdoutStderrOutput')}
                actions={
                  <Button size="sm" variant="primary" loading={savingMailto} onClick={() => void saveMailto()}>
                    <Mail className="size-4" />
                    {translate(locale, 'xpanelOps.advanced.saveEmail')}
                  </Button>
                }
              />
              <CardBody className="space-y-4">
                <LiveFormNotice form={mailtoForm} />
                <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                  <Field
                    label={translate(locale, 'xpanelOps.advanced.recipientEmail')}
                    hint={translate(locale, 'xpanelOps.advanced.leaveEmptyDisable')}
                  >
                    {fieldProps => (
                      <Input
                        id={fieldProps.id}
                        aria-describedby={fieldProps.describedBy}
                        aria-invalid={fieldProps.invalid || undefined}
                        technicalLtr
                        type="email"
                        value={mailtoAddress}
                        onChange={e => setMailtoAddress(e.target.value)}
                        placeholder="ops@example.com"
                      />
                    )}
                  </Field>
                  <Field label={translate(locale, 'xpanelOps.advanced.deliveryMode')}>
                    {fieldProps => (
                      <Select
                        id={fieldProps.id}
                        ariaDescribedBy={fieldProps.describedBy}
                        value={mailtoMode}
                        onValueChange={v => setMailtoMode(v as 'failures' | 'always' | 'never')}
                        options={[
                          { value: 'failures', label: translate(locale, 'xpanelOps.advanced.failuresOnly') },
                          { value: 'always', label: translate(locale, 'xpanelOps.advanced.alwaysSendOutput') },
                          { value: 'never', label: translate(locale, 'xpanelOps.advanced.never') },
                        ]}
                      />
                    )}
                  </Field>
                </div>
              </CardBody>
            </Card>
          )}
        </div>
      )}

      <Dialog
        open={dialogOpen}
        onOpenChange={setDialogOpen}
        title={
          editingJob
            ? translate(locale, 'xpanelOps.advanced.editCronJob')
            : translate(locale, 'xpanelOps.advanced.createCronJob')
        }
        footer={
          <div className="flex items-center justify-end gap-2">
            <Button variant="ghost" onClick={() => setDialogOpen(false)}>
              {translate(locale, 'common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={savingJob}
              disabled={!command.trim() || !schedule.trim()}
              onClick={() => void saveJob()}
            >
              {translate(locale, 'xpanelOps.advanced.saveJob')}
            </Button>
          </div>
        }
      >
        <div className="space-y-4">
          <CronBuilder value={schedule} onChange={setSchedule} />

          <div className="flex items-center justify-between gap-2">
            <p className="text-xs text-muted">{toAsciiDigits(describeCronExpression(schedule, locale))}</p>
            <Button size="sm" variant="secondary" loading={previewing} onClick={() => void runPreview()}>
              <Clock className="size-3.5" />
              {translate(locale, 'xpanelOps.advanced.previewNextRuns')}
            </Button>
          </div>

          {preview && (
            <div className="rounded-control border border-line bg-subtle p-3 space-y-1.5">
              <p className="text-xs font-medium text-text">
                {translate(locale, 'xpanelOps.advanced.next5ScheduledRuns')} (<Bdi>{preview.timezone}</Bdi>)
              </p>
              <ul className="space-y-1 text-xs text-muted">
                {preview.nextRuns.map(runAt => (
                  <li key={runAt}>
                    <FormattedTime value={runAt} locale={locale} />
                  </li>
                ))}
              </ul>
            </div>
          )}

          <Field label={translate(locale, 'xpanelOps.advanced.command')} required>
            {fieldProps => (
              <Input
                id={fieldProps.id}
                aria-describedby={fieldProps.describedBy}
                technicalLtr
                value={command}
                onChange={e => setCommand(e.target.value)}
                placeholder="/usr/bin/php /home/user/public_html/artisan schedule:run"
              />
            )}
          </Field>

          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xpanelOps.advanced.commentLabel')}>
              {fieldProps => (
                <Input
                  id={fieldProps.id}
                  aria-describedby={fieldProps.describedBy}
                  value={comment}
                  onChange={e => setComment(e.target.value)}
                  placeholder={translate(locale, 'xpanelOps.advanced.nightlyCleanup')}
                />
              )}
            </Field>
            <Field
              label={translate(locale, 'xpanelOps.advanced.maxRuntimeSeconds')}
              hint={data ? `${translate(locale, 'xpanelOps.advanced.up')} ${data.capacity.maxRuntimeSec}s` : undefined}
            >
              {fieldProps => (
                <Input
                  id={fieldProps.id}
                  aria-describedby={fieldProps.describedBy}
                  technicalLtr
                  type="number"
                  min={1}
                  max={data?.capacity.maxRuntimeSec ?? 3600}
                  value={maxRuntimeSec}
                  onChange={e => setMaxRuntimeSec(e.target.value)}
                />
              )}
            </Field>
          </div>

          <Switch
            checked={enabled}
            onCheckedChange={setEnabled}
            label={translate(locale, 'xpanelOps.advanced.enableJobImmediately')}
          />
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={confirmDelete !== null}
        onOpenChange={open => {
          if (!open) setConfirmDelete(null)
        }}
        title={translate(locale, 'xpanelOps.advanced.deleteCronJob')}
        description={
          confirmDelete
            ? `${translate(locale, 'xpanelOps.advanced.schedule')}: ${confirmDelete.schedule}. ${translate(locale, 'xpanelOps.advanced.jobNoLongerRunsCannot')}`
            : ''
        }
        targetLabel={confirmDelete?.command ?? ''}
        confirmLabel={translate(locale, 'common.delete')}
        destructive
        onConfirm={() => handleDelete()}
      />
    </OpsPageShell>
  )
}

// =============================================================================
// 2. Network Tools (/advanced/network-tools)
// =============================================================================

type NetworkToolKind = 'dns' | 'ping' | 'traceroute' | 'port'
type DnsRecordType = 'A' | 'AAAA' | 'MX' | 'TXT' | 'CNAME' | 'NS' | 'SOA' | 'CAA'

interface TracerouteHop {
  readonly hop: number
  readonly address: string | null
  readonly nonPublic?: boolean
  readonly rttMs?: number | null
  readonly note?: string | null
}

interface NetworkToolResponse {
  readonly context: { readonly accountId: string; readonly tool: NetworkToolKind }
  readonly outcome: 'completed' | 'refused' | 'unresolved'
  readonly target?: { readonly address: string; readonly family: number } | null
  readonly result?: {
    readonly status?: string
    readonly records?: readonly string[]
    readonly truncated?: boolean
    readonly transmitted?: number
    readonly received?: number
    readonly errors?: number
    readonly lossPercent?: number
    readonly rtt?: { readonly minMs: number; readonly avgMs: number; readonly maxMs: number } | null
    readonly hops?: readonly TracerouteHop[]
    readonly reached?: boolean
    readonly state?: 'open' | 'closed' | 'filtered'
    readonly elapsedMs?: number
  } | null
}

export function NetworkToolsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()

  const [tool, setTool] = useState<NetworkToolKind>('dns')
  const [host, setHost] = useState('')
  const [dnsType, setDnsType] = useState<DnsRecordType>('A')
  const [port, setPort] = useState('443')
  const [running, setRunning] = useState(false)
  const [response, setResponse] = useState<NetworkToolResponse | null>(null)

  const runProbe = async () => {
    const cleanHost = host.trim()
    if (!cleanHost) return
    setRunning(true)
    setResponse(null)
    try {
      let body: Record<string, unknown>
      if (tool === 'dns') {
        body = { name: cleanHost, type: dnsType }
      } else if (tool === 'port') {
        body = { host: cleanHost, port: Number(port) }
      } else {
        body = { host: cleanHost }
      }
      const res = await apiPost<NetworkToolResponse>(`/api/account/network-tools/${tool}`, body)
      setResponse(res)
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.networkDiagnosticFailed'))
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xpanelOps.advanced.diagnosticFailed'),
        description: formatted.message,
      })
    } finally {
      setRunning(false)
    }
  }

  const probeContent = (
    <div className="space-y-6">
      <Card>
        <CardHeader
          title={translate(locale, 'xpanelOps.advanced.diagnosticProbe')}
          subtitle={translate(locale, 'xpanelOps.advanced.runsBoundedHostDiagnosticsTargeting')}
          actions={
            <Button
              size="sm"
              variant="primary"
              loading={running}
              disabled={!host.trim()}
              onClick={() => void runProbe()}
            >
              <Network className="size-4" />
              {translate(locale, 'xpanelOps.advanced.runCheck')}
            </Button>
          }
        />
        <CardBody>
          <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
            <Field
              label={
                tool === 'dns'
                  ? translate(locale, 'xpanelOps.advanced.domainHostname')
                  : translate(locale, 'xpanelOps.advanced.hostnameIp')
              }
            >
              {fieldProps => (
                <Input
                  id={fieldProps.id}
                  aria-describedby={fieldProps.describedBy}
                  technicalLtr
                  value={host}
                  onChange={e => setHost(e.target.value)}
                  placeholder="example.com"
                />
              )}
            </Field>
            {tool === 'dns' && (
              <Field label={translate(locale, 'xpanelOps.advanced.recordType')}>
                {fieldProps => (
                  <Select
                    id={fieldProps.id}
                    ariaDescribedBy={fieldProps.describedBy}
                    value={dnsType}
                    onValueChange={v => setDnsType(v as DnsRecordType)}
                    options={['A', 'AAAA', 'MX', 'TXT', 'CNAME', 'NS', 'SOA', 'CAA'].map(t => ({
                      value: t,
                      label: t,
                    }))}
                  />
                )}
              </Field>
            )}
            {tool === 'port' && (
              <Field label={translate(locale, 'xpanelOps.advanced.tcpPort')}>
                {fieldProps => (
                  <Input
                    id={fieldProps.id}
                    aria-describedby={fieldProps.describedBy}
                    technicalLtr
                    type="number"
                    min={1}
                    max={65535}
                    value={port}
                    onChange={e => setPort(e.target.value)}
                  />
                )}
              </Field>
            )}
          </div>
        </CardBody>
      </Card>

      {response && (
        <Card>
          <CardHeader
            title={translate(locale, 'xpanelOps.common.result')}
            actions={
              <div className="flex items-center gap-2">
                {response.target?.address && <TechnicalCode>{response.target.address}</TechnicalCode>}
                <StatusBadge tone={response.outcome === 'completed' ? 'info' : 'warn'} label={stateLabel(locale, response.outcome)} />
              </div>
            }
          />
          <CardBody>
            {response.outcome === 'refused' && (
              <p className="text-sm text-muted">
                {translate(locale, 'xpanelOps.advanced.hostResolvesPrivateLoopbackReserved')}
              </p>
            )}
            {response.outcome === 'unresolved' && (
              <p className="text-sm text-muted">
                {translate(locale, 'xpanelOps.advanced.hostNameDidNotResolve')}
              </p>
            )}
            {response.context.tool === 'dns' && response.result && (
              <div className="space-y-3">
                <p className="text-xs text-muted">
                  {translate(locale, 'common.status')}: <TechnicalCode>{response.result.status ?? 'ok'}</TechnicalCode>
                </p>
                {response.result.records && response.result.records.length > 0 ? (
                  <ul className="space-y-1.5 rounded-control border border-line bg-subtle p-3">
                    {response.result.records.map((rec, idx) => (
                      <li key={`${rec}-${idx}`}>
                        <TechnicalCode>{rec}</TechnicalCode>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="text-sm text-muted">
                    {translate(locale, 'xpanelOps.advanced.noRecordsReturned')}
                  </p>
                )}
              </div>
            )}

            {response.context.tool === 'ping' && response.result && (
              <StatStrip
                items={[
                  { id: 'tx', label: translate(locale, 'xpanelOps.advanced.transmitted'), value: response.result.transmitted ?? 0 },
                  { id: 'rx', label: translate(locale, 'xpanelOps.advanced.received'), value: response.result.received ?? 0 },
                  { id: 'loss', label: translate(locale, 'xpanelOps.advanced.loss'), value: `${response.result.lossPercent ?? 0}%` },
                  {
                    id: 'rtt',
                    label: translate(locale, 'xpanelOps.advanced.averageRtt'),
                    value: response.result.rtt ? `${response.result.rtt.avgMs} ms` : '—',
                  },
                ]}
              />
            )}

            {response.context.tool === 'traceroute' && response.result && (
              <DataTable
                columns={[
                  { id: 'hop', header: translate(locale, 'xpanelOps.advanced.hop'), mobileRole: 'metric', cell: r => <Bdi>{r.hop}</Bdi> },
                  {
                    id: 'addr',
                    header: translate(locale, 'xpanelOps.advanced.address'),
                    mobileRole: 'primary',
                    cell: r => <TechnicalCode>{r.address ?? '*'}</TechnicalCode>,
                  },
                  {
                    id: 'rtt',
                    header: translate(locale, 'xpanelOps.advanced.rtt'),
                    mobileRole: 'metric',
                    cell: r => (typeof r.rttMs === 'number' ? <Bdi>{`${r.rttMs} ms`}</Bdi> : '—'),
                  },
                  {
                    id: 'note',
                    header: translate(locale, 'xpanelOps.advanced.note'),
                    mobileRole: 'secondary',
                    cell: r => r.note ?? '—',
                  },
                ]}
                rows={[...(response.result.hops ?? [])]}
                getRowId={r => String(r.hop)}
                emptyTitle={translate(locale, 'xpanelOps.advanced.noHopsRecorded')}
              />
            )}

            {response.context.tool === 'port' && response.result && (
              <StatStrip
                items={[
                  {
                    id: 'state',
                    label: translate(locale, 'xpanelOps.advanced.portState'),
                    value: response.result.state ?? 'unknown',
                    badge: {
                      tone: response.result.state === 'open' ? 'ok' : 'warn',
                      label: response.result.state ?? 'unknown',
                    },
                  },
                  {
                    id: 'elapsed',
                    label: translate(locale, 'xpanelOps.advanced.elapsedTime'),
                    value: typeof response.result.elapsedMs === 'number' ? `${response.result.elapsedMs} ms` : '—',
                  },
                ]}
              />
            )}
          </CardBody>
        </Card>
      )}
    </div>
  )

  return (
    <OpsPageShell surface={surface} section={section} page={page}>
      <Tabs
        value={tool}
        onValueChange={v => {
          setTool(v as NetworkToolKind)
          setResponse(null)
        }}
        items={[
          { value: 'dns', label: translate(locale, 'xpanelOps.advanced.dnsLookupDig'), content: probeContent },
          { value: 'ping', label: translate(locale, 'xpanelOps.advanced.ping'), content: probeContent },
          { value: 'traceroute', label: translate(locale, 'xpanelOps.advanced.traceroute'), content: probeContent },
          { value: 'port', label: translate(locale, 'xpanelOps.advanced.tcpPortLabel'), content: probeContent },
        ]}
      />
    </OpsPageShell>
  )
}

// =============================================================================
// Shared Domain Web-Directives Helper
// =============================================================================

interface DirectiveResponse<TModel> {
  readonly context: {
    readonly domainId: string
    readonly domainName: string
    readonly path: string
    readonly engine: string
  }
  readonly document: {
    readonly exists: boolean
    readonly revision: string
  }
  readonly managed?: { readonly present: boolean }
  readonly model: TModel
  readonly conflict?: { readonly message?: string } | null
  readonly capabilities: {
    readonly canSave: boolean
    readonly reason: string | null
  }
  readonly system?: readonly { readonly handler: string; readonly extensions: readonly string[] }[]
}

function useDomainDirective<TModel>(kind: 'indexes' | 'error-pages' | 'handlers' | 'mime-types') {
  const { domains, loading: domainsLoading, error: domainsError, reload: reloadDomains } = useOwnedDomains()
  const [chosenDomainId, setSelectedDomainId] = useState('')
  // Derived, not set in an effect: an effect painted the empty form once before the first read started.
  const selectedDomainId = chosenDomainId || domains[0]?.id || ''

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) =>
      selectedDomainId
        ? apiGet<DirectiveResponse<TModel>>(`/api/domains/${encodeURIComponent(selectedDomainId)}/web-directives/${kind}`, { signal })
        : null,
    { deps: [selectedDomainId, kind] },
  )
  const error = loadError ? formatApiError(loadError, 'Could not load web directives') : null

  return {
    domains,
    domainsLoading,
    domainsError,
    reloadDomains,
    selectedDomainId,
    setSelectedDomainId,
    data,
    // The first read of a domain is still loading until it lands, so the skeleton stays up.
    loading: loading || (selectedDomainId !== '' && !data && !loadError),
    error,
    load,
  }
}

/** The domain a directive page works on, picked in the table's attached toolbar. */
function DomainScopeSelect({
  locale,
  domains,
  value,
  onValueChange,
}: {
  readonly locale: LocaleCode
  readonly domains: readonly OwnedDomainItem[]
  readonly value: string
  readonly onValueChange: (id: string) => void
}) {
  return (
    <div className="w-56">
      <Select
        ariaLabel={translate(locale, 'xpanelOps.common.domain')}
        value={value}
        onValueChange={onValueChange}
        options={domains.map(d => ({ value: d.id, label: d.name, technical: true }))}
      />
    </div>
  )
}

// =============================================================================
// 3. Indexes (/advanced/indexes)
// =============================================================================

export function IndexesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()
  const {
    domains,
    domainsLoading,
    domainsError,
    reloadDomains,
    selectedDomainId,
    setSelectedDomainId,
    data,
    loading,
    error,
    load,
  } = useDomainDirective<{ readonly listing: 'inherit' | 'enabled' | 'disabled' }>('indexes')

  const savedListing = useMemo(
    () => (data ? { listing: data.model.listing, revision: data.document.revision } : null),
    [data],
  )
  const listingForm = useLiveForm(savedListing, { listing: 'inherit' as 'inherit' | 'enabled' | 'disabled', revision: '' })
  const { listing } = listingForm.values
  const setListing = (value: 'inherit' | 'enabled' | 'disabled') => listingForm.set('listing', value)
  const selectDomain = (id: string) => {
    listingForm.discard()
    setSelectedDomainId(id)
  }
  const [saving, setSaving] = useState(false)

  const save = async () => {
    if (!data || !selectedDomainId) return
    setSaving(true)
    try {
      await apiPut(`/api/domains/${encodeURIComponent(selectedDomainId)}/web-directives/indexes`, {
        expectedRevision: listingForm.values.revision,
        model: { listing },
      })
      listingForm.markSaved()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xpanelOps.advanced.directoryIndexingUpdated'),
      })
      await load()
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotSaveIndexSettings'))
      pushToast({ tone: 'bad', title: translate(locale, 'xpanelOps.advanced.saveFailed'), description: formatted.message })
    } finally {
      setSaving(false)
    }
  }

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={domainsLoading || loading}
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : load}
      // Always rendered (disabled until the policy loads) so the header keeps its height on a phone.
      primaryAction={{
        label: translate(locale, 'xpanelOps.advanced.savePolicy'),
        icon: <Save className="size-4" />,
        onClick: () => void save(),
        disabled: saving || !data?.capabilities.canSave,
      }}
    >
      {domains.length === 0 ? (
        <EmptyState
          icon={<FolderTree className="size-6" />}
          title={translate(locale, 'xpanelOps.advanced.noDomainsAvailable')}
          description={translate(locale, 'xpanelOps.advanced.addDomainBeforeConfiguringDirectory')}
        />
      ) : (
        <Columns peers>
          <Card>
            <CardHeader title={translate(locale, 'xpanelOps.common.targetDomain')} />
            <CardBody>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4 items-end">
                <Field label={translate(locale, 'xpanelOps.common.domain')}>
                  {fieldProps => (
                    <Select
                      id={fieldProps.id}
                      ariaDescribedBy={fieldProps.describedBy}
                      value={selectedDomainId}
                      onValueChange={selectDomain}
                      options={domains.map(d => ({ value: d.id, label: d.name }))}
                    />
                  )}
                </Field>
                {data && (
                  <div className="text-xs text-muted space-y-1">
                    <p>
                      {translate(locale, 'xpanelOps.common.path')}: <TechnicalCode>{data.context.path}</TechnicalCode>
                    </p>
                    <p>
                      {translate(locale, 'xpanelOps.common.engine')}: <TechnicalCode>{data.context.engine}</TechnicalCode>
                    </p>
                  </div>
                )}
              </div>
            </CardBody>
          </Card>

          {data && (
            <Card>
              <CardHeader
                title={translate(locale, 'xpanelOps.advanced.directoryIndexListing')}
                subtitle={
                  data.capabilities.reason ??
                  translate(locale, 'xpanelOps.advanced.controlsAutoindexDirectoryBrowsingDocument')
                }
              />
              <CardBody className="space-y-4">
                <LiveFormNotice form={listingForm} />
                <Field label={translate(locale, 'xpanelOps.advanced.indexingMode')}>
                  {fieldProps => (
                    <Select
                      id={fieldProps.id}
                      ariaDescribedBy={fieldProps.describedBy}
                      value={listing}
                      disabled={!data.capabilities.canSave}
                      onValueChange={v => setListing(v as 'inherit' | 'enabled' | 'disabled')}
                      options={[
                        { value: 'inherit', label: translate(locale, 'xpanelOps.advanced.inheritServerDefault') },
                        { value: 'enabled', label: translate(locale, 'xpanelOps.advanced.enableDirectoryListingIndexes') },
                        { value: 'disabled', label: translate(locale, 'xpanelOps.advanced.disableDirectoryListingIndexes') },
                      ]}
                    />
                  )}
                </Field>
              </CardBody>
            </Card>
          )}
        </Columns>
      )}
    </OpsPageShell>
  )
}

// =============================================================================
// 4. Error Pages (/advanced/error-pages)
// =============================================================================

interface ErrorPageEntry {
  readonly code: number
  readonly path: string
}

const ERROR_PAGE_CODES = [400, 401, 403, 404, 500, 502, 503] as const

export function ErrorPagesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()
  const {
    domains,
    domainsLoading,
    domainsError,
    reloadDomains,
    selectedDomainId,
    setSelectedDomainId,
    data,
    loading,
    error,
    load,
  } = useDomainDirective<{ readonly entries: readonly ErrorPageEntry[] }>('error-pages')

  const entries = data?.model.entries ?? []
  const [newCode, setNewCode] = useState<string>('404')
  const [newPath, setNewPath] = useState('/404.html')
  const [saving, setSaving] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)

  const saveEntries = async (nextEntries: readonly ErrorPageEntry[]): Promise<boolean> => {
    if (!data || !selectedDomainId) return false
    setSaving(true)
    try {
      await apiPut(`/api/domains/${encodeURIComponent(selectedDomainId)}/web-directives/error-pages`, {
        expectedRevision: data.document.revision,
        model: { entries: nextEntries },
      })
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xpanelOps.advanced.errorPagesSaved'),
      })
      await load()
      return true
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotSaveErrorPages'))
      pushToast({ tone: 'bad', title: translate(locale, 'xpanelOps.advanced.saveFailed'), description: formatted.message })
      return false
    } finally {
      setSaving(false)
    }
  }

  const addEntry = async () => {
    const code = Number(newCode)
    const path = newPath.trim()
    const filtered = entries.filter(e => e.code !== code)
    if (await saveEntries([...filtered, { code, path }].sort((a, b) => a.code - b.code))) setCreateOpen(false)
  }

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={domainsLoading || loading}
      skeletonMode="table"
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.advanced.setErrorPage'),
        icon: <Plus className="size-4" />,
        onClick: () => setCreateOpen(true),
        disabled: !data?.capabilities.canSave,
      }}
    >
      {domains.length === 0 ? (
        <EmptyState
          icon={<FileWarning className="size-6" />}
          title={translate(locale, 'xpanelOps.advanced.noDomainsAvailable')}
        />
      ) : (
        <>
          <DataTable
            toolbarExtra={<DomainScopeSelect locale={locale} domains={domains} value={selectedDomainId} onValueChange={setSelectedDomainId} />}
            columns={[
              {
                id: 'code',
                header: translate(locale, 'xpanelOps.advanced.httpStatus'),
                mobileRole: 'metric',
                cell: r => <StatusBadge tone="warn" label={String(r.code)} />,
              },
              {
                id: 'path',
                header: translate(locale, 'xpanelOps.advanced.documentPath'),
                mobileRole: 'primary',
                cell: r => <TechnicalCode>{r.path}</TechnicalCode>,
              },
              {
                id: 'actions',
                header: translate(locale, 'xpanelOps.advanced.actions'),
                align: 'end',
                mobileRole: 'actions',
                cell: r => (
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    aria-label={translate(locale, 'xpanelOps.advanced.removeRule')}
                    disabled={saving || !data?.capabilities.canSave}
                    onClick={() => void saveEntries(entries.filter(e => e.code !== r.code))}
                  >
                    <Trash2 className="size-4 text-bad" />
                  </Button>
                ),
              },
            ]}
            rows={entries}
            getRowId={r => String(r.code)}
            emptyTitle={error?.message ?? translate(locale, 'xpanelOps.advanced.noCustomErrorPages')}
          />
          <Dialog open={createOpen} onOpenChange={setCreateOpen} title={translate(locale, 'xpanelOps.advanced.setErrorPage')}>
            <Form
              className="ds-form"
              onSubmit={(e: FormEvent) => {
                e.preventDefault()
                void addEntry()
              }}
            >
              <Field label={translate(locale, 'xpanelOps.advanced.httpCode')} required>
                {fieldProps => (
                  <Select
                    id={fieldProps.id}
                    ariaDescribedBy={fieldProps.describedBy}
                    value={newCode}
                    onValueChange={setNewCode}
                    options={ERROR_PAGE_CODES.map(code => ({ value: String(code), label: String(code) }))}
                  />
                )}
              </Field>
              <FolderPathField
                label={translate(locale, 'xpanelOps.advanced.documentPathLabel')}
                value={newPath}
                onChange={setNewPath}
                expect="file"
                siteRoot={domains.find(d => d.id === selectedDomainId)?.docRoot}
                rooted
                placeholder="/404.html"
                required
                problem={newPath.trim().startsWith('/') ? null : translate(locale, 'xpanelOps.advanced.pathMustStart')}
              />
              <div className="flex justify-end gap-3 pt-2">
                <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={saving}>{t('common.cancel')}</Button>
                <Button type="submit" variant="primary" loading={saving} disabled={!data?.capabilities.canSave || !newPath.trim()}>
                  {translate(locale, 'xpanelOps.advanced.setErrorPage')}
                </Button>
              </div>
            </Form>
          </Dialog>
        </>
      )}
    </OpsPageShell>
  )
}

// =============================================================================
// 5. Apache Handlers (/advanced/handlers)
// =============================================================================

interface HandlerEntry {
  readonly handler: 'cgi-script' | 'default-handler' | 'server-parsed' | 'type-map'
  readonly extensions: readonly string[]
}

export function ApacheHandlersPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()
  const {
    domains,
    domainsLoading,
    domainsError,
    reloadDomains,
    selectedDomainId,
    setSelectedDomainId,
    data,
    loading,
    error,
    load,
  } = useDomainDirective<{ readonly entries: readonly HandlerEntry[] }>('handlers')

  const [handler, setHandler] = useState<HandlerEntry['handler']>('server-parsed')
  const [extensionsInput, setExtensionsInput] = useState('.shtml')
  const [saving, setSaving] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)

  const entries = data?.model.entries ?? []

  const saveEntries = async (nextEntries: readonly HandlerEntry[]): Promise<boolean> => {
    if (!data || !selectedDomainId) return false
    setSaving(true)
    try {
      await apiPut(`/api/domains/${encodeURIComponent(selectedDomainId)}/web-directives/handlers`, {
        expectedRevision: data.document.revision,
        model: { entries: nextEntries },
      })
      pushToast({ tone: 'ok', title: translate(locale, 'xpanelOps.advanced.handlersUpdated') })
      await load()
      return true
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotSaveApacheHandlers'))
      pushToast({ tone: 'bad', title: translate(locale, 'xpanelOps.advanced.saveFailed'), description: formatted.message })
      return false
    } finally {
      setSaving(false)
    }
  }

  const addHandler = async () => {
    const exts = extensionsInput
      .split(/[\s,]+/)
      .map(s => s.trim())
      .filter(Boolean)
      .map(s => (s.startsWith('.') ? s : `.${s}`))
    if (exts.length === 0) return
    const filtered = entries.filter(e => e.handler !== handler)
    if (await saveEntries([...filtered, { handler, extensions: exts }])) setCreateOpen(false)
  }

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={domainsLoading || loading}
      skeletonMode="table"
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.advanced.addHandler'),
        icon: <Plus className="size-4" />,
        onClick: () => setCreateOpen(true),
        disabled: !data?.capabilities.canSave,
      }}
    >
      {domains.length === 0 ? (
        <EmptyState icon={<Code2 className="size-6" />} title={translate(locale, 'xpanelOps.advanced.noDomainsAvailable')} />
      ) : (
        <div className="space-y-6">
          <DataTable
            toolbarExtra={<DomainScopeSelect locale={locale} domains={domains} value={selectedDomainId} onValueChange={setSelectedDomainId} />}
            columns={[
              {
                id: 'handler',
                header: translate(locale, 'xpanelOps.common.handler'),
                mobileRole: 'primary',
                cell: r => <TechnicalCode>{r.handler}</TechnicalCode>,
              },
              {
                id: 'extensions',
                header: translate(locale, 'xpanelOps.advanced.extensions'),
                mobileRole: 'secondary',
                cell: r => <TechnicalCode>{r.extensions.join(' ')}</TechnicalCode>,
              },
              {
                id: 'actions',
                header: translate(locale, 'xpanelOps.advanced.actions'),
                align: 'end',
                mobileRole: 'actions',
                cell: r => (
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    aria-label={translate(locale, 'xpanelOps.advanced.removeHandler')}
                    disabled={saving || !data?.capabilities.canSave}
                    onClick={() => void saveEntries(entries.filter(e => e.handler !== r.handler))}
                  >
                    <Trash2 className="size-4 text-bad" />
                  </Button>
                ),
              },
            ]}
            rows={[...entries]}
            getRowId={r => r.handler}
            emptyTitle={error?.message ?? translate(locale, 'xpanelOps.advanced.noCustomHandlersConfigured')}
          />

          {data?.system && data.system.length > 0 && (
            <Card>
              <CardHeader title={translate(locale, 'xpanelOps.advanced.systemdefinedHandlers')} />
              <CardBody>
                <div className="space-y-2">
                  {data.system.map(sys => (
                    <div key={sys.handler} className="flex flex-wrap items-baseline gap-x-4 gap-y-1 text-sm">
                      <TechnicalCode>{sys.handler}</TechnicalCode>
                      <TechnicalCode>{sys.extensions.join(' ')}</TechnicalCode>
                    </div>
                  ))}
                </div>
              </CardBody>
            </Card>
          )}
          <Dialog open={createOpen} onOpenChange={setCreateOpen} title={translate(locale, 'xpanelOps.advanced.addHandler')}>
            <Form
              className="ds-form"
              onSubmit={(e: FormEvent) => {
                e.preventDefault()
                void addHandler()
              }}
            >
              <Field label={translate(locale, 'xpanelOps.common.handler')} required>
                {fieldProps => (
                  <Select
                    id={fieldProps.id}
                    ariaDescribedBy={fieldProps.describedBy}
                    value={handler}
                    onValueChange={v => setHandler(v as HandlerEntry['handler'])}
                    options={[
                      { value: 'server-parsed', label: 'server-parsed', technical: true },
                      { value: 'cgi-script', label: 'cgi-script', technical: true },
                      { value: 'default-handler', label: 'default-handler', technical: true },
                      { value: 'type-map', label: 'type-map', technical: true },
                    ]}
                  />
                )}
              </Field>
              <Field label={translate(locale, 'xpanelOps.advanced.extensions')} required>
                {fieldProps => (
                  <Input
                    id={fieldProps.id}
                    aria-describedby={fieldProps.describedBy}
                    technicalLtr
                    required
                    value={extensionsInput}
                    onChange={e => setExtensionsInput(e.target.value)}
                    placeholder=".shtml .stm"
                  />
                )}
              </Field>
              <div className="flex justify-end gap-3 pt-2">
                <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={saving}>{t('common.cancel')}</Button>
                <Button type="submit" variant="primary" loading={saving} disabled={!data?.capabilities.canSave}>
                  {translate(locale, 'xpanelOps.advanced.addHandler')}
                </Button>
              </div>
            </Form>
          </Dialog>
        </div>
      )}
    </OpsPageShell>
  )
}

// =============================================================================
// 6. MIME Types (/advanced/mime-types)
// =============================================================================

interface MimeTypeEntry {
  readonly type: string
  readonly extensions: readonly string[]
}

export function MimeTypesPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()
  const {
    domains,
    domainsLoading,
    domainsError,
    reloadDomains,
    selectedDomainId,
    setSelectedDomainId,
    data,
    loading,
    error,
    load,
  } = useDomainDirective<{ readonly entries: readonly MimeTypeEntry[] }>('mime-types')

  const [mimeType, setMimeType] = useState('image/webp')
  const [extensionsInput, setExtensionsInput] = useState('.webp')
  const [saving, setSaving] = useState(false)
  const [createOpen, setCreateOpen] = useState(false)

  const entries = data?.model.entries ?? []

  const saveEntries = async (nextEntries: readonly MimeTypeEntry[]): Promise<boolean> => {
    if (!data || !selectedDomainId) return false
    setSaving(true)
    try {
      await apiPut(`/api/domains/${encodeURIComponent(selectedDomainId)}/web-directives/mime-types`, {
        expectedRevision: data.document.revision,
        model: { entries: nextEntries },
      })
      pushToast({ tone: 'ok', title: translate(locale, 'xpanelOps.advanced.mimeTypesUpdated') })
      await load()
      return true
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.couldNotSaveMimeTypes'))
      pushToast({ tone: 'bad', title: translate(locale, 'xpanelOps.advanced.saveFailed'), description: formatted.message })
      return false
    } finally {
      setSaving(false)
    }
  }

  const addMime = async () => {
    const cleanType = mimeType.trim()
    const exts = extensionsInput
      .split(/[\s,]+/)
      .map(s => s.trim())
      .filter(Boolean)
      .map(s => (s.startsWith('.') ? s : `.${s}`))
    if (!cleanType || exts.length === 0) return
    const filtered = entries.filter(e => e.type !== cleanType)
    if (await saveEntries([...filtered, { type: cleanType, extensions: exts }])) setCreateOpen(false)
  }

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      loading={domainsLoading || loading}
      skeletonMode="table"
      error={domainsError ? { message: domainsError } : error}
      onRetry={domainsError ? reloadDomains : load}
      primaryAction={{
        label: translate(locale, 'xpanelOps.advanced.addMimeType'),
        icon: <Plus className="size-4" />,
        onClick: () => setCreateOpen(true),
        disabled: !data?.capabilities.canSave,
      }}
    >
      {domains.length === 0 ? (
        <EmptyState icon={<Globe className="size-6" />} title={translate(locale, 'xpanelOps.advanced.noDomainsAvailable')} />
      ) : (
        <>
          <DataTable
            toolbarExtra={<DomainScopeSelect locale={locale} domains={domains} value={selectedDomainId} onValueChange={setSelectedDomainId} />}
            columns={[
              {
                id: 'type',
                header: translate(locale, 'xpanelOps.advanced.mimeType'),
                mobileRole: 'primary',
                cell: r => <TechnicalCode>{r.type}</TechnicalCode>,
              },
              {
                id: 'extensions',
                header: translate(locale, 'xpanelOps.advanced.extensions'),
                mobileRole: 'secondary',
                cell: r => <TechnicalCode>{r.extensions.join(' ')}</TechnicalCode>,
              },
              {
                id: 'actions',
                header: translate(locale, 'xpanelOps.advanced.actions'),
                align: 'end',
                mobileRole: 'actions',
                cell: r => (
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    aria-label={translate(locale, 'xpanelOps.advanced.removeMimeType')}
                    disabled={saving || !data?.capabilities.canSave}
                    onClick={() => void saveEntries(entries.filter(e => e.type !== r.type))}
                  >
                    <Trash2 className="size-4 text-bad" />
                  </Button>
                ),
              },
            ]}
            rows={[...entries]}
            getRowId={r => r.type}
            emptyTitle={error?.message ?? translate(locale, 'xpanelOps.advanced.noCustomMimeTypesConfigured')}
          />
          <Dialog open={createOpen} onOpenChange={setCreateOpen} title={translate(locale, 'xpanelOps.advanced.addMimeType')}>
            <Form
              className="ds-form"
              onSubmit={(e: FormEvent) => {
                e.preventDefault()
                void addMime()
              }}
            >
              <Field label={translate(locale, 'xpanelOps.advanced.mimeType')} required>
                {fieldProps => (
                  <Input
                    id={fieldProps.id}
                    aria-describedby={fieldProps.describedBy}
                    technicalLtr
                    required
                    value={mimeType}
                    onChange={e => setMimeType(e.target.value)}
                    placeholder="application/wasm"
                  />
                )}
              </Field>
              <Field label={translate(locale, 'xpanelOps.advanced.extensions')} required>
                {fieldProps => (
                  <Input
                    id={fieldProps.id}
                    aria-describedby={fieldProps.describedBy}
                    technicalLtr
                    required
                    value={extensionsInput}
                    onChange={e => setExtensionsInput(e.target.value)}
                    placeholder=".wasm"
                  />
                )}
              </Field>
              <div className="flex justify-end gap-3 pt-2">
                <Button variant="secondary" onClick={() => setCreateOpen(false)} disabled={saving}>{t('common.cancel')}</Button>
                <Button type="submit" variant="primary" loading={saving} disabled={!data?.capabilities.canSave}>
                  {translate(locale, 'xpanelOps.advanced.addMimeType')}
                </Button>
              </div>
            </Form>
          </Dialog>
        </>
      )}
    </OpsPageShell>
  )
}

// =============================================================================
// 7. API Shell (/advanced/api-shell)
// =============================================================================

interface ApiShellFn {
  readonly module: string
  readonly fn: string
  readonly method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE' | string
  readonly path: string
  readonly params: readonly string[]
}

interface ApiShellFunctionsResponse {
  readonly surface: string
  readonly command: string
  readonly available: boolean
  readonly functions: readonly ApiShellFn[]
}

interface ApiShellCallResponse {
  readonly request: {
    readonly method: string
    readonly path: string
    readonly query?: unknown
    readonly body?: unknown
  }
  readonly status: number
  readonly truncated: boolean
  readonly headers: readonly (readonly [string, string])[]
  readonly json: unknown
  readonly raw: string
}

interface FallbackDeveloperResponse {
  readonly available: boolean
  readonly operations?: readonly {
    readonly operation: string
    readonly method: string
    readonly path: string
  }[]
}

const NO_SHELL_FNS: readonly ApiShellFn[] = []
const NO_FALLBACK_OPS: readonly { operation: string; method: string; path: string }[] = []

export function ApiShellPage({ surface, section, page }: WorkspacePageProps) {
  const { locale } = useOpsPageMeta(surface, section, page)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    try {
      const res = await apiGet<ApiShellFunctionsResponse>('/api/account/developer/functions', { signal })
      return { useFallback: false, available: res.available, functions: res.functions, fallbackOps: NO_FALLBACK_OPS }
    } catch (err) {
      try {
        const fb = await apiGet<FallbackDeveloperResponse>('/api/account/developer', { signal })
        return { useFallback: true, available: fb.available, functions: NO_SHELL_FNS, fallbackOps: fb.operations ?? NO_FALLBACK_OPS }
      } catch {
        throw err
      }
    }
  })
  const error = loadError ? formatApiError(loadError, translate(locale, 'xpanelOps.advanced.couldNotLoadApiShell')) : null
  const functions = data?.functions ?? NO_SHELL_FNS
  const fallbackOps = data?.fallbackOps ?? NO_FALLBACK_OPS
  const useFallback = data?.useFallback ?? false
  const available = data?.available ?? true

  const [selectedKey, setSelectedKey] = useState('')
  const [paramValues, setParamValues] = useState<Record<string, string>>({})
  const [limitInput, setLimitInput] = useState('25')
  const [calling, setCalling] = useState(false)
  const [callResult, setCallResult] = useState<ApiShellCallResponse | null>(null)
  const [fallbackResult, setFallbackResult] = useState<string | null>(null)

  // The first function is preselected once; later reads keep the user's choice.
  useEffect(() => {
    if (selectedKey || !data) return
    const first = data.useFallback
      ? data.fallbackOps[0]?.operation
      : data.functions[0] && `${data.functions[0].module}::${data.functions[0].fn}`
    if (first) setSelectedKey(first)
  }, [data, selectedKey])

  const selectedFn = useMemo(
    () => functions.find(f => `${f.module}::${f.fn}` === selectedKey) ?? null,
    [functions, selectedKey],
  )

  const executeCall = async () => {
    setCalling(true)
    setCallResult(null)
    setFallbackResult(null)
    try {
      if (useFallback) {
        const res = await apiPost<unknown>('/api/account/developer', {
          operation: selectedKey,
        })
        setFallbackResult(JSON.stringify(res, null, 2))
        return
      }
      if (!selectedFn) return
      const cleanParams: Record<string, string> = {}
      for (const p of selectedFn.params) {
        const val = paramValues[p]
        if (val !== undefined && val !== '') cleanParams[p] = val
      }
      const parsedLimit = Number(limitInput)
      const res = await apiPost<ApiShellCallResponse>('/api/account/developer/call', {
        module: selectedFn.module,
        fn: selectedFn.fn,
        params: cleanParams,
        ...(selectedFn.method === 'GET' && Number.isFinite(parsedLimit) && parsedLimit > 0
          ? { shape: { start: 0, limit: parsedLimit, filters: [], sorts: [], columns: [] } }
          : {}),
      })
      setCallResult(res)
    } catch (err) {
      const formatted = formatApiError(err, translate(locale, 'xpanelOps.advanced.apiCallFailed'))
      pushToast({ tone: 'bad', title: translate(locale, 'xpanelOps.advanced.requestFailed'), description: formatted.message })
    } finally {
      setCalling(false)
    }
  }

  return (
    <OpsPageShell
      surface={surface}
      section={section}
      page={page}
      capability={available ? 'verified' : 'host-gated'}
      loading={loading}
      error={error}
      onRetry={load}
      secondaryActions={[
        {
          id: 'open-openapi',
          label: translate(locale, 'xpanelOps.advanced.openapiSpec'),
          icon: <Code2 className="size-4" />,
          onSelect: () => {
            window.open('/api/account/developer/openapi', '_blank', 'noopener,noreferrer')
          },
        },
        {
          id: 'refresh-api-shell',
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => void load(),
        },
      ]}
    >
      <div className="space-y-6">
        <Card>
          <CardHeader
            title={translate(locale, 'xpanelOps.advanced.authorizedApiExplorer')}
            subtitle={translate(locale, 'xpanelOps.advanced.executesSessionauthorizedCallsUnderAccount')}
            actions={
              <Button
                size="sm"
                variant="primary"
                loading={calling}
                disabled={!available || !selectedKey}
                onClick={() => void executeCall()}
              >
                <Send className="size-4" />
                {translate(locale, 'xpanelOps.advanced.execute')}
              </Button>
            }
          />
          <CardBody>
            {useFallback ? (
              <Field label={translate(locale, 'xpanelOps.advanced.operation')}>
                {fieldProps => (
                  <Select
                    id={fieldProps.id}
                    ariaDescribedBy={fieldProps.describedBy}
                    value={selectedKey}
                    onValueChange={setSelectedKey}
                    options={fallbackOps.map(op => ({
                      value: op.operation,
                      label: `${op.method} ${op.path} (${op.operation})`,
                    }))}
                  />
                )}
              </Field>
            ) : (
              <div className="space-y-4">
                <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                  <div className="md:col-span-2">
                    <Field label={translate(locale, 'xpanelOps.advanced.apiFunction')}>
                      {fieldProps => (
                        <Select
                          id={fieldProps.id}
                          ariaDescribedBy={fieldProps.describedBy}
                          value={selectedKey}
                          onValueChange={v => {
                            setSelectedKey(v)
                            setParamValues({})
                          }}
                          options={functions.map(f => ({
                            value: `${f.module}::${f.fn}`,
                            label: `${f.module}.${f.fn} — ${f.method} ${f.path}`,
                          }))}
                        />
                      )}
                    </Field>
                  </div>
                  {selectedFn?.method === 'GET' && (
                    <Field label={translate(locale, 'xpanelOps.advanced.rowLimit')}>
                      {fieldProps => (
                        <Input
                          id={fieldProps.id}
                          aria-describedby={fieldProps.describedBy}
                          technicalLtr
                          type="number"
                          min={1}
                          max={100}
                          value={limitInput}
                          onChange={e => setLimitInput(e.target.value)}
                        />
                      )}
                    </Field>
                  )}
                </div>

                {selectedFn && selectedFn.params.length > 0 && (
                  <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
                    {selectedFn.params.map(p => (
                      <Field key={p} label={p}>
                        {fieldProps => (
                          <Input
                            id={fieldProps.id}
                            aria-describedby={fieldProps.describedBy}
                            technicalLtr
                            value={paramValues[p] ?? ''}
                            onChange={e => setParamValues(prev => ({ ...prev, [p]: e.target.value }))}
                            placeholder={p}
                          />
                        )}
                      </Field>
                    ))}
                  </div>
                )}
              </div>
            )}
          </CardBody>
        </Card>

        {callResult && (
          <Card>
            <CardHeader
              title={translate(locale, 'xpanelOps.advanced.responsePayload')}
              actions={
                <div className="flex items-center gap-2">
                  <TechnicalCode>{`${callResult.request.method} ${callResult.request.path}`}</TechnicalCode>
                  <StatusBadge
                    tone={callResult.status >= 200 && callResult.status < 300 ? 'ok' : 'warn'}
                    label={`HTTP ${callResult.status}`}
                  />
                  {callResult.truncated && <StatusBadge tone="warn" label={translate(locale, 'xpanelOps.advanced.truncated')} />}
                </div>
              }
            />
            <CardBody>
              <textarea
                dir="ltr"
                readOnly
                rows={14}
                aria-label={translate(locale, 'xpanelOps.advanced.apiResponsePayload')}
                className="ds-input font-mono text-[13px]"
                value={callResult.json !== undefined ? JSON.stringify(callResult.json, null, 2) : callResult.raw}
              />
            </CardBody>
          </Card>
        )}

        {fallbackResult && (
          <Card>
            <CardHeader
              title={translate(locale, 'xpanelOps.advanced.responsePayload')}
              actions={<Activity className="size-4 text-accent" />}
            />
            <CardBody>
              <textarea
                dir="ltr"
                readOnly
                rows={12}
                aria-label={translate(locale, 'xpanelOps.advanced.apiResponsePayload')}
                className="ds-input font-mono text-[13px]"
                value={fallbackResult}
              />
            </CardBody>
          </Card>
        )}
      </div>
    </OpsPageShell>
  )
}
