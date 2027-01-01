import { Bdi, Card, CardBody, CardHeader, DataTable, DateCell, ErrorState, OptionCards, Skeleton, StatusBadge } from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import './messages.ts'
import { useChange } from './protection/change.ts'
import type { WatchMode } from './protection/Outgoing.tsx'

const PATH = '/api/server/sec/domain-proof'

interface ProofView {
  readonly revision: string
  readonly policy: { readonly mode: WatchMode }
  readonly unproven: readonly { readonly name: string; readonly account: string | null; readonly at: string; readonly added: boolean }[]
}

/** Whether an account has to prove that a domain is its own before the server serves it. */
export function DomainProof() {
  const { t, locale, formatTs } = useSecurityText()
  const { data, error, reload } = useLiveResource(signal => apiGet<ProofView>(PATH, { signal }), { topics: ['state'] })
  const { saving, change } = useChange(reload)
  if (!data) return error ? <ErrorState message={describeApiError(error, locale).message} onRetry={() => void reload()} /> : <Skeleton heightClass="h-60" />
  return (
    <div className="space-y-6">
      <Card>
        <CardHeader title={t('xwhmSecurity.domainProof.title')} subtitle={t('xwhmSecurity.domainProof.hint')} />
        <CardBody>
          <OptionCards inRow legend={t('xwhmSecurity.domainProof.without')} value={data.policy.mode} disabled={saving}
            onChange={mode => void change(() => apiPut(PATH, { policy: { mode }, expectedRevision: data.revision }), t('xwhmSecurity.domainProof.saved'))}
            options={[
              { value: 'off', title: t('xwhmSecurity.domainProof.off'), note: t('xwhmSecurity.domainProof.offHint') },
              { value: 'watch', title: t('xwhmSecurity.domainProof.watch'), note: t('xwhmSecurity.domainProof.watchHint') },
              { value: 'block', title: t('xwhmSecurity.domainProof.block'), note: t('xwhmSecurity.domainProof.blockHint') },
            ]} />
        </CardBody>
      </Card>
      <DataTable rows={data.unproven} getRowId={row => `${row.account ?? ''} ${row.name}`} getRowLabel={row => row.name}
        searchPlaceholder={t('xwhmSecurity.domainProof.search')}
        emptyTitle={t('xwhmSecurity.domainProof.none')} emptyDescription={t('xwhmSecurity.domainProof.noneHint')}
        columns={[
          { id: 'name', header: t('xwhmSecurity.domainProof.domain'), sortValue: row => row.name, mobileRole: 'primary', cell: row => <Bdi className="font-semibold wrap-anywhere">{row.name}</Bdi> },
          { id: 'account', header: t('xwhmSecurity.common.account'), sortValue: row => row.account ?? '', mobileRole: 'detail', phone: 'under', cell: row => <Bdi>{row.account ?? '—'}</Bdi> },
          { id: 'at', header: t('xwhmSecurity.domainProof.asked'), sortValue: row => row.at, mobileRole: 'detail', phone: 'under', cell: row => <DateCell>{formatTs(row.at)}</DateCell> },
          {
            id: 'added', header: t('xwhmSecurity.protection.whatHappened'), sortValue: row => Number(row.added), mobileRole: 'detail', phone: 'opposite',
            cell: row => row.added
              ? <StatusBadge tone="neutral" label={t('xwhmSecurity.domainProof.added')} />
              : <StatusBadge tone="bad" label={t('xwhmSecurity.domainProof.refused')} />,
          },
        ]} />
    </div>
  )
}
