import { useCallback, useMemo, useState } from 'react'
import { Download, Play, RefreshCw, RotateCcw, Save, ShieldAlert, Trash2 } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CutNotice,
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
  type RowAction,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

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
  const { locale, t, formatTs, formatNum } = useSecurityText()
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
        title: t('xwhmSecurity.antivirus.clamavScanQueued'),
        description: scanAccount,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.antivirus.scanCouldNotStart'),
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
        title: t('xwhmSecurity.antivirus.signatureUpdateQueued'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.antivirus.signatureUpdateFailed'),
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
            ? t('xwhmSecurity.antivirus.fileMovedQuarantine')
            : t('xwhmSecurity.antivirus.infectedFileDeleted'),
        description: path,
      })
      setSelectedScan(null)
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.antivirus.remediationFailed'),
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
            ? t('xwhmSecurity.antivirus.fileRestoredOriginalPath')
            : t('xwhmSecurity.antivirus.quarantinedFileDeleted'),
        description: entry.path,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title:
          action === 'restore'
            ? t('xwhmSecurity.antivirus.restoreFailed')
            : t('xwhmSecurity.antivirus.deleteFailed'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }, [loadData, locale, pushToast, t])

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
        title: t('xwhmSecurity.antivirus.antivirusScanScopeSaved'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.saveFailed'),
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
        header: t('xwhmSecurity.common.account'),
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
        header: t('xwhmSecurity.antivirus.started'),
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
        header: t('xwhmSecurity.antivirus.scannedInfected'),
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
        header: t('xwhmSecurity.common.result'),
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
    ],
    [t, formatTs, formatNum],
  )

  const scanActions: readonly RowAction<AntivirusScanView>[] = [
    {
      id: 'findings',
      action: (row) => row.infected.length > 0 && (
        <Button variant="secondary" size="sm" onClick={() => setSelectedScan(row)}>
          {t('xwhmSecurity.antivirus.reviewFindings')}
        </Button>
      ),
    },
  ]

  const quarantineColumns = useMemo<DataTableColumn<QuarantineEntry>[]>(
    () => [
      {
        id: 'path',
        header: t('xwhmSecurity.antivirus.file'),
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
        header: t('xwhmSecurity.common.account'),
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
        header: t('xwhmSecurity.antivirus.quarantined'),
        sortValue: (row) => row.quarantinedAt,
        mobileRole: 'metric',
        cell: (row) => (
          <span className="text-[13px] text-text-2" data-ds-ts="true">
            <Bdi>{formatTs(row.quarantinedAt)}</Bdi>
          </span>
        ),
      },
    ],
    [t, formatTs],
  )

  const quarantineActions: readonly RowAction<QuarantineEntry>[] = [
    {
      id: 'restore',
      action: (row) => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<RotateCcw className="size-3.5" aria-hidden="true" />}
          disabled={saving}
          aria-label={t('xwhmSecurity.antivirus.restorePath', { path: row.path })}
          onClick={() => void handleQuarantined('restore', row)}
        >
          {t('xwhmSecurity.antivirus.restore')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: (row) => (
        <Button
          variant="danger"
          size="sm"
          leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
          disabled={saving}
          aria-label={t('xwhmSecurity.antivirus.deletePath', { path: row.path })}
          onClick={() => void handleQuarantined('delete', row)}
        >
          {t('common.delete')}
        </Button>
      ),
    },
  ]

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
                  ? t('xwhmSecurity.antivirus.clamavNotInstalled')
                  : t('common.unavailable')
            }
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('xwhmSecurity.antivirus.startScan'),
        icon: <Play className="size-4" aria-hidden="true" />,
        disabled: !av || av.engine.state !== 'read' || av.accounts.length === 0,
        onClick: () => setScanOpen(true),
      }}
      secondaryActions={[
        {
          id: 'update',
          label: t('xwhmSecurity.antivirus.updateSignaturesFreshclam'),
          icon: <Download className="size-4" aria-hidden="true" />,
          disabled: !av?.updater.present,
          onSelect: () => void handleUpdateSignatures(),
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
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
            label: t('xwhmSecurity.antivirus.scanHistoryCount', {
              count: formatNum(av?.scans.length ?? 0),
            }),
            content: av ? (
              <div className="space-y-6">
                <DataTable
                  rows={av.scans}
                  columns={scanColumns}
                  rowActions={scanActions}
                  getRowId={(row) => row.jobId}
                  getRowLabel={(row) => row.account ?? row.jobId}
                  toolbarExtra={<span className="text-[13px] text-muted">{t('xwhmSecurity.antivirus.lastScansShown')}</span>}
                  searchPlaceholder={t('xwhmSecurity.antivirus.searchScansAccount')}
                  searchMatcher={(row, q) => (row.account?.toLowerCase().includes(q) ?? false)}
                  emptyTitle={t('xwhmSecurity.antivirus.noAntivirusScansRecorded')}
                  emptyDescription={t('xwhmSecurity.antivirus.runOndemandClamavScanAny')}
                />
                <FactGrid
                  items={[
                    {
                      id: 'engine',
                      label: t('xwhmSecurity.antivirus.clamavEngine'),
                      value: av.engine.version ?? (av.engine.state === 'read'
                        ? t('common.unknown')
                        : av.engine.state === 'not_installed'
                          ? t('security.engineState.notInstalled')
                          : t('security.engineState.unavailable')),
                      technical: av.engine.version !== null,
                    },
                    {
                      id: 'sigVer',
                      label: t('xwhmSecurity.antivirus.signatureDatabase'),
                      value: av.engine.signatureVersion !== null ? `#${String(av.engine.signatureVersion)}` : '—',
                      technical: true,
                    },
                    {
                      id: 'sigDate',
                      label: t('xwhmSecurity.antivirus.signatureDate'),
                      value: av.engine.signatureDate ? formatTs(av.engine.signatureDate) : t('common.unavailable'),
                    },
                    {
                      id: 'updater',
                      label: t('xwhmSecurity.antivirus.freshclamUpdater'),
                      value: av.updater.present ? t('xwhmSecurity.antivirus.available') : t('common.unavailable'),
                    },
                  ]}
                />
              </div>
            ) : (
              <HostNoticeCard
                title={t('xwhmSecurity.antivirus.clamavObservationUnavailable')}
                message={t('xwhmSecurity.antivirus.connectHostAgentInspectClamav')}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'quarantine',
            label: t('xwhmSecurity.antivirus.quarantineCount', {
              count: formatNum(av?.quarantine.length ?? 0),
            }),
            content: (
              <DataTable
                rows={av?.quarantine ?? []}
                columns={quarantineColumns}
                rowActions={quarantineActions}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.path}
                searchPlaceholder={t('xwhmSecurity.antivirus.searchFileAccount')}
                searchMatcher={(row, q) =>
                  row.path.toLowerCase().includes(q) || row.account.toLowerCase().includes(q)
                }
                emptyTitle={t('xwhmSecurity.antivirus.noFilesQuarantine')}
                emptyDescription={t('xwhmSecurity.antivirus.filesQuarantineScanFindingsAppear')}
              />
            ),
          },
          {
            value: 'scope',
            label: t('xwhmSecurity.antivirus.scanScopePolicy'),
            content: (
              <Card>
                <CardHeader
                  title={t('xwhmSecurity.antivirus.defaultScanDirectories')}
                  subtitle={t('xwhmSecurity.antivirus.selectWhichDirectoriesInsideEach')}
                />
                <CardBody>
                  <LiveFormNotice form={scopeForm} className="mb-4" />
                  <div className="grid gap-x-8 gap-y-4 sm:grid-cols-2">
                    <Switch
                      checked={scopeHome}
                      onCheckedChange={setScopeHome}
                      label={t('xwhmSecurity.antivirus.entireAccountHomeDirectory')}
                    />
                    <Switch
                      checked={scopeMail}
                      onCheckedChange={setScopeMail}
                      label={t('xwhmSecurity.antivirus.mailboxesMailStorage')}
                    />
                    <Switch
                      checked={scopeFtp}
                      onCheckedChange={setScopeFtp}
                      label={t('xwhmSecurity.antivirus.publicFtpDirectories')}
                    />
                    <Switch
                      checked={scopeWeb}
                      onCheckedChange={setScopeWeb}
                      label={t('xwhmSecurity.antivirus.publicWebRoots')}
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
                    {t('xwhmSecurity.antivirus.saveScanScope')}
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
        title={t('xwhmSecurity.antivirus.startClamavScan')}
        description={t('xwhmSecurity.antivirus.selectHostedAccountScanUsing')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setScanOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleStartScan()}>
              {t('xwhmSecurity.antivirus.startScan')}
            </Button>
          </>
        }
      >
        <Field label={t('xwhmSecurity.antivirus.targetAccount')}>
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
        title={t('xwhmSecurity.antivirus.infectedFileFindings')}
        description={selectedScan?.account ?? undefined}
        footer={
          <Button variant="secondary" onClick={() => setSelectedScan(null)}>
            {t('common.close')}
          </Button>
        }
      >
        {selectedScan && (
          <div className="space-y-3">
            {(selectedScan.summary?.infectedFiles ?? 0) > selectedScan.infected.length && <CutNotice shown={selectedScan.infected.length} />}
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
                      {t('xwhmSecurity.antivirus.quarantine')}
                    </Button>
                    <Button
                      variant="danger"
                      size="sm"
                      leadingIcon={<Trash2 className="size-3.5" aria-hidden="true" />}
                      disabled={saving}
                      onClick={() => void handleRemediate('delete', selectedScan.account!, finding.path)}
                    >
                      {t('common.delete')}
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
