import { ArrowUpCircle, Download, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, ConfirmDialog, DataTable, ErrorState, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { JobProgress } from '../../../components/ProgressMeter.tsx'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { PhpLifecycle } from '../../../lib/php-versions.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { extractErrorInfo } from '../server/shared.tsx'
import './messages.ts'

interface LanguageVersion {
  readonly language: 'node' | 'python'
  readonly line: string
  readonly name: string
  readonly lifecycle: PhpLifecycle
  readonly installed: string | null
  readonly newest: string | null
  readonly usedBy: readonly { readonly account: string; readonly name: string }[]
}

interface LanguageVersionsView {
  readonly versions: readonly LanguageVersion[]
  readonly nodeListRead: boolean
}

const BASE = '/api/server/host-tools/language-runtimes'
const SUPPORT_TONE: Readonly<Record<string, 'ok' | 'warn' | 'bad'>> = { active: 'ok', 'security-only': 'warn', 'end-of-life': 'bad' }

/** Node.js and Python versions every account can choose for its applications, beside the server's own. */
export function LanguageVersions() {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<LanguageVersionsView>(BASE, { signal }),
    { deps: [locale], topics: ['state', 'job'] },
  )
  const run = useJobRun()
  const [busy, setBusy] = useState(false)
  const [removing, setRemoving] = useState<LanguageVersion | null>(null)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />

  const install = async (row: LanguageVersion) => {
    setBusy(true)
    try {
      const answer = await apiPost<{ readonly job: { readonly id: string } }>(`${BASE}/${row.language}/${row.line}`, {})
      await run.follow(Promise.resolve(answer)).catch(() => {})
    } catch (err) {
      pushToast({ tone: 'bad', title: extractErrorInfo(err, locale).message })
    } finally {
      setBusy(false)
      void reload()
    }
  }

  return (
    <div className="space-y-4">
      {run.job && <JobProgress job={run.job} />}
      {!data.nodeListRead && (
        <ErrorState tone="warn" message={translate(locale, 'xwhmSoftware.languageVersions.nodeListUnread')} onRetry={() => void reload()} />
      )}
      <DataTable
        rows={data.versions}
        getRowId={(row) => `${row.language}/${row.line}`}
        getRowLabel={(row) => row.name}
        pageSize={20}
        columns={[
          { id: 'name', header: translate(locale, 'xwhmSoftware.common.version'), mobileRole: 'primary', cell: (row) => <Bdi className="font-medium text-text">{row.name}</Bdi> },
          {
            id: 'support',
            header: translate(locale, 'xwhmSoftware.languageVersions.support'),
            mobileRole: 'secondary',
            cell: (row) => (
              <div className="space-y-1">
                <StatusBadge tone={SUPPORT_TONE[row.lifecycle.state] ?? 'neutral'} label={stateLabel(locale, row.lifecycle.state)} />
                {row.lifecycle.securityUntil && (
                  <div className="text-[12px] text-text-2">
                    {translate(locale, 'xwhmSoftware.languageVersions.supportEnds')} <Bdi>{row.lifecycle.securityUntil}</Bdi>
                  </div>
                )}
              </div>
            ),
          },
          {
            id: 'installed',
            header: translate(locale, 'xwhmSoftware.common.installed'),
            mobileRole: 'metric',
            cell: (row) => row.installed
              ? (
                  <div>
                    <Bdi className="font-mono">{row.installed}</Bdi>
                    {row.newest && row.newest !== row.installed && (
                      <div className="text-[12px] text-text-2">
                        {translate(locale, 'xwhmSoftware.languageVersions.newer')} <Bdi className="font-mono">{row.newest}</Bdi>
                      </div>
                    )}
                  </div>
                )
              : <StatusBadge tone="neutral" label={translate(locale, 'xwhmSoftware.common.notInstalled')} />,
          },
          {
            id: 'usedBy',
            header: translate(locale, 'xwhmSoftware.languageVersions.usedBy'),
            cell: (row) => row.usedBy.length === 0
              ? '—'
              : (
                  <div className="space-y-1">
                    {row.usedBy.map(use => (
                      <div key={`${use.account}/${use.name}`}><Bdi className="font-mono text-[13px]">{`${use.account}/${use.name}`}</Bdi></div>
                    ))}
                  </div>
                ),
          },
        ]}
        rowActions={[
          {
            id: 'install',
            action: (row) => !row.installed
              ? <Button size="sm" variant="primary" disabled={busy || !row.newest} leadingIcon={<Download className="size-4" />} onClick={() => void install(row)}>{translate(locale, 'xwhmSoftware.common.install')}</Button>
              : row.newest && row.newest !== row.installed && (
                <Button size="sm" disabled={busy} leadingIcon={<ArrowUpCircle className="size-4" />} onClick={() => void install(row)}>{translate(locale, 'xwhmSoftware.languageVersions.update')}</Button>
              ),
          },
          {
            id: 'delete',
            action: (row) => row.installed && row.usedBy.length === 0 && (
              <Button size="sm" variant="danger" iconOnly aria-label={`${t('common.delete')}: ${row.name}`} disabled={busy} onClick={() => setRemoving(row)}>
                <Trash2 className="size-4" aria-hidden="true" />
              </Button>
            ),
          },
        ]}
      />
      <ConfirmDialog
        reversible
        open={removing !== null}
        onOpenChange={(open) => { if (!open) setRemoving(null) }}
        title={translate(locale, 'xwhmSoftware.languageVersions.removeVersion')}
        description={translate(locale, 'xwhmSoftware.languageVersions.noApplicationRunsOnIt')}
        targetLabel={removing?.name ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (!removing) return
          await apiDelete(`${BASE}/${removing.language}/${removing.line}`)
          pushToast({ tone: 'ok', title: translate(locale, 'xwhmSoftware.languageVersions.versionRemoved') })
          await reload()
        }}
      />
    </div>
  )
}
