import { ShieldPlus, UserMinus } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, ConfirmDialog, DataTable, ErrorState, Select, Skeleton, StatusBadge, useToast } from '../../../components/index.ts'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { PolicyCard, type PolicyView } from '../server/PolicyCard.tsx'
import { extractErrorInfo } from '../server/shared.tsx'
import './messages.ts'

interface AppliedView extends PolicyView {
  readonly application: 'applied' | 'drift' | 'unavailable' | 'unmanaged'
}

function Application({ state }: { readonly state: AppliedView['application'] }) {
  const { locale } = useI18n()
  const label = {
    applied: translate(locale, 'xwhmSecurity.accessPolicies.serverMatchesSavedChoice'),
    drift: translate(locale, 'xwhmSecurity.accessPolicies.serverDiffersSavedChoice'),
    unavailable: translate(locale, 'xwhmSecurity.accessPolicies.serverStateCouldNotRead'),
    unmanaged: translate(locale, 'xwhmSecurity.accessPolicies.distributionInstalled'),
  }[state]
  return <StatusBadge tone={state === 'applied' ? 'ok' : state === 'unmanaged' ? 'neutral' : 'warn'} label={label} />
}

/** Keeps accounts from sending mail past this server's own mail service. */
export function SmtpRestrictionCard() {
  const { locale } = useI18n()
  return (
    <PolicyCard<AppliedView>
      endpoint="/api/server/sec/smtp-restrictions"
      title={translate(locale, 'xwhmSecurity.accessPolicies.directOutgoingSmtp')}
      subtitle={translate(locale, 'xwhmSecurity.accessPolicies.compromisedSiteOftenSendsSpam')}
      observed={(view) => <Application state={view.application} />}
      fields={() => [{
        id: 'enabled', kind: 'switch', initial: false,
        label: translate(locale, 'xwhmSecurity.accessPolicies.blockAccountsPorts25465'),
        hint: translate(locale, 'xwhmSecurity.accessPolicies.mailThroughServerKeepsWorking'),
      }]}
    />
  )
}

/** Keeps accounts and their websites from the address where a cloud provider hands out the server's own keys. */
export function CloudMetadataCard() {
  const { locale } = useI18n()
  return (
    <PolicyCard<AppliedView>
      endpoint="/api/server/sec/cloud-metadata"
      title={translate(locale, 'xwhmSecurity.accessPolicies.cloudMetadata')}
      subtitle={translate(locale, 'xwhmSecurity.accessPolicies.cloudMetadataHint')}
      observed={(view) => <Application state={view.application} />}
      fields={() => [{
        id: 'enabled', kind: 'switch', initial: true,
        label: translate(locale, 'xwhmSecurity.accessPolicies.blockCloudMetadata'),
        hint: translate(locale, 'xwhmSecurity.accessPolicies.blockCloudMetadataHint'),
      }]}
    />
  )
}

interface TracerouteView extends AppliedView {
  readonly tools: readonly { readonly path: string; readonly mode: string }[]
}

export function TracerouteCard() {
  const { locale } = useI18n()
  return (
    <PolicyCard<TracerouteView>
      endpoint="/api/server/sec/traceroute"
      title="Traceroute"
      subtitle={translate(locale, 'xwhmSecurity.accessPolicies.tracerouteShowsNetworkPathRouters')}
      observed={(view) => view.tools.length > 0
        ? (
            <div className="flex flex-wrap items-center gap-2">
              <Application state={view.application} />
              {view.tools.map(tool => <Bdi key={tool.path} className="font-mono text-[12px] text-text-2">{tool.path} {tool.mode}</Bdi>)}
            </div>
          )
        : <StatusBadge tone="neutral" label={translate(locale, 'xwhmSecurity.accessPolicies.noTracerouteProgramInstalled')} />}
      // Until a choice is saved the programs stay as the distribution installed them: open.
      fields={() => [{ id: 'allowed', kind: 'switch', initial: true, label: translate(locale, 'xwhmSecurity.accessPolicies.accountsMayUseTraceroute') }]}
    />
  )
}

interface GroupView {
  readonly group: string
  readonly state: 'read' | 'group_missing'
  readonly members: readonly { readonly username: string; readonly account: boolean }[]
  readonly accounts: readonly { readonly username: string; readonly member: boolean }[]
}

const GROUP = '/api/server/sec/admin-group'

/** Hosting accounts that may become root with sudo. */
export function AdminGroup() {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const { data, error, reload } = useLiveResource(
    (signal) => apiGet<GroupView>(GROUP, { signal }),
    { deps: [locale], topics: ['state', 'host:ssh'] },
  )
  const [picked, setPicked] = useState('')
  const [pending, setPending] = useState<{ action: 'add' | 'remove'; username: string } | null>(null)
  if (error) return <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
  if (!data) return <Skeleton heightClass="h-60" />
  const open = data.accounts.filter(account => !account.member)
  return (
    <>
      <DataTable
        rows={data.members}
        getRowId={(row) => row.username}
        getRowLabel={(row) => row.username}
        toolbarExtra={data.state === 'read' && (
          <div className="flex flex-wrap items-center gap-2">
            <Select
              ariaLabel={translate(locale, 'xwhmSecurity.common.account')}
              placeholder={translate(locale, 'xwhmSecurity.accessPolicies.chooseAccount')}
              value={picked}
              onValueChange={setPicked}
              options={open.map(account => ({ value: account.username, label: account.username, technical: true }))}
            />
            <Button
              variant="primary"
              leadingIcon={<ShieldPlus className="size-4" />}
              disabled={!open.some(account => account.username === picked)}
              onClick={() => setPending({ action: 'add', username: picked })}
            >
              {translate(locale, 'xwhmSecurity.accessPolicies.makeAdministrator')}
            </Button>
          </div>
        )}
        emptyTitle={data.state === 'read'
          ? translate(locale, 'xwhmSecurity.accessPolicies.noMembersGroupGroup', { group: data.group })
          : translate(locale, 'xwhmSecurity.accessPolicies.groupGroupDoesNotExist', { group: data.group })}
        emptyDescription={translate(locale, 'xwhmSecurity.accessPolicies.membersGroupBecomeRootSudo')}
        columns={[
          { id: 'user', header: translate(locale, 'xwhmSecurity.accessPolicies.membersGroup', { group: data.group }), mobileRole: 'primary', sortValue: (row) => row.username, cell: (row) => <Bdi className="font-mono font-medium text-text">{row.username}</Bdi> },
          { id: 'kind', header: translate(locale, 'xwhmSecurity.common.kind'), mobileRole: 'secondary', cell: (row) => row.account ? translate(locale, 'xwhmSecurity.accessPolicies.hostingAccount') : translate(locale, 'xwhmSecurity.accessPolicies.systemUserManagedServer') },
        ]}
        rowActions={[{
          id: 'remove',
          action: (row) => row.account && (
            <Button size="sm" variant="danger" leadingIcon={<UserMinus className="size-4" />} onClick={() => setPending({ action: 'remove', username: row.username })}>
              {translate(locale, 'xwhmSecurity.common.remove')}
            </Button>
          ),
        }]}
      />
      <ConfirmDialog
        reversible
        open={pending !== null}
        onOpenChange={(next) => { if (!next) setPending(null) }}
        title={pending?.action === 'add' ? translate(locale, 'xwhmSecurity.accessPolicies.giveAccountRootAccess') : translate(locale, 'xwhmSecurity.accessPolicies.removeRootAccess')}
        description={pending?.action === 'add'
          ? translate(locale, 'xwhmSecurity.accessPolicies.accountReadChangeEverythingServer')
          : translate(locale, 'xwhmSecurity.accessPolicies.accountNoLongerActRoot')}
        targetLabel={pending?.username ?? ''}
        confirmLabel={pending?.action === 'add' ? translate(locale, 'xwhmSecurity.accessPolicies.giveAccess') : translate(locale, 'xwhmSecurity.accessPolicies.removeAccess')}
        destructive
        onConfirm={async () => {
          if (!pending) return
          await apiPost(GROUP, pending)
          setPicked('')
          pushToast({ tone: 'ok', title: translate(locale, 'xwhmSecurity.accessPolicies.administratorGroupChanged'), description: pending.username })
          await reload()
        }}
      />
    </>
  )
}
