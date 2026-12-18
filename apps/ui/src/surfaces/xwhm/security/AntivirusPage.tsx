import { useCallback, useMemo, useState } from 'react'
import { Download, Play, RefreshCw, RotateCcw, Save, ShieldAlert, Trash2 } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Dialog,
  Field,
  LiveFormNotice,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

interface ScanFinding {
  readonly path: string
  readonly signature: string
}

interface AntivirusScanView {
  readonly jobId: string
  readonly referenceCode: string | null
  readonly account: string | null
  readonly target: string | null
  readonly status: 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled'
  readonly result: 'pending' | 'clean' | 'infected' | 'error' | 'cancelled' | 'unknown'
  readonly createdAt: string
  readonly finishedAt: string | null
  readonly summary: {
    readonly scannedFiles: number | null
    readonly infectedFiles: number
    readonly time: string | null
  } | null
  readonly infected: readonly ScanFinding[]
}

interface QuarantineEntry {
  readonly id: string
  readonly account: string
  readonly path: string
  readonly signature: string
  readonly quarantinedAt: string
}

interface AntivirusRead {
  readonly observedAt: string
  readonly engine: {
    readonly state: 'read' | 'not_installed' | 'unavailable'
    readonly version: string | null
    readonly signatureVersion: number | null
    readonly signatureDate: string | null
  }
  readonly updater: { readonly present: boolean | null }
  readonly jobsAvailable: boolean
  readonly accounts: readonly { readonly username: string; readonly status: string }[]
  readonly scans: readonly AntivirusScanView[]
  readonly quarantine: readonly QuarantineEntry[]
}

interface AntivirusScope {
  readonly home: boolean
  readonly mail: boolean
  readonly publicFtp: boolean
  readonly publicWeb: boolean
}

interface AntivirusScopeResponse {
  readonly revision: string
  readonly policy: {
    readonly global: AntivirusScope
    readonly users: Record<string, AntivirusScope>
  } | null
}

export function AntivirusPage(props: WorkspacePageProps) {
  const { locale, t, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'scans' | 'quarantine' | 'scope'>('scans')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, reload: loadData } = useLiveResource(async (signal) => {
    const [avRes, scRes] = await Promise.allSettled([
      apiGet<AntivirusRead>('/api/server/security-tools/antivirus', { signal }),
      apiGet<AntivirusScopeResponse>('/api/server/sec/antivirus-scope', { signal }),
    ])
    if (scRes.status === 'rejected' && avRes.status === 'rejected') throw scRes.reason
    return {
      av: avRes.status === 'fulfilled' ? avRes.value : null,
      scope: scRes.status === 'fulfilled' ? scRes.value : null,
    }
  })
  const av = data?.av ?? null
  const scopeResp = data?.scope ?? null
  const [scanOpen, setScanOpen] = useState(false)
  const [chosenScanAccount, setScanAccount] = useState('')
  const scanAccount = chosenScanAccount || (av?.accounts[0]?.username ?? '')
  const [selectedScan, setSelectedScan] = useState<AntivirusScanView | null>(null)

  // Global scope toggles
  const savedScope = useMemo(
    () =>
      scopeResp
        ? {
            home: scopeResp.policy?.global.home ?? true,
            mail: scopeResp.policy?.global.mail ?? true,
            publicFtp: scopeResp.policy?.global.publicFtp ?? true,
            publicWeb: scopeResp.policy?.global.publicWeb ?? true,
            revision: scopeResp.revision,
          }
        : null,
    [scopeResp],
  )
  const scopeForm = useLiveForm(savedScope, {
    home: true,
    mail: true,
    publicFtp: true,
    publicWeb: true,
    revision: '',
  })
  const { home: scopeHome, mail: scopeMail, publicFtp: scopeFtp, publicWeb: scopeWeb } = scopeForm.values
  const setScopeHome = (value: boolean) => scopeForm.set('home', value)
  const setScopeMail = (value: boolean) => scopeForm.set('mail', value)
  const setScopeFtp = (value: boolean) => scopeForm.set('publicFtp', value)
  const setScopeWeb = (value: boolean) => scopeForm.set('publicWeb', value)

  const handleStartScan = async () => {
    if (!scanAccount) return
    setSaving(true)
    try {
      await apiPost('/api/server/security-tools/antivirus/scan', { account: scanAccount })
      setScanOpen(false)
      pushToast({
        tone: 'ok',
        title: text('ClamAV scan queued', 'تمت جدولة فحص ClamAV'),
        description: scanAccount,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Scan could not start', 'تعذر بدء الفحص'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleUpdateSignatures = async () => {
    setSaving(true)
    try {
      await apiPost('/api/server/security-tools/antivirus/update', {})
      pushToast({
        tone: 'ok',
        title: text('Signature update queued', 'تمت جدولة تحديث التوقيعات'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Signature update failed', 'فشل تحديث التوقيعات'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRemediate = async (action: 'quarantine' | 'delete', account: string, path: string) => {
    setSaving(true)
    try {
      await apiPost(`/api/server/security-tools/antivirus/${action}`, { account, path })
      pushToast({
        tone: 'ok',
        title:
          action === 'quarantine'
            ? text('File moved to quarantine', 'تم نقل الملف إلى الحجر')
            : text('Infected file deleted', 'تم حذف الملف المصاب'),
        description: path,
      })
      setSelectedScan(null)
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Remediation failed', 'فشلت المعالجة'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleQuarantined = useCallback(async (action: 'restore' | 'delete', entry: QuarantineEntry) => {
    setSaving(true)
    try {
      await apiPost(`/api/server/security-tools/antivirus/${action}`, { id: entry.id })
      pushToast({
        tone: 'ok',
        title:
          action === 'restore'
            ? text('File restored to its original path', 'أُعيد الملف إلى مساره الأصلي')
            : text('Quarantined file deleted', 'حُذف الملف المحجور'),
        description: entry.path,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title:
          action === 'restore'
            ? text('Restore failed', 'تعذّرت الاستعادة')
            : text('Delete failed', 'تعذّر الحذف'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }, [loadData, locale, pushToast, text])

  const handleSaveScope = async () => {
    if (!scopeResp?.policy) return
    setSaving(true)
    try {
      await apiPut<AntivirusScopeResponse>('/api/server/sec/antivirus-scope', {
        expectedRevision: scopeForm.values.revision,
        policy: {
          global: {
            home: scopeHome,
            mail: scopeMail,
            publicFtp: scopeFtp,
            publicWeb: scopeWeb,
          },
          users: scopeResp.policy.users,
        },
      })
      scopeForm.markSaved()
      pushToast({
        tone: 'ok',
        title: text('Antivirus scan scope saved', 'تم حفظ نطاق فحص مكافح الفيروسات'),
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

  const scanColumns = useMemo<DataTableColumn<AntivirusScanView>[]>(
    () => [
      {
        id: 'account',
        header: text('Account', 'الحساب'),
        sortValue: (row) => row.account ?? '',
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-mono font-semibold text-text">
              <Bdi>{row.account ?? '—'}</Bdi>
            </span>
            {row.referenceCode && (
              <span className="font-mono text-[12px] text-muted">
                <Bdi>{row.referenceCode}</Bdi>
              </span>
            )}
          </div>
        ),
      },
      {
        id: 'createdAt',
        header: text('Started', 'البدء'),
        sortValue: (row) => row.createdAt,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="text-[13px] text-text-2" data-ds-ts="true">
            <Bdi>{formatTs(row.createdAt)}</Bdi>
          </span>
        ),
      },
      {
        id: 'files',
        header: text('Scanned / infected', 'المفحوص / المصاب'),
        numeric: true,
        cell: (row) =>
          row.summary ? (
            <span className="tabular-nums text-text-2">
              {`${formatNum(row.summary.scannedFiles ?? 0)} / ${formatNum(row.summary.infectedFiles)}`}
            </span>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'result',
        header: text('Result', 'النتيجة'),
        sortValue: (row) => row.result,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone =
            row.result === 'clean'
              ? 'ok'
              : row.result === 'infected'
                ? 'bad'
                : row.result === 'pending'
                  ? 'info'
                  : 'warn'
          return <StatusBadge tone={tone} label={stateLabel(locale, row.result)} />
        },
      },
      {
        id: 'actions',
        header: text('Details', 'التفاصيل'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) =>
          row.infected.length > 0 ? (
            <div className="flex justify-end">
              <Button variant="secondary" size="sm" onClick={() => setSelectedScan(row)}>
                {text('Review findings', 'مراجعة الإصابات')}
              </Button>
            </div>
          ) : null,
      },
    ],
    [text, formatTs, formatNum],
  )

  const quarantineColumns = useMemo<DataTableColumn<QuarantineEntry>[]>(
    () => [
      {
        id: 'path',
        header: text('File', 'الملف'),
        sortValue: (row) => row.path,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="font-mono text-[13px] font-semibold text-text break-all">
              <Bdi>{row.path}</Bdi>
            </span>
            <span className="font-mono text-[12px] text-bad">
              <Bdi>{row.signature}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'account',
        header: text('Account', 'الحساب'),
        sortValue: (row) => row.account,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-text-2">
            <Bdi>{row.account}</Bdi>
          </span>
        ),
      },
      {
        id: 'quarantinedAt',
        header: text('Quarantined', 'تاريخ الحجر'),
        sortValue: (row) => row.quarantinedAt,
        mobileRole: 'metric',
        cell: (row) => (
          <span className="text-[13px] text-text-2" data-ds-ts="true">
            <Bdi>{formatTs(row.quarantinedAt)}</Bdi>
          </span>
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end gap-2">
            <Button
              variant="secondary"
              size="sm"
              leadingIcon={<RotateCcw className="size-3.5" aria-hidden="true" />}
              disabled={saving}
              aria-label={text('Restore {path}', 'استعادة {path}', { path: row.path })}
              onClick={() => void handleQuarantined('restore', row)}
            >
              {text('Restore', 'استعادة')}
            </Button>
            <Button
              variant="danger"
              size="sm"
              leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
              disabled={saving}
              aria-label={text('Delete {path}', 'حذف {path}', { path: row.path })}
              onClick={() => void handleQuarantined('delete', row)}
            >
              {text('Delete', 'حذف')}
            </Button>
          </div>
        ),
      },
    ],
    [text, formatTs, saving, handleQuarantined],
  )

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        av ? (
          <StatusBadge
            tone={av.engine.state === 'read' ? 'ok' : 'warn'}
            label={
              av.engine.state === 'read'
                ? `ClamAV ${av.engine.version ?? ''}`
                : av.engine.state === 'not_installed'
                  ? text('ClamAV not installed', 'ClamAV غير مثبّت')
                  : text('Unavailable', 'غير متاح')
            }
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Start scan', 'بدء الفحص'),
        icon: <Play className="size-4" aria-hidden="true" />,
        disabled: !av || av.engine.state !== 'read' || av.accounts.length === 0,
        onClick: () => setScanOpen(true),
      }}
      secondaryActions={[
        {
          id: 'update',
          label: text('Update signatures (freshclam)', 'تحديث التوقيعات (freshclam)'),
          icon: <Download className="size-4" aria-hidden="true" />,
          disabled: !av?.updater.present,
          onSelect: () => void handleUpdateSignatures(),
        },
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
        onValueChange={(next) => setTab(next as 'scans' | 'quarantine' | 'scope')}
        items={[
          {
            value: 'scans',
            label: text('Scan history ({count})', 'سجل الفحوصات ({count})', {
              count: formatNum(av?.scans.length ?? 0),
            }),
            content: av ? (
              <div className="space-y-6">
                <DataTable
                  rows={av.scans}
                  columns={scanColumns}
                  getRowId={(row) => row.jobId}
                  getRowLabel={(row) => row.account ?? row.jobId}
                  searchPlaceholder={text('Search scans by account...', 'ابحث بالحساب...')}
                  searchMatcher={(row, q) => (row.account?.toLowerCase().includes(q) ?? false)}
                  emptyTitle={text('No antivirus scans recorded', 'لا توجد فحوصات مسجلة')}
                  emptyDescription={text(
                    'Run an on-demand ClamAV scan on any hosted account.',
                    'شغّل فحص ClamAV عند الطلب لأي حساب مستضاف.',
                  )}
                />
                <FactGrid
                  columns={4}
                  items={[
                    {
                      id: 'engine',
                      label: text('ClamAV engine', 'محرك ClamAV'),
                      value: av.engine.version ?? (av.engine.state === 'read'
                        ? t('common.unknown')
                        : av.engine.state === 'not_installed'
                          ? t('security.engineState.notInstalled')
                          : t('security.engineState.unavailable')),
                      technical: av.engine.version !== null,
                    },
                    {
                      id: 'sigVer',
                      label: text('Signature database', 'قاعدة التوقيعات'),
                      value: av.engine.signatureVersion !== null ? `#${formatNum(av.engine.signatureVersion)}` : '—',
                      technical: true,
                    },
                    {
                      id: 'sigDate',
                      label: text('Signature date', 'تاريخ التوقيعات'),
                      value: av.engine.signatureDate ?? '—',
                    },
                    {
                      id: 'updater',
                      label: text('Freshclam updater', 'محدّث freshclam'),
                      value: av.updater.present ? text('Available', 'متاح') : text('Unavailable', 'غير متاح'),
                    },
                  ]}
                />
              </div>
            ) : (
              <HostNoticeCard
                title={text('ClamAV observation unavailable', 'ملاحظة ClamAV غير متاحة')}
                message={text(
                  'Connect the host agent to inspect ClamAV engine status and run account scans.',
                  'قم بتوصيل وكيل المضيف لفحص حالة محرك ClamAV وتشغيل فحوصات الحسابات.',
                )}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'quarantine',
            label: text('Quarantine ({count})', 'الحجر ({count})', {
              count: formatNum(av?.quarantine.length ?? 0),
            }),
            content: (
              <DataTable
                rows={av?.quarantine ?? []}
                columns={quarantineColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.path}
                searchPlaceholder={text('Search by file or account...', 'ابحث بالملف أو الحساب...')}
                searchMatcher={(row, q) =>
                  row.path.toLowerCase().includes(q) || row.account.toLowerCase().includes(q)
                }
                emptyTitle={text('No files in quarantine', 'لا توجد ملفات محجورة')}
                emptyDescription={text(
                  'Files you quarantine from scan findings appear here until you restore or delete them.',
                  'تظهر هنا الملفات التي تحجرها من نتائج الفحص حتى تستعيدها أو تحذفها.',
                )}
              />
            ),
          },
          {
            value: 'scope',
            label: text('Scan scope policy', 'نطاق الفحص'),
            content: (
              <Card>
                <CardHeader
                  title={text('Default scan directories', 'المجلدات المشمولة في الفحص الافتراضي')}
                  subtitle={text(
                    'Select which directories inside each account home are scanned by ClamAV.',
                    'حدد المجلدات داخل كل حساب التي يشملها فحص ClamAV.',
                  )}
                />
                <CardBody>
                  <div className="ds-form max-w-xl">
                    <LiveFormNotice form={scopeForm} />
                    <Switch
                      checked={scopeHome}
                      onCheckedChange={setScopeHome}
                      label={text('Entire account home directory', 'مجلد الحساب الرئيسي بالكامل')}
                    />
                    <Switch
                      checked={scopeMail}
                      onCheckedChange={setScopeMail}
                      label={text('Mailboxes and mail storage', 'صناديق البريد وملفاتها')}
                    />
                    <Switch
                      checked={scopeFtp}
                      onCheckedChange={setScopeFtp}
                      label={text('Public FTP directories', 'مجلدات FTP العامة')}
                    />
                    <Switch
                      checked={scopeWeb}
                      onCheckedChange={setScopeWeb}
                      label={text('Public web roots', 'مجلدات الويب العامة')}
                    />
                  </div>
                </CardBody>
                <CardFooter>
                  <Button
                    variant="primary"
                    leadingIcon={<Save className="size-4" aria-hidden="true" />}
                    loading={saving}
                    onClick={() => void handleSaveScope()}
                  >
                    {text('Save scan scope', 'حفظ نطاق الفحص')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
        ]}
      />

      <Dialog
        open={scanOpen}
        onOpenChange={setScanOpen}
        title={text('Start ClamAV scan', 'بدء فحص ClamAV')}
        description={text(
          'Select a hosted account to scan using the configured directory scope.',
          'اختر حسابًا مستضافًا لفحصه وفق نطاق المجلدات المحدد.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setScanOpen(false)} disabled={saving}>
              {text('Cancel', 'إلغاء')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleStartScan()}>
              {text('Start scan', 'بدء الفحص')}
            </Button>
          </>
        }
      >
        <Field label={text('Target account', 'الحساب المستهدف')}>
          {({ id }) => (
            <Select
              id={id}
              value={scanAccount}
              onValueChange={setScanAccount}
              options={(av?.accounts ?? []).map((a) => ({ value: a.username, label: a.username }))}
            />
          )}
        </Field>
      </Dialog>

      <Dialog
        open={Boolean(selectedScan)}
        onOpenChange={(open) => {
          if (!open) setSelectedScan(null)
        }}
        title={text('Infected file findings', 'الملفات المصابة المرصودة')}
        description={selectedScan?.account ?? undefined}
        footer={
          <Button variant="secondary" onClick={() => setSelectedScan(null)}>
            {text('Close', 'إغلاق')}
          </Button>
        }
      >
        {selectedScan && (
          <div className="space-y-3">
            {selectedScan.infected.map((finding) => (
              <div
                key={finding.path}
                className="flex flex-wrap items-center justify-between gap-3 rounded-control border border-bad-line bg-bad-soft p-3"
              >
                <div className="min-w-0 flex-1">
                  <div className="font-mono text-[13px] font-semibold text-text break-all">
                    <Bdi>{finding.path}</Bdi>
                  </div>
                  <div className="font-mono text-[12px] text-bad">
                    <Bdi>{finding.signature}</Bdi>
                  </div>
                </div>
                {selectedScan.account && (
                  <div className="flex items-center gap-2">
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<ShieldAlert className="size-3.5" aria-hidden="true" />}
                      disabled={saving}
                      onClick={() => void handleRemediate('quarantine', selectedScan.account!, finding.path)}
                    >
                      {text('Quarantine', 'حجر')}
                    </Button>
                    <Button
                      variant="danger"
                      size="sm"
                      leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
                      disabled={saving}
                      onClick={() => void handleRemediate('delete', selectedScan.account!, finding.path)}
                    >
                      {text('Delete', 'حذف')}
                    </Button>
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </Dialog>
    </SecurityPageShell>
  )
}
