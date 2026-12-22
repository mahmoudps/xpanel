import { useCallback, useMemo, useState } from 'react'
import { RefreshCw, Wrench } from 'lucide-react'
import {
  Bdi,
  Button,
  DataTable,
  StatusBadge,
  Tabs,
  useToast,
  type DataTableColumn,
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { FactGrid, HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

interface ConfigHealthTarget {
  readonly token: string
  readonly path: string
  readonly reason: 'missing' | 'content_mismatch' | 'metadata_mismatch'
  readonly expectedChecksum: string
  readonly observedChecksum: string | null
}

interface ConfigHealthTest {
  readonly name: string
  readonly state: 'passed' | 'failed' | 'unavailable'
  readonly exitCode: number | null
}

interface ConfigurationHealthView {
  readonly state: 'read' | 'unavailable'
  readonly observedAt: string
  readonly revision: string | null
  readonly generation: { readonly id: number; readonly checksum: string } | null
  readonly desired: { readonly revision: number } | null
  readonly drift: 'clean' | 'drift' | 'unavailable'
  readonly manifest: 'linked' | 'missing' | 'unavailable'
  readonly managedFiles: number | null
  readonly targets: readonly ConfigHealthTarget[]
  readonly tests: readonly ConfigHealthTest[]
  readonly canRepair: boolean
  readonly repairReason: 'ready' | 'provider_unavailable' | 'no_drift' | 'observation_unavailable' | 'pending_changes'
}

export function ConfigHealthPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'tests' | 'drift'>('tests')
  const { data: health, loading, error, reload: loadData } = useLiveResource((signal) =>
    apiGet<ConfigurationHealthView>('/api/server/configuration-health', { signal }),
  )
  const [repairingToken, setRepairingToken] = useState<string | null>(null)

  const handleRepair = useCallback(async (target: ConfigHealthTarget) => {
    if (!health?.generation) return
    setRepairingToken(target.token)
    try {
      await apiPost<{ outcome: string; view: ConfigurationHealthView }>(
        '/api/server/configuration-health/repair',
        {
          target: target.token,
          expectedGenerationId: health.generation.id,
          expectedGenerationChecksum: health.generation.checksum,
        },
      )
      await loadData()
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.configHealth.configurationFileRepaired'),
        description: target.path,
      })
    } catch (err) {
      const info = describeApiError(err, locale)
      pushToast({
        tone: info.unknownOutcome ? 'warn' : 'bad',
        title: t('xwhmSecurity.configHealth.couldNotRepairFile'),
        description: info.message,
      })
    } finally {
      setRepairingToken(null)
    }
  }, [health, loadData, locale, pushToast, t])

  const testColumns = useMemo<DataTableColumn<ConfigHealthTest>[]>(
    () => [
      {
        id: 'name',
        header: t('xwhmSecurity.configHealth.configurationCheck'),
        sortValue: (row) => row.name,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{row.name}</Bdi>
          </span>
        ),
      },
      {
        id: 'exitCode',
        header: t('xwhmSecurity.configHealth.exitCode'),
        numeric: true,
        sortValue: (row) => row.exitCode ?? -1,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono tabular-nums text-text-2">
            {row.exitCode === null ? '—' : formatNum(row.exitCode)}
          </span>
        ),
      },
      {
        id: 'state',
        header: t('xwhmSecurity.common.result'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => {
          const tone: StatusTone = row.state === 'passed' ? 'ok' : row.state === 'failed' ? 'bad' : 'warn'
          const label =
            row.state === 'passed'
              ? t('xwhmSecurity.configHealth.passed')
              : row.state === 'failed'
                ? t('common.failed')
                : t('common.unavailable')
          return <StatusBadge tone={tone} label={label} />
        },
      },
    ],
    [t, formatNum],
  )

  const targetColumns = useMemo<DataTableColumn<ConfigHealthTarget>[]>(
    () => [
      {
        id: 'path',
        header: t('xwhmSecurity.configHealth.managedFilePath'),
        sortValue: (row) => row.path,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono text-[13px] text-text">
            <Bdi>{row.path}</Bdi>
          </span>
        ),
      },
      {
        id: 'reason',
        header: t('xwhmSecurity.configHealth.driftReason'),
        sortValue: (row) => row.reason,
        mobileRole: 'secondary',
        cell: (row) => {
          const label =
            row.reason === 'missing'
              ? t('xwhmSecurity.common.missing')
              : row.reason === 'content_mismatch'
                ? t('xwhmSecurity.configHealth.contentMismatch')
                : t('xwhmSecurity.configHealth.metadataMismatch')
          return <StatusBadge tone="warn" label={label} />
        },
      },
      {
        id: 'checksum',
        header: t('xwhmSecurity.configHealth.expectedDigest'),
        mobileRole: 'metric',
        cell: (row) => (
          <span className="font-mono text-[12px] text-muted">
            <Bdi>{row.expectedChecksum.slice(0, 12)}</Bdi>
          </span>
        ),
      },
      {
        id: 'actions',
        header: t('xwhmSecurity.common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="secondary"
              size="sm"
              loading={repairingToken === row.token}
              disabled={!health?.canRepair || repairingToken !== null}
              leadingIcon={<Wrench className="size-3.5" aria-hidden="true" />}
              onClick={() => void handleRepair(row)}
            >
              {t('xwhmSecurity.configHealth.repairFile')}
            </Button>
          </div>
        ),
      },
    ],
    [t, handleRepair, health?.canRepair, repairingToken],
  )

  const statusPill = useMemo(() => {
    if (!health) return undefined
    if (health.state === 'unavailable') {
      return <StatusBadge tone="warn" label={t('xwhmSecurity.common.hostgated')} />
    }
    if (health.drift === 'clean' && health.tests.every((t) => t.state === 'passed')) {
      return <StatusBadge tone="ok" label={t('xwhmSecurity.configHealth.cleanVerified')} />
    }
    if (health.drift === 'drift' || health.tests.some((t) => t.state === 'failed')) {
      return <StatusBadge tone="bad" label={t('xwhmSecurity.configHealth.driftDetected')} />
    }
    return <StatusBadge tone="info" label={t('xwhmSecurity.configHealth.checked')} />
  }, [health, t])

  return (
    <SecurityPageShell
      {...props}
      statusPill={statusPill}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: t('xwhmSecurity.common.checkAgain'),
        icon: <RefreshCw className="size-4" aria-hidden="true" />,
        onClick: () => void loadData(),
      }}
    >
      {health && health.state === 'unavailable' ? (
        <HostNoticeCard
          title={t('xwhmSecurity.configHealth.configurationObservationsUnavailable')}
          message={t('xwhmSecurity.configHealth.hostAgentCouldNotInspect')}
          onRefresh={() => void loadData()}
        />
      ) : health ? (
        <Tabs
          value={tab}
          onValueChange={(next) => setTab(next as 'tests' | 'drift')}
          items={[
            {
              value: 'tests',
              label: t('xwhmSecurity.configHealth.syntaxTestsCount', {
                count: formatNum(health.tests.length),
              }),
              content: (
                <div className="space-y-6">
                  <DataTable
                    rows={health.tests}
                    columns={testColumns}
                    getRowId={(row) => row.name}
                    getRowLabel={(row) => row.name}
                    searchPlaceholder={t('xwhmSecurity.common.searchChecks')}
                    searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
                  />
                  <FactGrid
                    columns={4}
                    items={[
                      {
                        id: 'generation',
                        label: t('xwhmSecurity.configHealth.activeGeneration'),
                        value: health.generation ? `#${formatNum(health.generation.id)}` : '—',
                        technical: true,
                      },
                      {
                        id: 'desired',
                        label: t('xwhmSecurity.configHealth.desiredRevision'),
                        value: health.desired ? `#${formatNum(health.desired.revision)}` : '—',
                        technical: true,
                      },
                      {
                        id: 'managedFiles',
                        label: t('xwhmSecurity.configHealth.managedFiles'),
                        value: health.managedFiles !== null ? formatNum(health.managedFiles) : '—',
                      },
                      {
                        id: 'observedAt',
                        label: t('xwhmSecurity.common.lastObserved'),
                        value: (
                          <span data-ds-ts="true">
                            <Bdi>{formatTs(health.observedAt)}</Bdi>
                          </span>
                        ),
                      },
                    ]}
                  />
                </div>
              ),
            },
            {
              value: 'drift',
              label: t('xwhmSecurity.configHealth.managedFileDriftCount', {
                count: formatNum(health.targets.length),
              }),
              content: (
                <DataTable
                  rows={health.targets}
                  columns={targetColumns}
                  getRowId={(row) => row.token}
                  getRowLabel={(row) => row.path}
                  searchPlaceholder={t('xwhmSecurity.configHealth.searchManagedPaths')}
                  searchMatcher={(row, q) => row.path.toLowerCase().includes(q)}
                  emptyTitle={t('xwhmSecurity.configHealth.noConfigurationDriftDetected')}
                  emptyDescription={t('xwhmSecurity.configHealth.allManagedWebMailDns')}
                />
              ),
            },
          ]}
        />
      ) : error ? (
        <HostNoticeCard
          title={t('xwhmSecurity.configHealth.configurationHealthUnavailable')}
          message={describeApiError(error, locale).message}
          tone="bad"
          onRefresh={() => void loadData()}
        />
      ) : null}
    </SecurityPageShell>
  )
}
