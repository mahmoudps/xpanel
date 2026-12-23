import { useState } from 'react'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { stateLabel } from '../../../lib/state-labels.ts'
import { extractErrorMessage } from './shared.tsx'
import './messages.ts'

interface ActivityRow {
  readonly id: string
  readonly at: string
  readonly caller: string
  readonly kind: 'owner' | 'team'
  readonly action: string
  readonly label: string
  readonly target: string
  readonly outcome: string
}

/** What the owner and the team members changed in this account, newest first. */
export function TeamActivity() {
  const { locale, t } = useI18n()
  const [before, setBefore] = useState<string | null>(null)
  const { data, loading, error, reload } = useLiveResource(
    signal => apiGet<{ entries: readonly ActivityRow[] }>(`/api/account/team-audit${before ? `?before=${before}` : ''}`, { signal }),
    { deps: [before] },
  )
  const entries = data?.entries ?? []
  const columns: readonly DataTableColumn<ActivityRow>[] = [
    {
      id: 'action',
      header: translate(locale, 'xpanelGeneral.teamActivity.action'),
      mobileRole: 'primary',
      cell: row => (
        <div className="min-w-0">
          <span className="block wrap-anywhere text-text">{row.label}</span>
          <Bdi className="block wrap-anywhere font-mono text-[12px] text-muted">{row.action}</Bdi>
          <Bdi className="block wrap-anywhere text-[13px] text-muted">{row.target}</Bdi>
        </div>
      ),
    },
    {
      id: 'caller',
      header: translate(locale, 'xpanelGeneral.teamActivity.user'),
      className: 'sm:min-w-36',
      mobileRole: 'secondary',
      cell: row => <span><Bdi>{row.caller}</Bdi> ({row.kind === 'owner' ? translate(locale, 'xpanelGeneral.teamActivity.owner') : translate(locale, 'xpanelGeneral.teamActivity.team')})</span>,
    },
    { id: 'at', header: translate(locale, 'xpanelGeneral.teamActivity.time'), mobileRole: 'secondary', cell: row => <DateCell>{formatDateTime(row.at, locale)}</DateCell> },
    {
      id: 'outcome',
      header: t('common.status'),
      align: 'end',
      mobileRole: 'metric',
      cell: row => <StatusBadge tone={row.outcome === 'ok' ? 'ok' : 'bad'} label={stateLabel(locale, row.outcome)} />,
    },
  ]

  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xpanelGeneral.teamActivity.accountActivity')}
        actions={
          <div className="flex gap-2">
            {before && <Button size="sm" variant="secondary" onClick={() => setBefore(null)}>{translate(locale, 'xpanelGeneral.teamActivity.newest')}</Button>}
            <Button size="sm" variant="secondary" disabled={entries.length < 50} onClick={() => setBefore(entries[entries.length - 1]?.id ?? null)}>{translate(locale, 'xpanelGeneral.teamActivity.older')}</Button>
          </div>
        }
      />
      <CardBody>
        {error && !data ? (
          <ErrorState message={extractErrorMessage(error, locale).message} onRetry={() => void reload()} />
        ) : loading && !data ? (
          <TableSkeleton rows={5} columns={4} />
        ) : (
          <DataTable
            rows={entries}
            columns={columns}
            getRowId={row => row.id}
            getRowLabel={row => `${row.action} ${row.caller} ${row.target}`}
            searchable
            emptyTitle={translate(locale, 'xpanelGeneral.teamActivity.noActivityRecorded')}
            emptyDescription={translate(locale, 'xpanelGeneral.teamActivity.signinsChangesAccountAppearHere')}
          />
        )}
      </CardBody>
    </Card>
  )
}
