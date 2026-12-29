import { CheckCircle2, ExternalLink, RefreshCw, RotateCcw, ShieldCheck, XCircle } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/index.ts'
import { Columns } from '../../../components/Columns.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveFormNotice } from '../../../components/LiveFormNotice.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { Skeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { Tabs } from '../../../components/Tabs.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { formatDuration, formatNumber } from '../../../lib/formatters.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { partialResult } from '../../../lib/partial-result.ts'
import { DbServicePanel } from './db-service-panel.tsx'
import {
  ApiErrorBanner,
  FactGrid,
  parseActionFailure,
  parseApiFailure,
  ServiceStateBadge,
  stateTone,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface WebClientPayload {
  readonly client: 'phpmyadmin'
  readonly installed: boolean | null
  readonly signon: { readonly state: string; readonly reason: string | null }
  readonly ticketSeconds: number
  readonly sessionSeconds: number
  readonly phppgadmin?: boolean | null
}

interface PmaAccessPayload {
  readonly revision: string
  readonly state: 'read' | 'invalid'
  readonly publicAccess: boolean
  readonly httpPort: number | null
  readonly httpsPort: number | null
  readonly phpVersion: string | null
  readonly basicAuthUser: string | null
  readonly host?: {
    readonly installed?: boolean
    readonly phpVersions?: readonly string[]
    readonly allowedPorts?: readonly number[] | null
  }
  /** Whether this server's xPanel publishes phpMyAdmin, so its access settings can be saved. */
  readonly actions: { readonly save: boolean }
}

export function PhpMyAdminPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [basicAuthPassword, setBasicAuthPassword] = useState('')

  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [clientRes, accessRes] = await Promise.allSettled([
        apiGet<WebClientPayload>('/api/server/databases/web-clients', { signal }),
        apiGet<PmaAccessPayload>('/api/server/databases/phpmyadmin-access', { signal }),
      ])
      if (clientRes.status === 'rejected') throw clientRes.reason
      return {
        webClient: clientRes.value,
        access: accessRes.status === 'fulfilled' ? accessRes.value : null,
        partFailure: accessRes.status === 'rejected' ? (accessRes.reason as unknown) : null,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const webClient = data?.webClient ?? null
  const access = data?.access ?? null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const partError = data?.partFailure ? parseApiFailure(data.partFailure, locale) : null
  const load = async () => {
    setError(null)
    await reload()
  }

  const savedAccess = useMemo(
    () =>
      access
        ? {
            publicAccess: access.publicAccess,
            httpPort: access.httpPort === null ? '' : String(access.httpPort),
            httpsPort: access.httpsPort === null ? '' : String(access.httpsPort),
            phpVersion: access.phpVersion ?? '',
            basicAuthUser: access.basicAuthUser ?? '',
            revision: access.revision,
          }
        : null,
    [access],
  )
  const accessForm = useLiveForm(savedAccess, {
    publicAccess: false,
    httpPort: '',
    httpsPort: '',
    phpVersion: '',
    basicAuthUser: '',
    revision: '',
  })
  const { publicAccess, httpPort, httpsPort, phpVersion, basicAuthUser } = accessForm.values
  const setPublicAccess = (value: boolean) => accessForm.set('publicAccess', value)
  const setHttpPort = (value: string) => accessForm.set('httpPort', value)
  const setHttpsPort = (value: string) => accessForm.set('httpsPort', value)
  const setPhpVersion = (value: string) => accessForm.set('phpVersion', value)
  const setBasicAuthUser = (value: string) => accessForm.set('basicAuthUser', value)

  const openPhpMyAdmin = async () => {
    setBusy(true)
    setError(null)
    try {
      const issued = await apiPost<{ action: string; ticket: string }>(
        '/api/server/databases/web-clients/phpmyadmin/sign-on',
        {},
      )
      const form = document.createElement('form')
      form.method = 'post'
      form.action = issued.action
      form.target = '_blank'
      form.rel = 'noopener noreferrer'
      const input = document.createElement('input')
      input.type = 'hidden'
      input.name = 'ticket'
      input.value = issued.ticket
      form.append(input)
      document.body.append(form)
      try {
        form.submit()
      } finally {
        form.remove()
      }
      pushToast({
        title: translate(locale, 'xwhmSoftware.dbAdmin.phpmyadminOpenedNewTab'),
        description: translate(locale, 'xwhmSoftware.dbAdmin.singleuseLinkExpiresSec', {
          sec: formatDuration(webClient?.ticketSeconds ?? 60, locale),
        }),
        tone: 'ok',
      })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.openPhpmyadmin')))
    } finally {
      setBusy(false)
    }
  }

  const saveAccess = async () => {
    if (!access) return
    setBusy(true)
    setError(null)
    try {
      const updated = await apiPut<PmaAccessPayload & { application?: { status?: string } }>(
        '/api/server/databases/phpmyadmin-access',
        {
          publicAccess,
          httpPort: httpPort.trim() ? Number(httpPort.trim()) : null,
          httpsPort: Number(httpsPort),
          phpVersion: phpVersion || null,
          basicAuthUser: basicAuthUser.trim() || null,
          basicAuthPassword: basicAuthUser.trim() && basicAuthPassword ? basicAuthPassword : null,
          expectedRevision: accessForm.values.revision,
        },
      )
      accessForm.markSaved()
      setBasicAuthPassword('')
      await reload()
      pushToast({
        title:
          updated.application?.status === 'failed'
            ? translate(locale, 'xwhmSoftware.dbAdmin.savedButHostApplyReported')
            : translate(locale, 'xwhmSoftware.dbAdmin.phpmyadminAccessSettingsApplied'),
        tone: updated.application?.status === 'failed' ? 'warn' : 'ok',
      })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.saveAccessSettings')))
    } finally {
      setBusy(false)
    }
  }

  const ssoReady = webClient?.signon.state === 'ready'

  const checks = useMemo(() => {
    const reason = webClient?.signon.reason ?? null
    const items = [
      { keys: ['packages-unread', 'package-missing'], label: translate(locale, 'xwhmSoftware.dbAdmin.phpmyadminPackageInstalled') },
      { keys: ['local-only'], label: translate(locale, 'xwhmSoftware.dbAdmin.publicAccessEnabled') },
      { keys: ['config-missing', 'config-invalid'], label: translate(locale, 'xwhmSoftware.dbAdmin.signonConfigurationValid') },
      { keys: ['bridge-missing', 'bridge-modified'], label: translate(locale, 'xwhmSoftware.dbAdmin.reviewedSignonBridgeInstalled') },
      { keys: ['phpmyadmin-config-missing', 'phpmyadmin-config-modified'], label: translate(locale, 'xwhmSoftware.dbAdmin.phpmyadminSignonConfigInstalled') },
      { keys: ['ticket-directory-unsafe'], label: translate(locale, 'xwhmSoftware.dbAdmin.ticketDirectoryPermissionsVerified') },
      { keys: ['database-admin-unavailable'], label: translate(locale, 'xwhmSoftware.dbAdmin.mariadbAdministrationConnected') },
    ]
    const failIdx = reason === null ? items.length : items.findIndex(item => item.keys.includes(reason))
    return items.map((item, idx) => ({
      label: item.label,
      status: idx < failIdx ? 'ok' : idx === failIdx ? 'bad' : 'neutral',
    }))
  }, [locale, webClient])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={ssoReady ? 'verified' : webClient?.installed === false ? 'unavailable' : 'host-gated'}
          />
        }
        primaryAction={{
          label: translate(locale, 'xwhmSoftware.dbAdmin.openPhpmyadmin'),
          icon: <ExternalLink className="size-4" />,
          disabled: loading || busy || !ssoReady,
          onClick: () => void openPhpMyAdmin(),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: translate(locale, 'common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void load(),
          },
        ]}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {partError && (
        <ErrorState
          tone="warn"
          title={t('states.partialDataTitle')}
          message={partError.message}
          unknownOutcome={partError.unknownOutcome}
          onRetry={() => void load()}
        />
      )}

      {loading && !webClient ? (
        <Card>
          <Skeleton heightClass="h-40" />
        </Card>
      ) : (
        <div className="space-y-6">
          <div className="grid grid-cols-1 xl:grid-cols-12 gap-6 items-start">
            <Card className="xl:col-span-7">
              <CardHeader title={translate(locale, 'xwhmSoftware.dbAdmin.singleSignonStatus')} />
              <CardBody className="space-y-4">
                <FactGrid
                  columns={2}
                  items={[
                    {
                      id: 'installed',
                      label: translate(locale, 'xwhmSoftware.dbAdmin.phpmyadminPackage'),
                      value: webClient?.installed ? translate(locale, 'xwhmSoftware.dbAdmin.installed') : translate(locale, 'xwhmSoftware.dbAdmin.notInstalled'),
                    },
                    {
                      id: 'signon',
                      label: translate(locale, 'xwhmSoftware.dbAdmin.signonState'),
                      value: <ServiceStateBadge state={webClient?.signon.state ?? 'unavailable'} locale={locale} />,
                    },
                    {
                      id: 'session',
                      label: translate(locale, 'xwhmSoftware.dbAdmin.sessionLength'),
                      value: formatDuration(webClient?.sessionSeconds ?? 1800, locale),
                    },
                    {
                      id: 'ticket',
                      label: translate(locale, 'xwhmSoftware.dbAdmin.linkValidity'),
                      value: formatDuration(webClient?.ticketSeconds ?? 60, locale),
                    },
                    {
                      id: 'pga',
                      label: 'phpPgAdmin',
                      value: webClient?.phppgadmin ? translate(locale, 'xwhmSoftware.dbAdmin.installedAccountscoped') : translate(locale, 'xwhmSoftware.common.notInstalled'),
                    },
                  ]}
                />
              </CardBody>
            </Card>

            <aside className="xl:col-span-5">
              <Card>
                <CardHeader title={translate(locale, 'xwhmSoftware.dbAdmin.signonPrerequisites')} />
                <CardBody>
                  <ol className="p-0 list-none space-y-2">
                    {checks.map(item => (
                      <li key={item.label} className="flex items-center justify-between gap-3 py-1 border-b border-line last:border-b-0">
                        <span className="text-[14px] leading-[22px] text-text">{item.label}</span>
                        {item.status === 'ok' ? (
                          <CheckCircle2 className="size-4 text-ok shrink-0" aria-label={translate(locale, 'xwhmSoftware.dbAdmin.passed')} />
                        ) : item.status === 'bad' ? (
                          <XCircle className="size-4 text-bad shrink-0" aria-label={translate(locale, 'common.failed')} />
                        ) : (
                          <span className="text-[12px] text-muted">—</span>
                        )}
                      </li>
                    ))}
                  </ol>
                  {webClient?.signon.reason === 'local-only' && (
                    <p className="pt-3 text-[13px] leading-(--ds-lh-13) text-text-2">{translate(locale, 'xwhmSoftware.dbAdmin.turnOnListenerToOpen')}</p>
                  )}
                </CardBody>
              </Card>
            </aside>
          </div>

          <Card>
            <CardHeader
              title={translate(locale, 'xwhmSoftware.dbAdmin.publicListenerBasicAuth')}
              subtitle={translate(locale, 'xwhmSoftware.dbAdmin.keepPublicAccessOffRestrict')}
            />
            <CardBody className="space-y-4">
              <LiveFormNotice form={accessForm} />
              <div className="grid grid-cols-1 sm:grid-cols-2 @min-[50rem]/page:grid-cols-3 gap-4">
                <div className="flex items-end">
                  <Switch
                    checked={publicAccess}
                    onCheckedChange={setPublicAccess}
                    disabled={busy || !access?.host?.installed || !access?.actions.save}
                    label={translate(locale, 'xwhmSoftware.dbAdmin.enablePublicPhpmyadminListener')}
                  />
                </div>
                <Field label={translate(locale, 'xwhmSoftware.dbAdmin.httpsPort')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      technicalLtr
                      value={httpsPort}
                      onChange={e => setHttpsPort(e.target.value)}
                      disabled={busy || !access?.host?.installed || !access?.actions.save}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.dbAdmin.httpPortOptional')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="number"
                      technicalLtr
                      value={httpPort}
                      onChange={e => setHttpPort(e.target.value)}
                      disabled={busy || !access?.host?.installed || !access?.actions.save}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.dbAdmin.phpfpmVersion')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={phpVersion}
                      onValueChange={setPhpVersion}
                      disabled={busy || !access?.host?.installed || !access?.actions.save}
                      options={[
                        { value: '', label: translate(locale, 'xwhmSoftware.dbAdmin.newestAvailable') },
                        ...(access?.host?.phpVersions ?? []).map(v => ({ value: v, label: `PHP ${v}` })),
                      ]}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.dbAdmin.basicAuthUsernameOptional')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      technicalLtr
                      value={basicAuthUser}
                      onChange={e => setBasicAuthUser(e.target.value)}
                      disabled={busy || !access?.host?.installed || !access?.actions.save}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmSoftware.dbAdmin.basicAuthPassword')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="password"
                      allowPasswordToggle
                      technicalLtr
                      value={basicAuthPassword}
                      onChange={e => setBasicAuthPassword(e.target.value)}
                      disabled={busy || !access?.host?.installed || !access?.actions.save}
                      autoComplete="new-password"
                      onGenerate={setBasicAuthPassword}
                    />
                  )}
                </Field>
              </div>
              {access && !access.actions.save && (
                <p role="note" className="text-sm text-muted">
                  {translate(locale, 'xwhmSoftware.dbAdmin.xpanelDoesNotPublishPhpmyadmin')}
                </p>
              )}
              <Button
                size="sm"
                variant="primary"
                disabled={busy || !access || !access.host?.installed || !access.actions.save}
                onClick={() => void saveAccess()}
              >
                {translate(locale, 'xwhmSoftware.dbAdmin.saveAccessSettings')}
              </Button>
            </CardBody>
          </Card>
        </div>
      )}
    </div>
  )
}

interface TuningView {
  readonly engine: 'mariadb'
  readonly state: 'read' | 'partial' | 'unavailable'
  readonly observedAt: string | null
  readonly version: string | null
  readonly variables: Record<string, number | 'ON' | 'OFF'> | null
  readonly status: Record<string, number> | null
  readonly plan: {
    readonly state: 'ready' | 'unavailable'
    readonly checks: readonly {
      readonly id: string
      readonly state: 'review' | 'observe' | 'unavailable'
      readonly evidence: readonly { readonly name: string; readonly value: number | string }[]
      readonly next: string
    }[]
  }
  readonly capabilities: { readonly apply: boolean }
  readonly dropIn: {
    readonly path: string
    readonly present: boolean
    readonly revision: string
    readonly content: string | null
    readonly rollbackAvailable: boolean
  }
}

/** Rows of two equal cards. */
const inPairs = <T,>(items: readonly T[]) => items.flatMap((_, i) => (i % 2 ? [] : [items.slice(i, i + 2)]))

const TUNING_FIELDS = [
  'innodb_buffer_pool_size',
  'max_connections',
  'tmp_table_size',
  'max_heap_table_size',
  'table_open_cache',
  'thread_cache_size',
  'innodb_log_file_size',
  'query_cache_type',
  'slow_query_log',
  'long_query_time',
] as const

export function DatabaseTuningPage(props: WorkspacePageProps) {
  const { locale, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)
  const [diffText, setDiffText] = useState<string | null>(null)
  const [confirmMode, setConfirmMode] = useState<'apply' | 'rollback' | null>(null)

  const { data: view, loading, error: loadError, reload } = useLiveResource(
    (signal) => apiGet<TuningView>('/api/server/databases/tuning', { signal }),
    { topics: ['state', 'job', 'host:services'] },
  )
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const load = async () => {
    setError(null)
    await reload()
  }

  const savedTuning = useMemo(() => {
    if (!view) return null
    const nextView = view
    const parsed: Record<string, string> = {}
    if (nextView.dropIn.content) {
      for (const line of nextView.dropIn.content.split(/\r?\n/)) {
        const m = /^([A-Za-z0-9_]+)\s*=\s*([^\s#;]+)$/.exec(line.trim())
        if (m?.[1] && m[2]) parsed[m[1]] = m[2]
      }
    }
    const merged: Record<string, string> = {}
    for (const key of TUNING_FIELDS) {
      if (parsed[key] !== undefined) {
        merged[key] = parsed[key]
      } else if (nextView.variables && nextView.variables[key] !== undefined) {
        const val = nextView.variables[key]
        merged[key] = key === 'slow_query_log' ? (val === 'ON' ? '1' : '0') : String(val)
      } else {
        merged[key] = ''
      }
    }
    return { inputs: merged, revision: nextView.dropIn.revision }
  }, [view])
  const tuningForm = useLiveForm<{ inputs: Record<string, string>; revision: string | null }>(savedTuning, {
    inputs: {},
    revision: null,
  })
  const inputs = tuningForm.values.inputs
  const setInputs = (update: (prev: Record<string, string>) => Record<string, string>) =>
    tuningForm.setValues(current => ({ ...current, inputs: update(current.inputs) }))

  const collectSettings = (): Record<string, number> => {
    const out: Record<string, number> = {}
    for (const key of TUNING_FIELDS) {
      const raw = (inputs[key] ?? '').trim()
      if (!raw) continue
      const num = Number(raw)
      if (Number.isFinite(num)) out[key] = num
    }
    return out
  }

  const runPreview = async () => {
    setBusy(true)
    setError(null)
    try {
      const res = await apiPost<{ diff: string; proposedContent: string; changed: boolean }>(
        '/api/server/databases/tuning/preview',
        { settings: collectSettings() },
      )
      setDiffText(res.changed ? res.diff || res.proposedContent : '')
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.previewDropinButton')))
    } finally {
      setBusy(false)
    }
  }

  const runApply = async () => {
    if (!view) return
    setBusy(true)
    setError(null)
    try {
      await apiPost('/api/server/databases/tuning/apply', {
        settings: collectSettings(),
        expectedRevision: tuningForm.values.revision,
      })
      tuningForm.markSaved()
      pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.tuningDropinAppliedVerified'), tone: 'ok' })
      setDiffText(null)
      await load()
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.applyTuning')))
    } finally {
      setBusy(false)
    }
  }

  const runRollback = async () => {
    if (!view) return
    setBusy(true)
    setError(null)
    try {
      await apiPost('/api/server/databases/tuning/rollback', {
        expectedRevision: view.dropIn.revision,
      })
      pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.tuningDropinRolledBack'), tone: 'ok' })
      setDiffText(null)
      await load()
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.rollBack')))
    } finally {
      setBusy(false)
    }
  }

  const varRows = useMemo(
    () => Object.entries(view?.variables ?? {}).map(([name, val]) => ({ name, value: String(val) })),
    [view],
  )
  const counterRows = useMemo(
    () => Object.entries(view?.status ?? {}).map(([name, val]) => ({ name, value: formatNumber(val, locale) })),
    [view, locale],
  )

  const kvColumns: DataTableColumn<{ name: string; value: string }>[] = useMemo(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.dbAdmin.metricSetting'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'value',
      header: translate(locale, 'xwhmSoftware.dbAdmin.observedValue'),
      numeric: true,
      cell: r => <Bdi className="font-mono tabular-nums">{r.value}</Bdi>,
      mobileRole: 'metric',
    },
  ], [locale])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={view?.state === 'read' ? 'verified' : view?.state === 'partial' ? 'host-gated' : 'unavailable'}
          />
        }
        primaryAction={{
          label: translate(locale, 'xwhmSoftware.dbAdmin.applyTuning'),
          disabled: loading || busy || !view?.capabilities.apply,
          onClick: () => setConfirmMode('apply'),
        }}
        secondaryActions={[
          {
            id: 'preview',
            label: translate(locale, 'xwhmSoftware.dbAdmin.previewDropin'),
            disabled: loading || busy || !view?.capabilities.apply,
            onSelect: () => void runPreview(),
          },
          {
            id: 'rollback',
            label: translate(locale, 'xwhmSoftware.dbAdmin.rollBack'),
            icon: <RotateCcw className="size-4" />,
            disabled: loading || busy || !view?.dropIn.rollbackAvailable,
            onSelect: () => setConfirmMode('rollback'),
          },
          {
            id: 'refresh',
            label: translate(locale, 'common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void load(),
          },
        ]}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />

      {loading && !view ? (
        <Card>
          <Skeleton heightClass="h-48" />
        </Card>
      ) : (
        <Tabs
          items={[
            {
              value: 'editor',
              label: translate(locale, 'xwhmSoftware.dbAdmin.dropinTuning'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <FactGrid
                      columns={4}
                      items={[
                        { id: 'version', label: translate(locale, 'xwhmSoftware.dbAdmin.mariadbVersion'), value: view?.version ?? '—', technical: Boolean(view?.version) },
                        { id: 'observedAt', label: translate(locale, 'xwhmSoftware.common.observed'), value: <TimestampCell value={view?.observedAt} locale={locale} /> },
                        { id: 'dropIn', label: translate(locale, 'xwhmSoftware.dbAdmin.dropinPath'), value: view?.dropIn.path ?? '—', technical: true },
                        {
                          id: 'rollback',
                          label: translate(locale, 'xwhmSoftware.dbAdmin.rollbackSnapshot'),
                          value: view?.dropIn.rollbackAvailable ? translate(locale, 'xwhmSoftware.dbAdmin.available') : translate(locale, 'xwhmSoftware.dbAdmin.none'),
                        },
                      ]}
                    />
                  </Card>

                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmSoftware.dbAdmin.mariadbParameters95xpaneltuningCnf')}
                      subtitle={translate(locale, 'xwhmSoftware.dbAdmin.validatedMariadbdBeforeReloadAutomatically')}
                    />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={tuningForm} />
                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-4">
                        {TUNING_FIELDS.map(key => (
                          <Field key={key} label={key}>
                            {({ id }) =>
                              key === 'query_cache_type' ? (
                                <Select
                                  id={id}
                                  value={inputs[key] ?? '0'}
                                  onValueChange={val => setInputs(prev => ({ ...prev, [key]: val }))}
                                  disabled={busy || !view?.capabilities.apply}
                                  options={[
                                    { value: '0', label: translate(locale, 'xwhmSoftware.dbAdmin.off0') },
                                    { value: '1', label: translate(locale, 'xwhmSoftware.dbAdmin.1') },
                                    { value: '2', label: translate(locale, 'xwhmSoftware.dbAdmin.demand2') },
                                  ]}
                                />
                              ) : key === 'slow_query_log' ? (
                                <Select
                                  id={id}
                                  value={inputs[key] ?? '0'}
                                  onValueChange={val => setInputs(prev => ({ ...prev, [key]: val }))}
                                  disabled={busy || !view?.capabilities.apply}
                                  options={[
                                    { value: '0', label: translate(locale, 'xwhmSoftware.dbAdmin.off0') },
                                    { value: '1', label: translate(locale, 'xwhmSoftware.dbAdmin.1') },
                                  ]}
                                />
                              ) : (
                                <Input
                                  id={id}
                                  type="number"
                                  step={key === 'long_query_time' ? '0.1' : '1'}
                                  technicalLtr
                                  value={inputs[key] ?? ''}
                                  onChange={e => setInputs(prev => ({ ...prev, [key]: e.target.value }))}
                                  disabled={busy || !view?.capabilities.apply}
                                />
                              )
                            }
                          </Field>
                        ))}
                      </div>

                      <div className="flex flex-wrap gap-2">
                        <Button size="sm" variant="secondary" disabled={busy || !view?.capabilities.apply} onClick={() => void runPreview()}>
                          {translate(locale, 'xwhmSoftware.dbAdmin.previewDropinButton')}
                        </Button>
                        <Button size="sm" variant="primary" disabled={busy || !view?.capabilities.apply} onClick={() => setConfirmMode('apply')}>
                          {translate(locale, 'xwhmSoftware.dbAdmin.applyTuning')}
                        </Button>
                        <Button size="sm" variant="ghost" disabled={busy || !view?.dropIn.rollbackAvailable} onClick={() => setConfirmMode('rollback')}>
                          {translate(locale, 'xwhmSoftware.dbAdmin.rollBack')}
                        </Button>
                      </div>

                      {diffText ? (
                        <CodeBlock title={translate(locale, 'xwhmSoftware.common.dropinPreview')} language="Diff" code={diffText} copyable={false} />
                      ) : diffText === '' ? (
                        <p role="status" className="text-[13px] text-text-2">{translate(locale, 'xwhmSoftware.dbAdmin.noChangesAgainstCurrentDropin')}</p>
                      ) : null}
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'advisory',
              label: translate(locale, 'xwhmSoftware.dbAdmin.advisoryChecks'),
              content: (
                <div className="space-y-6">
                  {inPairs(view?.plan.checks ?? []).map(pair => (
                    <Columns key={pair[0]!.id} peers>
                      {pair.map(check => (
                        <Card key={check.id}>
                          <CardHeader
                            title={stateLabel(locale, check.id)}
                            actions={<StatusBadge tone={stateTone(check.state)} label={stateLabel(locale, check.state)} />}
                          />
                          <CardBody className="space-y-3">
                            <div className="space-y-1">
                              {check.evidence.map(ev => (
                                <div key={ev.name} className="flex items-center justify-between text-[13px]">
                                  <Tech>{ev.name}</Tech>
                                  <Bdi className="font-mono tabular-nums">{String(ev.value)}</Bdi>
                                </div>
                              ))}
                            </div>
                            <p className="text-[13px] text-muted">{stateLabel(locale, check.next)}</p>
                          </CardBody>
                        </Card>
                      ))}
                    </Columns>
                  ))}
                </div>
              ),
            },
            {
              value: 'variables',
              label: translate(locale, 'xwhmSoftware.dbAdmin.variablesCounters'),
              content: (
                <Columns>
                  <DataTable rows={varRows} columns={kvColumns} getRowId={r => r.name} getRowLabel={r => r.name} />
                  <DataTable rows={counterRows} columns={kvColumns} getRowId={r => r.name} getRowLabel={r => r.name} />
                </Columns>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        targetLabel={view?.dropIn.path ?? ''}
        reversible
        open={confirmMode !== null}
        onOpenChange={open => {
          if (!open) setConfirmMode(null)
        }}
        title={
          confirmMode === 'rollback'
            ? translate(locale, 'xwhmSoftware.dbAdmin.rollBackMariadbTuning')
            : translate(locale, 'xwhmSoftware.dbAdmin.applyMariadbTuningDropin')
        }
        description={translate(locale, 'xwhmSoftware.dbAdmin.mariadbMayRestartSitesLose')}
        destructive={confirmMode === 'rollback'}
        confirmLabel={confirmMode === 'rollback' ? translate(locale, 'xwhmSoftware.dbAdmin.rollBack') : translate(locale, 'xwhmSoftware.dbAdmin.applyTuning')}
        onConfirm={confirmMode === 'rollback' ? runRollback : runApply}
      />
    </div>
  )
}

interface DbProfileRow {
  readonly name: string
  readonly host: string
  readonly port: number
  readonly user: string
  readonly description: string
  readonly validation: {
    readonly state: string
    readonly reason: string | null
    readonly version: string | null
  } | null
}

interface DbProfilesPayload {
  readonly active: string
  readonly localProfile: string
  readonly profiles: readonly DbProfileRow[]
}

interface DbServersPayload {
  readonly engines: readonly {
    readonly engine: string
    readonly label: string
    readonly savedDatabases: number
    readonly service: { readonly state: string; readonly unit: string | null } | null
    readonly observed: {
      readonly state: string
      readonly observedAt: string | null
      readonly version: string | null
      readonly variables: { readonly bind_address: string; readonly port: string } | null
    }
  }[]
}

interface DbSettingsPayload {
  readonly revision: string
  readonly state: string
  readonly autotuneLimits: boolean | null
  readonly innodbBufferPoolByRam: boolean | null
}

interface PgToolsPayload {
  readonly installed: boolean | null
  readonly running: boolean
  readonly version: string | null
  readonly accounts: number
  readonly accountsWithoutRole: readonly string[]
  readonly clientFile: string
}

interface RootPasswordState {
  readonly clientFile: { readonly path: string; readonly state: string }
  readonly mariadb: string
}

export function DatabaseServersPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useWhmPageMeta(props)
  const { pushToast } = useToast()

  const [busy, setBusy] = useState(false)
  const [actionError, setError] = useState<ParsedApiFailure | null>(null)

  const { data, loading, error: loadError, reload } = useLiveResource(
    async (signal) => {
      const [srv, prof, cfg, pg, rootPwd] = await Promise.allSettled([
        apiGet<DbServersPayload>('/api/server/databases/servers', { signal }),
        apiGet<DbProfilesPayload>('/api/server/db-profiles', { signal }),
        apiGet<DbSettingsPayload>('/api/server/databases/settings', { signal }),
        apiGet<PgToolsPayload>('/api/server/databases/postgresql', { signal }),
        apiGet<RootPasswordState>('/api/server/databases/root-password', { signal }),
      ])
      if (srv.status === 'rejected') throw srv.reason
      const value = <T,>(r: PromiseSettledResult<T>) => (r.status === 'fulfilled' ? r.value : null)
      return {
        servers: srv.value,
        profiles: value(prof),
        dbSettings: value(cfg),
        pgTools: value(pg),
        rootPwdState: value(rootPwd),
        partFailure: [prof, cfg, pg, rootPwd].find(r => r.status === 'rejected')?.reason as unknown,
      }
    },
    { topics: ['state', 'job', 'host:services'] },
  )
  const servers = data?.servers ?? null
  const profiles = data?.profiles ?? null
  const dbSettings = data?.dbSettings ?? null
  const pgTools = data?.pgTools ?? null
  const rootPwdState = data?.rootPwdState ?? null
  const error = actionError ?? (loadError ? parseApiFailure(loadError, locale) : null)
  const partError = data?.partFailure ? parseApiFailure(data.partFailure, locale) : null
  const load = async () => {
    setError(null)
    await reload()
  }

  // Profile form state
  const [editingProfile, setEditingProfile] = useState<string | null>(null)
  const [profName, setProfName] = useState('')
  const [profHost, setProfHost] = useState('')
  const [profPort, setProfPort] = useState('3306')
  const [profUser, setProfUser] = useState('')
  const [profPass, setProfPass] = useState('')
  const [profDesc, setProfDesc] = useState('')
  const [profCa, setProfCa] = useState('')

  // MariaDB settings
  const savedDbSettings = useMemo(
    () =>
      dbSettings
        ? {
            autotuneLimits: dbSettings.autotuneLimits === true,
            innodbByRam: dbSettings.innodbBufferPoolByRam === true,
            revision: dbSettings.revision,
          }
        : null,
    [dbSettings],
  )
  const dbSettingsForm = useLiveForm(savedDbSettings, { autotuneLimits: false, innodbByRam: false, revision: '' })
  const { autotuneLimits, innodbByRam } = dbSettingsForm.values
  const setAutotuneLimits = (value: boolean) => dbSettingsForm.set('autotuneLimits', value)
  const setInnodbByRam = (value: boolean) => dbSettingsForm.set('innodbByRam', value)

  // Passwords
  const [rootNewPwd, setRootNewPwd] = useState('')
  const [rootConfirmPwd, setRootConfirmPwd] = useState('')
  const [pgRolePassword, setPgRolePassword] = useState('')
  const [pgRoleConfirm, setPgRoleConfirm] = useState('')

  const [confirmAction, setConfirmAction] = useState<{
    readonly title: string
    readonly description: string
    readonly targetLabel: string
    readonly reversible: boolean
    readonly destructive?: boolean
    readonly onConfirm: () => Promise<void>
  } | null>(null)

  const runChange = useCallback(
    async (work: () => Promise<void>) => {
      setBusy(true)
      setError(null)
      try {
        await work()
      } catch (err) {
        setError(parseActionFailure(err, locale))
      } finally {
        setBusy(false)
      }
    },
    [locale],
  )

  const saveProfile = async () => {
    setBusy(true)
    setError(null)
    try {
      const body = {
        name: profName.trim(),
        host: profHost.trim().toLowerCase(),
        port: Number(profPort),
        user: profUser.trim(),
        password: profPass || null,
        description: profDesc.trim(),
        ca: profCa.trim() || null,
      }
      if (editingProfile) {
        await apiPut<DbProfilesPayload>(`/api/server/db-profiles/${encodeURIComponent(editingProfile)}`, body)
      } else {
        await apiPost<DbProfilesPayload>('/api/server/db-profiles', body)
      }
      await reload()
      setEditingProfile(null)
      setProfName('')
      setProfHost('')
      setProfPort('3306')
      setProfUser('')
      setProfPass('')
      setProfDesc('')
      setProfCa('')
      pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.serverProfileSaved'), tone: 'ok' })
    } catch (err) {
      setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.saveProfile')))
    } finally {
      setBusy(false)
    }
  }

  const profileColumns = useMemo<DataTableColumn<DbProfileRow>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xwhmSoftware.dbAdmin.profile'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'endpoint',
      header: translate(locale, 'xwhmSoftware.dbAdmin.server'),
      cell: row => <Tech>{`${row.host}:${row.port}`}</Tech>,
      mobileRole: 'secondary',
    },
    {
      id: 'user',
      header: translate(locale, 'xwhmSoftware.common.user'),
      cell: row => <Tech>{row.user}</Tech>,
    },
    {
      id: 'state',
      header: translate(locale, 'xwhmSoftware.common.state'),
      cell: row =>
        profiles?.active === row.name ? (
          <StatusBadge tone="ok" label={translate(locale, 'common.active')} />
        ) : (
          <StatusBadge tone="neutral" label={translate(locale, 'xwhmSoftware.dbAdmin.saved')} />
        ),
      mobileRole: 'metric',
    },
    {
      id: 'validation',
      header: translate(locale, 'xwhmSoftware.dbAdmin.validation'),
      cell: row =>
        !row.validation ? (
          <span className="text-muted">
            {translate(locale, row.name === profiles?.localProfile ? 'xwhmSoftware.dbAdmin.localNeedsNoValidation' : 'xwhmSoftware.dbAdmin.notValidated')}
          </span>
        ) : (
          <StatusBadge
            tone={stateTone(row.validation.state)}
            label={row.validation.version ? `${stateLabel(locale, row.validation.state)} (${row.validation.version})` : stateLabel(locale, row.validation.state)}
          />
        ),
    },
  ], [locale, profiles])

  const isActive = (row: DbProfileRow) => profiles?.active === row.name
  const isLocal = (row: DbProfileRow) => row.name === profiles?.localProfile

  const profileActions: readonly RowAction<DbProfileRow>[] = [
    {
      id: 'activate',
      action: row => (
        <Button
          size="sm"
          variant="primary"
          disabled={busy || isActive(row)}
          onClick={() =>
            void runChange(async () => {
              const activate = async (name: string) => {
                await apiPost<DbProfilesPayload>(`/api/server/db-profiles/${encodeURIComponent(name)}/activate`, {})
                await reload()
              }
              const previous = profiles?.active
              await activate(row.name)
              pushToast({
                title: translate(locale, 'xwhmSoftware.dbAdmin.activeProfileUpdated'),
                description: translate(locale, 'xwhmSoftware.dbAdmin.newDatabasesCreatedServerExisting'),
                tone: 'ok',
                onUndo: previous ? () => activate(previous) : undefined,
              })
            })
          }
        >
          {translate(locale, 'xwhmSoftware.dbAdmin.activate')}
        </Button>
      ),
    },
    {
      id: 'validate',
      action: row => !isLocal(row) && (
        <Button
          size="sm"
          variant="secondary"
          disabled={busy}
          onClick={async () => {
            setBusy(true)
            setError(null)
            try {
              await apiPost<DbProfilesPayload>(
                `/api/server/db-profiles/${encodeURIComponent(row.name)}/validate`,
                {},
              )
              await reload()
              pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.profileValidated'), tone: 'ok' })
            } catch (err) {
              setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.validate')))
            } finally {
              setBusy(false)
            }
          }}
        >
          {translate(locale, 'xwhmSoftware.dbAdmin.validate')}
        </Button>
      ),
    },
    {
      id: 'edit',
      action: row => !isLocal(row) && (
        <Button
          size="sm"
          variant="ghost"
          disabled={busy || isActive(row)}
          onClick={() => {
            setEditingProfile(row.name)
            setProfName(row.name)
            setProfHost(row.host)
            setProfPort(String(row.port))
            setProfUser(row.user)
            setProfDesc(row.description)
            setProfPass('')
            setProfCa('')
          }}
        >
          {translate(locale, 'common.edit')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => !isLocal(row) && (
        <Button
          size="sm"
          variant="danger"
          disabled={busy || isActive(row)}
          onClick={() =>
            setConfirmAction({
              title: translate(locale, 'xwhmSoftware.dbAdmin.deleteProfileName', { name: row.name }),
              description: translate(locale, 'xwhmSoftware.dbAdmin.savedAddressPasswordDeletedDatabases'),
              targetLabel: row.name,
              reversible: false,
              destructive: true,
              onConfirm: async () => {
                await apiDelete<DbProfilesPayload>(
                  `/api/server/db-profiles/${encodeURIComponent(row.name)}`,
                )
                await reload()
                pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.profileDeleted'), tone: 'ok' })
              },
            })
          }
        >
          {translate(locale, 'common.delete')}
        </Button>
      ),
    },
  ]

  const allProfiles = useMemo<DbProfileRow[]>(() => {
    if (!profiles) return []
    const localRow: DbProfileRow = {
      name: profiles.localProfile,
      host: 'localhost',
      port: 3306,
      user: 'root',
      description: translate(locale, 'xwhmSoftware.dbAdmin.serverDescription'),
      validation: null,
    }
    return [localRow, ...profiles.profiles]
  }, [locale, profiles])

  const engine = servers?.engines[0]

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          <LiveReadState
            state={engine?.observed.state === 'read' ? 'verified' : engine?.observed.state === 'partial' ? 'host-gated' : 'unavailable'}
          />
        }
        primaryAction={{
          label: translate(locale, 'common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading || busy,
          onClick: () => void load(),
        }}
      />

      <ApiErrorBanner error={error} onRetry={() => void load()} locale={locale} />
      {partError && (
        <ErrorState
          tone="warn"
          title={t('states.partialDataTitle')}
          message={partError.message}
          unknownOutcome={partError.unknownOutcome}
          onRetry={() => void load()}
        />
      )}

      {loading && !servers ? (
        <Card>
          <Skeleton heightClass="h-48" />
        </Card>
      ) : (
        <Tabs
          items={[
            {
              value: 'profiles',
              label: translate(locale, 'xwhmSoftware.dbAdmin.serverProfiles'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={allProfiles}
                    columns={profileColumns}
                    rowActions={profileActions}
                    getRowId={r => r.name}
                    getRowLabel={r => r.name}
                    searchable={false}
                  />

                  {engine && (
                    <Card>
                      <CardHeader title={translate(locale, 'xwhmSoftware.dbAdmin.activeMariadbServer')} />
                      <CardBody>
                        <FactGrid
                          columns={4}
                          items={[
                            { id: 'svc', label: translate(locale, 'xwhmSoftware.common.service'), value: <ServiceStateBadge state={engine.service?.state} locale={locale} /> },
                            { id: 'ver', label: translate(locale, 'xwhmSoftware.common.version'), value: engine.observed.version ?? '—', technical: Boolean(engine.observed.version) },
                            { id: 'saved', label: translate(locale, 'xwhmSoftware.dbAdmin.savedDatabases'), value: formatNumber(engine.savedDatabases, locale) },
                            {
                              id: 'endpoint',
                              label: translate(locale, 'xwhmSoftware.dbAdmin.bindPort'),
                              value: engine.observed.variables
                                ? `${engine.observed.variables.bind_address}:${engine.observed.variables.port}`
                                : '—',
                              technical: Boolean(engine.observed.variables),
                            },
                          ]}
                        />
                      </CardBody>
                    </Card>
                  )}

                  <Card>
                    <CardHeader
                      title={
                        editingProfile
                          ? translate(locale, 'xwhmSoftware.dbAdmin.editProfileName', { name: editingProfile })
                          : translate(locale, 'xwhmSoftware.dbAdmin.addRemoteMariadbProfile')
                      }
                      actions={
                        editingProfile ? (
                          <Button size="sm" variant="ghost" onClick={() => { setEditingProfile(null); setProfName('') }}>
                            {translate(locale, 'xwhmSoftware.dbAdmin.cancelEdit')}
                          </Button>
                        ) : null
                      }
                    />
                    <CardBody className="space-y-4">
                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
                        <Field label={translate(locale, 'xwhmSoftware.dbAdmin.profileName')}>
                          {({ id }) => <Input id={id} technicalLtr value={profName} onChange={e => setProfName(e.target.value)} disabled={busy || Boolean(editingProfile)} />}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.dbAdmin.serverHost')}>
                          {({ id }) => <Input id={id} technicalLtr value={profHost} onChange={e => setProfHost(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.common.port')}>
                          {({ id }) => <Input id={id} type="number" technicalLtr value={profPort} onChange={e => setProfPort(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.common.adminUser')}>
                          {({ id }) => <Input id={id} technicalLtr value={profUser} onChange={e => setProfUser(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.common.password')}>
                          {({ id }) => <Input id={id} type="password" allowPasswordToggle technicalLtr value={profPass} onChange={e => setProfPass(e.target.value)} disabled={busy} autoComplete="new-password" />}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.common.description')}>
                          {({ id }) => <Input id={id} value={profDesc} onChange={e => setProfDesc(e.target.value)} disabled={busy} />}
                        </Field>
                      </div>
                      <Field label={translate(locale, 'xwhmSoftware.dbAdmin.tlsCaCertificatePem')}>
                        {({ id }) => (
                          <textarea
                            id={id}
                            dir="ltr"
                            rows={4}
                            value={profCa}
                            onChange={e => setProfCa(e.target.value)}
                            disabled={busy}
                            className="ds-input font-mono text-[13px] leading-[20px]"
                          />
                        )}
                      </Field>
                      <Button size="sm" variant="primary" disabled={busy || !profName.trim() || !profHost.trim() || !profUser.trim()} onClick={() => void saveProfile()}>
                        {translate(locale, 'xwhmSoftware.dbAdmin.saveProfile')}
                      </Button>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'mariadb-tools',
              label: translate(locale, 'xwhmSoftware.dbAdmin.mariadbSetupRootPassword'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader title={translate(locale, 'xwhmSoftware.dbAdmin.mariadbTweakSettings')} />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={dbSettingsForm} />
                      <div className="flex flex-wrap gap-x-8 gap-y-2">
                        <Switch
                          className="max-sm:w-full"
                          checked={autotuneLimits}
                          onCheckedChange={setAutotuneLimits}
                          disabled={busy || !dbSettings}
                          label={translate(locale, 'xwhmSoftware.dbAdmin.setOpenFilesLimitMax')}
                        />
                        <Switch
                          className="max-sm:w-full"
                          checked={innodbByRam}
                          onCheckedChange={setInnodbByRam}
                          disabled={busy || !dbSettings}
                          label={translate(locale, 'xwhmSoftware.dbAdmin.sizeInnodbBufferPoolServer')}
                        />
                      </div>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy || !dbSettings}
                        onClick={() =>
                          setConfirmAction({
                            title: translate(locale, 'xwhmSoftware.dbAdmin.applyMariadbSettings'),
                            description: translate(locale, 'xwhmSoftware.dbAdmin.configurationChangedMariadbRestartsSites'),
                            targetLabel: 'MariaDB',
                            reversible: true,
                            onConfirm: async () => {
                              if (!dbSettings) return
                              await apiPut<DbSettingsPayload>('/api/server/databases/settings', {
                                autotuneLimits,
                                innodbBufferPoolByRam: innodbByRam,
                                expectedRevision: dbSettingsForm.values.revision,
                              })
                              dbSettingsForm.markSaved()
                              await reload()
                              pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.databaseSettingsSaved'), tone: 'ok' })
                            },
                          })
                        }
                      >
                        {translate(locale, 'xwhmSoftware.common.saveSettings')}
                      </Button>
                    </CardBody>
                  </Card>

                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmSoftware.dbAdmin.mariadbRootPassword')}
                      actions={
                        rootPwdState ? (
                          <StatusBadge
                            tone={stateTone(rootPwdState.clientFile.state)}
                            label={`${rootPwdState.clientFile.path}: ${stateLabel(locale, rootPwdState.clientFile.state)}`}
                          />
                        ) : null
                      }
                    />
                    <CardBody className="space-y-4">
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={translate(locale, 'xwhmSoftware.common.newPassword')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="password"
                              allowPasswordToggle
                              technicalLtr
                              value={rootNewPwd}
                              onChange={e => setRootNewPwd(e.target.value)}
                              disabled={busy || rootPwdState?.mariadb !== 'connected'}
                              autoComplete="new-password"
                              onGenerate={generated => {
                                setRootNewPwd(generated)
                                setRootConfirmPwd(generated)
                              }}
                            />
                          )}
                        </Field>
                        <Field label={translate(locale, 'xwhmSoftware.dbAdmin.confirmPassword')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="password"
                              allowPasswordToggle
                              technicalLtr
                              value={rootConfirmPwd}
                              onChange={e => setRootConfirmPwd(e.target.value)}
                              disabled={busy || rootPwdState?.mariadb !== 'connected'}
                              autoComplete="new-password"
                            />
                          )}
                        </Field>
                      </div>
                      <Button
                        size="sm"
                        variant="primary"
                        leadingIcon={<ShieldCheck className="size-4" />}
                        disabled={busy || rootPwdState?.mariadb !== 'connected' || rootNewPwd.length < 8 || rootNewPwd !== rootConfirmPwd}
                        onClick={() =>
                          void runChange(async () => {
                            await apiPost('/api/server/databases/root-password', { password: rootNewPwd })
                            setRootNewPwd('')
                            setRootConfirmPwd('')
                            pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.mariadbRootPasswordUpdated'), tone: 'ok' })
                            await load()
                          })
                        }
                      >
                        {translate(locale, 'xwhmSoftware.dbAdmin.changeRootPassword')}
                      </Button>
                    </CardBody>
                  </Card>

                  <DbServicePanel engine="mysql" locale={locale} onChanged={() => void load()} />
                </div>
              ),
            },
            {
              value: 'postgresql',
              label: 'PostgreSQL',
              content: (
                <div className="space-y-6">
                  {pgTools && (
                    <Card>
                      <CardHeader title={translate(locale, 'xwhmSoftware.dbAdmin.postgresqlAccountProvisioningAdminPassword')} />
                      <CardBody className="space-y-4">
                        <FactGrid
                          columns={3}
                          items={[
                            {
                              id: 'pg-state',
                              label: translate(locale, 'xwhmSoftware.common.service'),
                              value: <ServiceStateBadge state={pgTools.installed ? (pgTools.running ? 'running' : 'stopped') : 'not-installed'} locale={locale} />,
                            },
                            { id: 'pg-ver', label: translate(locale, 'xwhmSoftware.common.version'), value: pgTools.version ?? '—', technical: Boolean(pgTools.version) },
                            {
                              id: 'pg-missing',
                              label: translate(locale, 'xwhmSoftware.dbAdmin.accountsWithoutRole'),
                              value: formatNumber(pgTools.accountsWithoutRole.length, locale),
                            },
                          ]}
                        />
                        <div className="flex flex-wrap items-end gap-4 pt-2">
                          <Button
                            size="sm"
                            variant="secondary"
                            disabled={busy || !pgTools.running || pgTools.accountsWithoutRole.length === 0}
                            onClick={async () => {
                              setBusy(true)
                              setError(null)
                              try {
                                const res = await apiPost<{ created: readonly string[]; failed: readonly string[] }>(
                                  '/api/server/databases/postgresql/roles',
                                  {},
                                )
                                pushToast(partialResult(locale, {
                                  title: translate(locale, 'xwhmSoftware.dbAdmin.createdNRoles', { n: res.created.length }),
                                  failed: res.failed,
                                }))
                                await load()
                              } catch (err) {
                                setError(parseActionFailure(err, locale, translate(locale, 'xwhmSoftware.dbAdmin.createMissingRoles')))
                              } finally {
                                setBusy(false)
                              }
                            }}
                          >
                            {translate(locale, 'xwhmSoftware.dbAdmin.createMissingRoles')}
                          </Button>
                        </div>

                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 pt-2">
                          <Field label={translate(locale, 'xwhmSoftware.dbAdmin.newPostgresAdminPassword')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="password"
                                allowPasswordToggle
                                technicalLtr
                                value={pgRolePassword}
                                onChange={e => setPgRolePassword(e.target.value)}
                                disabled={busy || !pgTools.running}
                                autoComplete="new-password"
                                onGenerate={generated => {
                                  setPgRolePassword(generated)
                                  setPgRoleConfirm(generated)
                                }}
                              />
                            )}
                          </Field>
                          <Field label={translate(locale, 'xwhmSoftware.dbAdmin.confirmPassword')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="password"
                                allowPasswordToggle
                                technicalLtr
                                value={pgRoleConfirm}
                                onChange={e => setPgRoleConfirm(e.target.value)}
                                disabled={busy || !pgTools.running}
                                autoComplete="new-password"
                              />
                            )}
                          </Field>
                        </div>
                        <Button
                          size="sm"
                          variant="primary"
                          disabled={busy || !pgTools.running || pgRolePassword.length < 8 || pgRolePassword !== pgRoleConfirm}
                          onClick={() =>
                            void runChange(async () => {
                              await apiPost('/api/server/databases/postgresql/superuser-password', {
                                password: pgRolePassword,
                              })
                              setPgRolePassword('')
                              setPgRoleConfirm('')
                              pushToast({ title: translate(locale, 'xwhmSoftware.dbAdmin.postgresqlPasswordUpdated'), tone: 'ok' })
                            })
                          }
                        >
                          {translate(locale, 'xwhmSoftware.dbAdmin.changePostgresPassword')}
                        </Button>
                      </CardBody>
                    </Card>
                  )}

                  <DbServicePanel engine="postgresql" locale={locale} onChanged={() => void load()} />
                </div>
              ),
            },
          ]}
        />
      )}

      <ConfirmDialog
        open={confirmAction !== null}
        onOpenChange={open => {
          if (!open) setConfirmAction(null)
        }}
        title={confirmAction?.title ?? ''}
        description={confirmAction?.description ?? ''}
        targetLabel={confirmAction?.targetLabel ?? ''}
        reversible={confirmAction?.reversible ?? false}
        destructive={confirmAction?.destructive}
        onConfirm={async () => {
          if (confirmAction) await runChange(confirmAction.onConfirm)
        }}
      />
    </div>
  )
}
