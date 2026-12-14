import { useCallback, useEffect, useMemo, useState } from 'react'
import { RefreshCw, Save } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Field,
  Input,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface ServerFtpSettings {
  readonly enabled: boolean
  readonly tls: 'required' | 'optional'
  readonly tlsCipherSuite: string
  readonly anonymous: boolean
  readonly anonymousUploads: boolean
  readonly maxIdleMinutes: number
  readonly maxConnections: number
  readonly maxConnectionsPerIp: number
  readonly passivePorts: { readonly min: number; readonly max: number }
  readonly brokenClients: boolean
  readonly listingLimit: number
}

interface FtpSettingsResponse {
  readonly settings: ServerFtpSettings
  readonly saved: boolean
}

interface FtpSettingRow {
  readonly name: string
  readonly desired: string
  readonly observed: string | null
  readonly state: 'match' | 'drift' | 'missing' | 'unreadable'
}

interface FtpServiceDetail {
  readonly kind: 'ftp'
  readonly observedAt: string
  readonly service: { readonly id: string; readonly label: string; readonly unit: string | null; readonly state: string } | null
  readonly confDir: string
  readonly settings: readonly FtpSettingRow[]
  readonly ftpAccounts: number | null
}

export function FtpServerPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'policy' | 'host'>('policy')
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const [detail, setDetail] = useState<FtpServiceDetail | null>(null)

  // Form state
  const [enabled, setEnabled] = useState(true)
  const [tls, setTls] = useState<'required' | 'optional'>('required')
  const [tlsCipherSuite, setTlsCipherSuite] = useState('HIGH:!aNULL:!MD5')
  const [anonymous, setAnonymous] = useState(false)
  const [anonymousUploads, setAnonymousUploads] = useState(false)
  const [maxIdleMinutes, setMaxIdleMinutes] = useState('15')
  const [maxConnections, setMaxConnections] = useState('50')
  const [maxConnectionsPerIp, setMaxConnectionsPerIp] = useState('8')
  const [passiveMin, setPassiveMin] = useState('30000')
  const [passiveMax, setPassiveMax] = useState('31000')
  const [brokenClients, setBrokenClients] = useState(false)
  const [listingLimit, setListingLimit] = useState('2000')

  const syncForm = useCallback((s: ServerFtpSettings) => {
    setEnabled(s.enabled)
    setTls(s.tls)
    setTlsCipherSuite(s.tlsCipherSuite)
    setAnonymous(s.anonymous)
    setAnonymousUploads(s.anonymousUploads)
    setMaxIdleMinutes(String(s.maxIdleMinutes))
    setMaxConnections(String(s.maxConnections))
    setMaxConnectionsPerIp(String(s.maxConnectionsPerIp))
    setPassiveMin(String(s.passivePorts.min))
    setPassiveMax(String(s.passivePorts.max))
    setBrokenClients(s.brokenClients)
    setListingLimit(String(s.listingLimit))
  }, [])

  const loadData = useCallback(async () => {
    setLoading(true)
    setError(null)
    const [settingsRes, detailRes] = await Promise.allSettled([
      apiGet<FtpSettingsResponse>('/api/server/ftp/settings'),
      apiGet<FtpServiceDetail>('/api/server/services/ftp'),
    ])
    if (settingsRes.status === 'fulfilled') {
      syncForm(settingsRes.value.settings)
    } else {
      setError(settingsRes.reason)
    }
    if (detailRes.status === 'fulfilled') {
      setDetail(detailRes.value)
    } else {
      setDetail(null)
    }
    setLoading(false)
  }, [syncForm])

  useEffect(() => {
    void loadData()
  }, [loadData])

  const handleSave = async () => {
    setSaving(true)
    try {
      const payload: ServerFtpSettings = {
        enabled,
        tls,
        tlsCipherSuite: tlsCipherSuite.trim(),
        anonymous,
        anonymousUploads: anonymous ? anonymousUploads : false,
        maxIdleMinutes: Number(maxIdleMinutes),
        maxConnections: Number(maxConnections),
        maxConnectionsPerIp: Number(maxConnectionsPerIp),
        passivePorts: { min: Number(passiveMin), max: Number(passiveMax) },
        brokenClients,
        listingLimit: Number(listingLimit),
      }
      const res = await apiPut<{ settings: ServerFtpSettings; application?: { status?: string } }>(
        '/api/server/ftp/settings',
        { settings: payload },
      )
      syncForm(res.settings)
      const rec = describeReconcile(res.application?.status ?? 'applied', locale)
      pushToast({
        tone: rec.tone === 'bad' ? 'warn' : 'ok',
        title: text('FTP settings saved', 'تم حفظ إعدادات خادم FTP'),
        description: rec.label,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Save failed', 'فشل الحفظ'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const hostColumns = useMemo<DataTableColumn<FtpSettingRow>[]>(
    () => [
      {
        id: 'name',
        header: text('Directive', 'التوجيه'),
        sortValue: (row) => row.name,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-medium text-text">
            <Bdi>{row.name}</Bdi>
          </span>
        ),
      },
      {
        id: 'desired',
        header: text('Desired value', 'القيمة المطلوبة'),
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text-2">
            <Bdi>{row.desired}</Bdi>
          </span>
        ),
      },
      {
        id: 'observed',
        header: text('Observed on host', 'المرصود على الخادم'),
        cell: (row) =>
          row.observed !== null ? (
            <span className="font-mono text-[13px] text-text-2">
              <Bdi>{row.observed}</Bdi>
            </span>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'state',
        header: text('Status', 'الحالة'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone =
            row.state === 'match' ? 'ok' : row.state === 'drift' ? 'warn' : 'bad'
          const label =
            row.state === 'match'
              ? text('Matched', 'متطابق')
              : row.state === 'drift'
                ? text('Drift', 'اختلاف')
                : row.state === 'missing'
                  ? text('Missing', 'مفقود')
                  : text('Unreadable', 'غير مقروء')
          return <StatusBadge tone={tone} label={label} />
        },
      },
    ],
    [text],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Review & apply', 'مراجعة وتطبيق'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving,
        onClick: () => void handleSave(),
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as 'policy' | 'host')}
        items={[
          {
            value: 'policy',
            label: text('Pure-FTPd configuration', 'إعدادات Pure-FTPd'),
            content: (
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                <Card>
                  <CardHeader
                    title={text('Daemon & TLS policy', 'الخدمة وسياسة TLS')}
                    subtitle={text(
                      'Control Pure-FTPd availability, encryption enforcement, and anonymous access.',
                      'إدارة تشغيل Pure-FTPd وفرض التشفير والوصول المجهول.',
                    )}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <Switch
                        checked={enabled}
                        onCheckedChange={setEnabled}
                        label={text('Enable FTP server (Pure-FTPd)', 'تفعيل خادم FTP (Pure-FTPd)')}
                      />
                      <Field label={text('TLS encryption mode', 'وضع تشفير TLS')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={tls}
                            onValueChange={(v) => setTls(v as 'required' | 'optional')}
                            options={[
                              { value: 'required', label: text('Required (TLS only)', 'إلزامي (TLS فقط)') },
                              { value: 'optional', label: text('Optional (TLS + plaintext)', 'اختياري (TLS ونص عادي)') },
                            ]}
                          />
                        )}
                      </Field>
                      <Field label={text('TLS cipher suite', 'مجموعة تشفير TLS')}>
                        {({ id }) => (
                          <Input
                            id={id}
                            value={tlsCipherSuite}
                            onChange={(e) => setTlsCipherSuite(e.target.value)}
                            technicalLtr
                          />
                        )}
                      </Field>
                      <Switch
                        checked={anonymous}
                        onCheckedChange={(checked) => {
                          setAnonymous(checked)
                          if (!checked) setAnonymousUploads(false)
                        }}
                        label={text('Allow anonymous FTP', 'السماح بالاتصال المجهول (Anonymous)')}
                      />
                      <Switch
                        checked={anonymousUploads}
                        onCheckedChange={setAnonymousUploads}
                        disabled={!anonymous}
                        label={text('Allow anonymous uploads', 'السماح بالرفع المجهول')}
                      />
                    </div>
                  </CardBody>
                </Card>

                <Card>
                  <CardHeader
                    title={text('Connection & passive port limits', 'حدود الاتصال والمنافذ السلبية')}
                    subtitle={text(
                      'Throttle idle sessions, per-IP concurrency, and passive data ports.',
                      'تحديد مهلة الخمول، والتزامن لكل عنوان IP، ونطاق المنافذ السلبية.',
                    )}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={text('Max connections', 'الحد الأقصى للاتصالات')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={maxConnections}
                              onChange={(e) => setMaxConnections(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field label={text('Max per IP', 'الحد لكل عنوان IP')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={maxConnectionsPerIp}
                              onChange={(e) => setMaxConnectionsPerIp(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field label={text('Max idle (minutes)', 'مهلة الخمول (دقائق)')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={maxIdleMinutes}
                              onChange={(e) => setMaxIdleMinutes(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field label={text('Directory listing limit', 'حد سرد الملفات')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={listingLimit}
                              onChange={(e) => setListingLimit(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field label={text('Passive port range start', 'بداية المنافذ السلبية')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={passiveMin}
                              onChange={(e) => setPassiveMin(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field label={text('Passive port range end', 'نهاية المنافذ السلبية')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="number"
                              value={passiveMax}
                              onChange={(e) => setPassiveMax(e.target.value)}
                              technicalLtr
                            />
                          )}
                        </Field>
                      </div>
                      <Switch
                        checked={brokenClients}
                        onCheckedChange={setBrokenClients}
                        label={text('Broken clients compatibility', 'توافق عملاء FTP القدامى')}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
                      {text('Review & apply', 'مراجعة وتطبيق')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'host',
            label: text('Host daemon verification', 'التحقق من الخادم'),
            content: detail ? (
              <div className="space-y-6">
                <FactGrid
                  columns={4}
                  items={[
                    {
                      id: 'svc',
                      label: text('Daemon status', 'حالة الخدمة'),
                      value: detail.service?.state ?? text('Unavailable', 'غير متاح'),
                      badge: {
                        tone: detail.service?.state === 'active' ? 'ok' : detail.service?.state === 'failed' ? 'bad' : 'warn',
                        label: detail.service?.unit ?? 'pure-ftpd',
                      },
                    },
                    {
                      id: 'confDir',
                      label: text('Configuration path', 'مسار الإعدادات'),
                      value: detail.confDir,
                      technical: true,
                    },
                    {
                      id: 'accounts',
                      label: text('FTP accounts', 'حسابات FTP'),
                      value: detail.ftpAccounts !== null ? formatNum(detail.ftpAccounts) : '—',
                    },
                    {
                      id: 'observedAt',
                      label: text('Last observed', 'آخر رصد'),
                      value: (
                        <span data-ds-ts="true">
                          <Bdi>{formatTs(detail.observedAt)}</Bdi>
                        </span>
                      ),
                    },
                  ]}
                />
                <DataTable
                  rows={detail.settings}
                  columns={hostColumns}
                  getRowId={(row) => row.name}
                  getRowLabel={(row) => row.name}
                  searchPlaceholder={text('Filter directives...', 'تصفية التوجيهات...')}
                  searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
                />
              </div>
            ) : (
              <HostNoticeCard
                title={text('Host FTP observation unavailable', 'ملاحظة FTP من المضيف غير متاحة')}
                message={text(
                  'Connect the host agent to compare live Pure-FTPd config files against desired policy.',
                  'قم بتوصيل وكيل المضيف لمقارنة ملفات إعداد Pure-FTPd الحية بالسياسة المحفوظة.',
                )}
                onRefresh={() => void loadData()}
              />
            ),
          },
        ]}
      />
    </SecurityPageShell>
  )
}
