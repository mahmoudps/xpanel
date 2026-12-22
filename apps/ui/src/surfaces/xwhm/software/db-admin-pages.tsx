import { CheckCircle2, ExternalLink, RefreshCw, RotateCcw, ShieldCheck, XCircle } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/index.ts'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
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
import { DbServicePanel } from './db-service-panel.tsx'
import {
  ApiErrorBanner,
  FactGrid,
  parseApiFailure,
  ServiceStateBadge,
  stateTone,
  Tech,
  TimestampCell,
  useWhmPageMeta,
  type ParsedApiFailure,
  type WorkspacePageProps,
} from './shared.tsx'
import { bi, biTpl } from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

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
        title: bi(locale, 'phpMyAdmin opened in a new tab.', 'تم فتح phpMyAdmin في تبويب جديد.'),
        description: biTpl(locale, 'Single-use link expires in {sec}.', 'ينتهي الرابط أحادي الاستخدام خلال {sec}.', {
          sec: formatDuration(webClient?.ticketSeconds ?? 60, locale),
        }),
        tone: 'ok',
      })
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
            ? bi(locale, 'Saved, but host apply reported an error.', 'تم الحفظ، لكن تطبيق الإعدادات على الخادم أبلغ عن خطأ.')
            : bi(locale, 'phpMyAdmin access settings applied.', 'تم حفظ وتطبيق إعدادات الوصول إلى phpMyAdmin.'),
        tone: updated.application?.status === 'failed' ? 'warn' : 'ok',
      })
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

  const ssoReady = webClient?.signon.state === 'ready'

  const checks = useMemo(() => {
    const reason = webClient?.signon.reason ?? null
    const items = [
      { keys: ['packages-unread', 'package-missing'], label: bi(locale, 'phpMyAdmin package installed', 'حزمة phpMyAdmin مثبتة') },
      { keys: ['local-only'], label: bi(locale, 'Public access enabled', 'الوصول العام مفعّل') },
      { keys: ['config-missing', 'config-invalid'], label: bi(locale, 'Sign-on configuration valid', 'إعدادات الدخول الموحد صالحة') },
      { keys: ['bridge-missing', 'bridge-modified'], label: bi(locale, 'Reviewed sign-on bridge installed', 'جسر الدخول الموحد مثبت') },
      { keys: ['phpmyadmin-config-missing', 'phpmyadmin-config-modified'], label: bi(locale, 'phpMyAdmin sign-on config installed', 'ملف ربط phpMyAdmin مثبت') },
      { keys: ['ticket-directory-unsafe'], label: bi(locale, 'Ticket directory permissions verified', 'صلاحيات مجلد التذاكر سليمة') },
      { keys: ['database-admin-unavailable'], label: bi(locale, 'MariaDB administration connected', 'إدارة MariaDB متصلة') },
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
          label: bi(locale, 'Open phpMyAdmin', 'فتح phpMyAdmin'),
          icon: <ExternalLink className="size-4" />,
          disabled: loading || busy || !ssoReady,
          onClick: () => void openPhpMyAdmin(),
        }}
        secondaryActions={[
          {
            id: 'refresh',
            label: bi(locale, 'Refresh', 'تحديث'),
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
              <CardHeader title={bi(locale, 'Single sign-on status', 'حالة الدخول الموحد')} />
              <CardBody className="space-y-4">
                <FactGrid
                  columns={2}
                  items={[
                    {
                      id: 'installed',
                      label: bi(locale, 'phpMyAdmin package', 'حزمة phpMyAdmin'),
                      value: webClient?.installed ? bi(locale, 'Installed', 'مثبتة') : bi(locale, 'Not installed', 'غير مثبتة'),
                    },
                    {
                      id: 'signon',
                      label: bi(locale, 'Sign-on state', 'حالة الجلسة'),
                      value: <ServiceStateBadge state={webClient?.signon.state ?? 'unavailable'} locale={locale} />,
                    },
                    {
                      id: 'session',
                      label: bi(locale, 'Session length', 'مدة الجلسة'),
                      value: formatDuration(webClient?.sessionSeconds ?? 1800, locale),
                    },
                    {
                      id: 'ticket',
                      label: bi(locale, 'Link validity', 'صلاحية الرابط'),
                      value: formatDuration(webClient?.ticketSeconds ?? 60, locale),
                    },
                    {
                      id: 'pga',
                      label: 'phpPgAdmin',
                      value: webClient?.phppgadmin ? bi(locale, 'Installed (account-scoped)', 'مثبت (على مستوى الحساب)') : bi(locale, 'Not installed', 'غير مثبت'),
                    },
                  ]}
                />
              </CardBody>
            </Card>

            <aside className="xl:col-span-5">
              <Card>
                <CardHeader title={bi(locale, 'Sign-on prerequisites', 'متطلبات الدخول الموحد')} />
                <CardBody>
                  <ol className="p-0 list-none space-y-3">
                    {checks.map(item => (
                      <li key={item.label} className="flex items-center justify-between gap-3 py-1 border-b border-line last:border-b-0">
                        <span className="text-[14px] leading-[22px] text-text">{item.label}</span>
                        {item.status === 'ok' ? (
                          <CheckCircle2 className="size-4 text-ok shrink-0" aria-label={bi(locale, 'Passed', 'ناجح')} />
                        ) : item.status === 'bad' ? (
                          <XCircle className="size-4 text-bad shrink-0" aria-label={bi(locale, 'Failed', 'فشل')} />
                        ) : (
                          <span className="text-[12px] text-muted">—</span>
                        )}
                      </li>
                    ))}
                  </ol>
                </CardBody>
              </Card>
            </aside>
          </div>

          <Card>
            <CardHeader
              title={bi(locale, 'Public listener & basic auth', 'الوصول العام والمصادقة الأساسية')}
              subtitle={bi(
                locale,
                'Keep public access off to restrict phpMyAdmin to panel single sign-on.',
                'اترك الوصول العام معطلاً لقصر phpMyAdmin على الدخول الموحد عبر اللوحة.',
              )}
            />
            <CardBody className="space-y-4">
              <LiveFormNotice form={accessForm} />
              <Switch
                checked={publicAccess}
                onCheckedChange={setPublicAccess}
                disabled={busy || !access?.host?.installed || !access?.actions.save}
                label={bi(locale, 'Enable public phpMyAdmin listener', 'تفعيل منفذ الوصول العام لـ phpMyAdmin')}
              />
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
                <Field label={bi(locale, 'HTTPS port', 'منفذ HTTPS')}>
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
                <Field label={bi(locale, 'HTTP port (optional)', 'منفذ HTTP (اختياري)')}>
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
                <Field label={bi(locale, 'PHP-FPM version', 'إصدار PHP-FPM')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={phpVersion}
                      onValueChange={setPhpVersion}
                      disabled={busy || !access?.host?.installed || !access?.actions.save}
                      options={[
                        { value: '', label: bi(locale, 'Newest available', 'الأحدث المتاح') },
                        ...(access?.host?.phpVersions ?? []).map(v => ({ value: v, label: `PHP ${v}` })),
                      ]}
                    />
                  )}
                </Field>
              </div>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={bi(locale, 'Basic auth username (optional)', 'اسم مستخدم المصادقة الأساسية (اختياري)')}>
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
                <Field label={bi(locale, 'Basic auth password', 'كلمة مرور المصادقة الأساسية')}>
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
                  {bi(
                    locale,
                    'xPanel does not publish phpMyAdmin on this server, so these settings are shown only.',
                    'لا ينشر xPanel أداة phpMyAdmin على هذا الخادم، لذا تُعرض هذه الإعدادات للاطلاع فقط.',
                  )}
                </p>
              )}
              <Button
                size="sm"
                variant="primary"
                disabled={busy || !access || !access.host?.installed || !access.actions.save}
                onClick={() => void saveAccess()}
              >
                {bi(locale, 'Save access settings', 'حفظ إعدادات الوصول')}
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
      setError(parseApiFailure(err, locale))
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
      pushToast({ title: bi(locale, 'Tuning drop-in applied and verified.', 'تم تطبيق إعدادات الضبط والتحقق منها.'), tone: 'ok' })
      setDiffText(null)
      await load()
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
      pushToast({ title: bi(locale, 'Tuning drop-in rolled back.', 'تم التراجع عن ملف الضبط.'), tone: 'ok' })
      setDiffText(null)
      await load()
    } catch (err) {
      setError(parseApiFailure(err, locale))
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
      header: bi(locale, 'Metric / setting', 'المقياس / الإعداد'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'value',
      header: bi(locale, 'Observed value', 'القيمة المرصودة'),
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
          label: bi(locale, 'Review & apply', 'مراجعة وتطبيق'),
          disabled: loading || busy || !view?.capabilities.apply,
          onClick: () => setConfirmMode('apply'),
        }}
        secondaryActions={[
          {
            id: 'preview',
            label: bi(locale, 'Preview drop-in', 'معاينة الملف'),
            disabled: loading || busy || !view?.capabilities.apply,
            onSelect: () => void runPreview(),
          },
          {
            id: 'rollback',
            label: bi(locale, 'Roll back', 'تراجع'),
            icon: <RotateCcw className="size-4" />,
            disabled: loading || busy || !view?.dropIn.rollbackAvailable,
            onSelect: () => setConfirmMode('rollback'),
          },
          {
            id: 'refresh',
            label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'Drop-in tuning', 'ضبط الإعدادات'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardBody>
                      <FactGrid
                        columns={4}
                        items={[
                          { id: 'version', label: bi(locale, 'MariaDB version', 'إصدار MariaDB'), value: view?.version ?? '—', technical: Boolean(view?.version) },
                          { id: 'observedAt', label: bi(locale, 'Observed at', 'وقت الرصد'), value: <TimestampCell value={view?.observedAt} locale={locale} /> },
                          { id: 'dropIn', label: bi(locale, 'Drop-in path', 'مسار الملف'), value: view?.dropIn.path ?? '—', technical: true },
                          {
                            id: 'rollback',
                            label: bi(locale, 'Rollback snapshot', 'نسخة التراجع'),
                            value: view?.dropIn.rollbackAvailable ? bi(locale, 'Available', 'متاحة') : bi(locale, 'None', 'لا يوجد'),
                          },
                        ]}
                      />
                    </CardBody>
                  </Card>

                  <Card>
                    <CardHeader
                      title={bi(locale, 'MariaDB parameters (95-xpanel-tuning.cnf)', 'معاملات MariaDB (95-xpanel-tuning.cnf)')}
                      subtitle={bi(
                        locale,
                        'Validated with mariadbd before reload and automatically reverted if MariaDB fails to answer SELECT 1.',
                        'يتم التحقق عبر mariadbd قبل إعادة التحميل مع التراجع التلقائي إذا تعذرت استجابة MariaDB.',
                      )}
                    />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={tuningForm} />
                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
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
                                    { value: '0', label: bi(locale, 'Off (0)', 'معطل (0)') },
                                    { value: '1', label: bi(locale, 'On (1)', 'مفعل (1)') },
                                    { value: '2', label: bi(locale, 'Demand (2)', 'عند الطلب (2)') },
                                  ]}
                                />
                              ) : key === 'slow_query_log' ? (
                                <Select
                                  id={id}
                                  value={inputs[key] ?? '0'}
                                  onValueChange={val => setInputs(prev => ({ ...prev, [key]: val }))}
                                  disabled={busy || !view?.capabilities.apply}
                                  options={[
                                    { value: '0', label: bi(locale, 'Off (0)', 'معطل (0)') },
                                    { value: '1', label: bi(locale, 'On (1)', 'مفعل (1)') },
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
                          {bi(locale, 'Preview drop-in', 'معاينة التعديلات')}
                        </Button>
                        <Button size="sm" variant="primary" disabled={busy || !view?.capabilities.apply} onClick={() => setConfirmMode('apply')}>
                          {bi(locale, 'Apply tuning', 'تطبيق الضبط')}
                        </Button>
                        <Button size="sm" variant="ghost" disabled={busy || !view?.dropIn.rollbackAvailable} onClick={() => setConfirmMode('rollback')}>
                          {bi(locale, 'Roll back', 'تراجع')}
                        </Button>
                      </div>

                      {diffText ? (
                        <CodeBlock title={bi(locale, 'Drop-in preview', 'معاينة الملف')} language="Diff" code={diffText} copyable={false} />
                      ) : diffText === '' ? (
                        <p role="status" className="text-[13px] text-text-2">{bi(locale, 'No changes against current drop-in.', 'لا توجد تغييرات مقارنة بالملف الحالي.')}</p>
                      ) : null}
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'advisory',
              label: bi(locale, 'Advisory checks', 'فحوصات إرشادية'),
              content: (
                <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                  {(view?.plan.checks ?? []).map(check => (
                    <Card key={check.id}>
                      <CardHeader
                        title={<Tech>{check.id}</Tech>}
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
                        <p className="text-[13px] text-muted">{check.next}</p>
                      </CardBody>
                    </Card>
                  ))}
                </div>
              ),
            },
            {
              value: 'variables',
              label: bi(locale, 'Variables & counters', 'المتغيرات والعدادات'),
              content: (
                <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                  <DataTable rows={varRows} columns={kvColumns} getRowId={r => r.name} getRowLabel={r => r.name} />
                  <DataTable rows={counterRows} columns={kvColumns} getRowId={r => r.name} getRowLabel={r => r.name} />
                </div>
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
            ? bi(locale, 'Roll back MariaDB tuning?', 'التراجع عن ضبط MariaDB؟')
            : bi(locale, 'Apply MariaDB tuning drop-in?', 'تطبيق ملف ضبط MariaDB؟')
        }
        description={bi(
          locale,
          'MariaDB may restart, and sites then lose their database for a moment. The previous configuration returns by itself if the check fails.',
          'قد يُعاد تشغيل MariaDB فتفقد المواقع قاعدة بياناتها للحظات. تعود الإعدادات السابقة تلقائيًا إذا فشل التحقق.',
        )}
        destructive={confirmMode === 'rollback'}
        confirmLabel={confirmMode === 'rollback' ? bi(locale, 'Roll back', 'تراجع') : bi(locale, 'Apply tuning', 'تطبيق الضبط')}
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
        setError(parseApiFailure(err, locale))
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
      pushToast({ title: bi(locale, 'Server profile saved.', 'تم حفظ ملف الخادم.'), tone: 'ok' })
    } catch (err) {
      setError(parseApiFailure(err, locale))
    } finally {
      setBusy(false)
    }
  }

  const profileColumns = useMemo<DataTableColumn<DbProfileRow>[]>(() => [
    {
      id: 'name',
      header: bi(locale, 'Profile', 'الملف'),
      cell: row => <Tech>{row.name}</Tech>,
      sortValue: row => row.name,
      mobileRole: 'primary',
    },
    {
      id: 'endpoint',
      header: bi(locale, 'Server', 'الخادم'),
      cell: row => <Tech>{`${row.host}:${row.port}`}</Tech>,
      mobileRole: 'secondary',
    },
    {
      id: 'user',
      header: bi(locale, 'User', 'المستخدم'),
      cell: row => <Tech>{row.user}</Tech>,
    },
    {
      id: 'state',
      header: bi(locale, 'State', 'الحالة'),
      cell: row =>
        profiles?.active === row.name ? (
          <StatusBadge tone="ok" label={bi(locale, 'Active', 'نشط')} />
        ) : (
          <StatusBadge tone="neutral" label={bi(locale, 'Saved', 'محفوظ')} />
        ),
      mobileRole: 'metric',
    },
    {
      id: 'validation',
      header: bi(locale, 'Validation', 'التحقق'),
      cell: row =>
        !row.validation ? (
          <span className="text-muted">{bi(locale, 'Not validated', 'لم يتم التحقق')}</span>
        ) : (
          <StatusBadge
            tone={stateTone(row.validation.state)}
            label={row.validation.version ? `${stateLabel(locale, row.validation.state)} (${row.validation.version})` : stateLabel(locale, row.validation.state)}
          />
        ),
    },
    {
      id: 'actions',
      header: bi(locale, 'Actions', 'الإجراءات'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => {
        const isActive = profiles?.active === row.name
        const isLocal = row.name === profiles?.localProfile
        return (
          <div className="flex flex-wrap justify-end gap-2">
            {!isLocal && (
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
                    pushToast({ title: bi(locale, 'Profile validated.', 'تم التحقق من الملف.'), tone: 'ok' })
                  } catch (err) {
                    setError(parseApiFailure(err, locale))
                  } finally {
                    setBusy(false)
                  }
                }}
              >
                {bi(locale, 'Validate', 'تحقق')}
              </Button>
            )}
            <Button
              size="sm"
              variant="primary"
              disabled={busy || isActive}
              onClick={() =>
                void runChange(async () => {
                  const activate = async (name: string) => {
                    await apiPost<DbProfilesPayload>(`/api/server/db-profiles/${encodeURIComponent(name)}/activate`, {})
                    await reload()
                  }
                  const previous = profiles?.active
                  await activate(row.name)
                  pushToast({
                    title: bi(locale, 'Active profile updated.', 'تم تحديث الملف النشط.'),
                    description: bi(
                      locale,
                      'New databases are created on this server. Existing databases stay where they are.',
                      'تُنشأ قواعد البيانات الجديدة على هذا الخادم، وتبقى القواعد الحالية في مكانها.',
                    ),
                    tone: 'ok',
                    onUndo: previous ? () => activate(previous) : undefined,
                  })
                })
              }
            >
              {bi(locale, 'Activate', 'تفعيل')}
            </Button>
            {!isLocal && (
              <>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy || isActive}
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
                  {bi(locale, 'Edit', 'تعديل')}
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={busy || isActive}
                  onClick={() =>
                    setConfirmAction({
                      title: biTpl(locale, 'Delete profile {name}?', 'حذف الملف {name}؟', { name: row.name }),
                      description: bi(locale, 'The saved address and password are deleted. Databases on that server stay.', 'يُحذف العنوان وكلمة المرور المحفوظان، وتبقى قواعد البيانات على ذلك الخادم.'),
                      targetLabel: row.name,
                      reversible: false,
                      destructive: true,
                      onConfirm: async () => {
                        await apiDelete<DbProfilesPayload>(
                          `/api/server/db-profiles/${encodeURIComponent(row.name)}`,
                        )
                        await reload()
                        pushToast({ title: bi(locale, 'Profile deleted.', 'تم حذف الملف.'), tone: 'ok' })
                      },
                    })
                  }
                >
                  {bi(locale, 'Delete', 'حذف')}
                </Button>
              </>
            )}
          </div>
        )
      },
    },
  ], [busy, locale, profiles, pushToast, reload, runChange])

  const allProfiles = useMemo<DbProfileRow[]>(() => {
    if (!profiles) return []
    const localRow: DbProfileRow = {
      name: profiles.localProfile,
      host: 'localhost',
      port: 3306,
      user: 'root',
      description: bi(locale, 'This server', 'هذا الخادم'),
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
          label: bi(locale, 'Refresh', 'تحديث'),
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
              label: bi(locale, 'Server profiles', 'ملفات الخوادم'),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={allProfiles}
                    columns={profileColumns}
                    getRowId={r => r.name}
                    getRowLabel={r => r.name}
                    searchable={false}
                  />

                  {engine && (
                    <Card>
                      <CardHeader title={bi(locale, 'Active MariaDB server', 'خادم MariaDB النشط')} />
                      <CardBody>
                        <FactGrid
                          columns={4}
                          items={[
                            { id: 'svc', label: bi(locale, 'Service', 'الخدمة'), value: <ServiceStateBadge state={engine.service?.state} locale={locale} /> },
                            { id: 'ver', label: bi(locale, 'Version', 'الإصدار'), value: engine.observed.version ?? '—', technical: Boolean(engine.observed.version) },
                            { id: 'saved', label: bi(locale, 'Saved databases', 'القواعد المحفوظة'), value: formatNumber(engine.savedDatabases, locale) },
                            {
                              id: 'endpoint',
                              label: bi(locale, 'Bind & port', 'الاستماع والمنفذ'),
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
                          ? biTpl(locale, 'Edit profile {name}', 'تعديل الملف {name}', { name: editingProfile })
                          : bi(locale, 'Add remote MariaDB profile', 'إضافة ملف MariaDB بعيد')
                      }
                      actions={
                        editingProfile ? (
                          <Button size="sm" variant="ghost" onClick={() => { setEditingProfile(null); setProfName('') }}>
                            {bi(locale, 'Cancel edit', 'إلغاء التعديل')}
                          </Button>
                        ) : null
                      }
                    />
                    <CardBody className="space-y-4">
                      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
                        <Field label={bi(locale, 'Profile name', 'اسم الملف')}>
                          {({ id }) => <Input id={id} technicalLtr value={profName} onChange={e => setProfName(e.target.value)} disabled={busy || Boolean(editingProfile)} />}
                        </Field>
                        <Field label={bi(locale, 'Server host', 'عنوان الخادم')}>
                          {({ id }) => <Input id={id} technicalLtr value={profHost} onChange={e => setProfHost(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={bi(locale, 'Port', 'المنفذ')}>
                          {({ id }) => <Input id={id} type="number" technicalLtr value={profPort} onChange={e => setProfPort(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={bi(locale, 'Admin user', 'المستخدم الإداري')}>
                          {({ id }) => <Input id={id} technicalLtr value={profUser} onChange={e => setProfUser(e.target.value)} disabled={busy} />}
                        </Field>
                        <Field label={bi(locale, 'Password', 'كلمة المرور')}>
                          {({ id }) => <Input id={id} type="password" allowPasswordToggle technicalLtr value={profPass} onChange={e => setProfPass(e.target.value)} disabled={busy} autoComplete="new-password" />}
                        </Field>
                        <Field label={bi(locale, 'Description', 'الوصف')}>
                          {({ id }) => <Input id={id} value={profDesc} onChange={e => setProfDesc(e.target.value)} disabled={busy} />}
                        </Field>
                      </div>
                      <Field label={bi(locale, 'TLS CA certificate (PEM)', 'شهادة CA للاتصال المشفر (PEM)')}>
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
                        {bi(locale, 'Save profile', 'حفظ الملف')}
                      </Button>
                    </CardBody>
                  </Card>
                </div>
              ),
            },
            {
              value: 'mariadb-tools',
              label: bi(locale, 'MariaDB setup & root password', 'إعداد MariaDB وكلمة مرور الجذر'),
              content: (
                <div className="space-y-6">
                  <Card>
                    <CardHeader title={bi(locale, 'MariaDB tweak settings', 'إعدادات تحسين MariaDB')} />
                    <CardBody className="space-y-4">
                      <LiveFormNotice form={dbSettingsForm} />
                      <Switch
                        checked={autotuneLimits}
                        onCheckedChange={setAutotuneLimits}
                        disabled={busy || !dbSettings}
                        label={bi(locale, 'Set open_files_limit and max_allowed_packet', 'ضبط open_files_limit وmax_allowed_packet')}
                      />
                      <Switch
                        checked={innodbByRam}
                        onCheckedChange={setInnodbByRam}
                        disabled={busy || !dbSettings}
                        label={bi(locale, 'Size InnoDB buffer pool from server memory', 'تقدير حجم مخزن InnoDB تلقائياً من ذاكرة الخادم')}
                      />
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy || !dbSettings}
                        onClick={() =>
                          setConfirmAction({
                            title: bi(locale, 'Apply MariaDB settings?', 'تطبيق إعدادات MariaDB؟'),
                            description: bi(locale, 'If the configuration changed, MariaDB restarts and sites lose their database for a moment. You can change the settings back.', 'إذا تغيّرت الإعدادات يُعاد تشغيل MariaDB وتفقد المواقع قاعدة بياناتها للحظات. يمكنك إعادة الإعدادات السابقة.'),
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
                              pushToast({ title: bi(locale, 'Database settings saved.', 'تم حفظ إعدادات قاعدة البيانات.'), tone: 'ok' })
                            },
                          })
                        }
                      >
                        {bi(locale, 'Save settings', 'حفظ الإعدادات')}
                      </Button>
                    </CardBody>
                  </Card>

                  <Card>
                    <CardHeader
                      title={bi(locale, 'MariaDB root password', 'كلمة مرور جذر MariaDB')}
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
                        <Field label={bi(locale, 'New password', 'كلمة المرور الجديدة')}>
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
                        <Field label={bi(locale, 'Confirm password', 'تأكيد كلمة المرور')}>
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
                            pushToast({ title: bi(locale, 'MariaDB root password updated.', 'تم تحديث كلمة مرور جذر MariaDB.'), tone: 'ok' })
                            await load()
                          })
                        }
                      >
                        {bi(locale, 'Change root password', 'تغيير كلمة مرور الجذر')}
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
                      <CardHeader title={bi(locale, 'PostgreSQL account provisioning & admin password', 'تهيئة حسابات PostgreSQL وكلمة مرور المدير')} />
                      <CardBody className="space-y-4">
                        <FactGrid
                          columns={3}
                          items={[
                            {
                              id: 'pg-state',
                              label: bi(locale, 'Service', 'الخدمة'),
                              value: <ServiceStateBadge state={pgTools.installed ? (pgTools.running ? 'running' : 'stopped') : 'not-installed'} locale={locale} />,
                            },
                            { id: 'pg-ver', label: bi(locale, 'Version', 'الإصدار'), value: pgTools.version ?? '—', technical: Boolean(pgTools.version) },
                            {
                              id: 'pg-missing',
                              label: bi(locale, 'Accounts without role', 'حسابات بدون دور'),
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
                                pushToast({
                                  title: biTpl(locale, 'Created {n} roles', 'تم إنشاء {n} أدوار', { n: res.created.length }),
                                  tone: res.failed.length ? 'warn' : 'ok',
                                })
                                await load()
                              } catch (err) {
                                setError(parseApiFailure(err, locale))
                              } finally {
                                setBusy(false)
                              }
                            }}
                          >
                            {bi(locale, 'Create missing roles', 'إنشاء الأدوار الناقصة')}
                          </Button>
                        </div>

                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 pt-2">
                          <Field label={bi(locale, 'New postgres admin password', 'كلمة مرور مدير postgres الجديدة')}>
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
                          <Field label={bi(locale, 'Confirm password', 'تأكيد كلمة المرور')}>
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
                              pushToast({ title: bi(locale, 'PostgreSQL password updated.', 'تم تحديث كلمة مرور PostgreSQL.'), tone: 'ok' })
                            })
                          }
                        >
                          {bi(locale, 'Change postgres password', 'تغيير كلمة مرور postgres')}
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
