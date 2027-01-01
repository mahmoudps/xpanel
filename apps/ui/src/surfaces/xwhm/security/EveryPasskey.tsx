import { useState } from 'react'
import { Bdi, Button, ConfirmDialog, DataTable, DateCell, ErrorState, Skeleton, useToast } from '../../../components/index.ts'
import { apiDelete, apiGet } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import './messages.ts'

const PATH = '/api/server/sec/passkeys'

interface Row {
  readonly id: string
  readonly username: string | null
  readonly name: string
  readonly createdAt: string
  readonly lastUsedAt: string | null
}

/** The passkeys of everybody, so that the administrator can take out one of a lost device. */
export function EveryPasskey() {
  const { t, locale, formatTs } = useSecurityText()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(signal => apiGet<{ readonly passkeys: readonly Row[] }>(PATH, { signal }))
  const [removing, setRemoving] = useState<Row | null>(null)
  if (!data) return error ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} /> : <Skeleton heightClass="h-60" />
  return <>
    <DataTable rows={data.passkeys} getRowId={row => row.id} getRowLabel={row => row.name}
      searchPlaceholder={t('xwhmSecurity.signIn.searchPasskeys')} searchMatcher={(row, query) => `${row.username} ${row.name}`.toLowerCase().includes(query)}
      emptyTitle={t('xwhmSecurity.signIn.noPasskeys')} emptyDescription={t('xwhmSecurity.signIn.noPasskeysHint')}
      columns={[
        { id: 'user', header: t('xwhmSecurity.signIn.passkeyOf'), sortValue: row => row.username ?? '', mobileRole: 'primary', cell: row => <Bdi className="font-semibold wrap-anywhere">{row.username ?? '—'}</Bdi> },
        { id: 'name', header: t('xwhmSecurity.signIn.passkeyDevice'), sortValue: row => row.name, mobileRole: 'detail', phone: 'under', cell: row => <Bdi className="wrap-anywhere">{row.name}</Bdi> },
        { id: 'created', header: t('xwhmSecurity.signIn.passkeyAdded'), sortValue: row => row.createdAt, mobileRole: 'detail', cell: row => <DateCell>{formatTs(row.createdAt)}</DateCell> },
        { id: 'used', header: t('xwhmSecurity.signIn.passkeyUsed'), sortValue: row => row.lastUsedAt ?? '', mobileRole: 'detail', cell: row => row.lastUsedAt ? <DateCell>{formatTs(row.lastUsedAt)}</DateCell> : '—' },
      ]}
      rowActions={[{
        id: 'remove',
        action: row => <Button variant="secondary" size="sm" onClick={() => setRemoving(row)}>{t('xwhmSecurity.signIn.removePasskey')}</Button>,
      }]} />
    <ConfirmDialog open={removing !== null} onOpenChange={open => { if (!open) setRemoving(null) }} destructive reversible={false}
      title={t('xwhmSecurity.signIn.removePasskeyTitle')} description={t('xwhmSecurity.signIn.removePasskeyEffect')} targetLabel={`${removing?.username ?? ''} · ${removing?.name ?? ''}`}
      confirmLabel={t('xwhmSecurity.signIn.removePasskey')}
      onConfirm={async () => {
        await apiDelete(`${PATH}/${removing?.id}`)
        pushToast({ tone: 'ok', title: t('xwhmSecurity.signIn.passkeyRemoved') })
        await reload()
      }} />
  </>
}
