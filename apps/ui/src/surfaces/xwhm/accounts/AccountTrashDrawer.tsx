import { ArchiveRestore, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, ConfirmDialog, DataTable, Drawer, ErrorState, TableSkeleton, useToast } from '../../../components/index.ts'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { BULK_LIMIT, type BulkResult } from './BulkChangeDialog.tsx'
import { extractErrorMessage } from './shared.tsx'
import './messages.ts'

export const trashPath = '/api/server/account-trash'

export interface RetainedAccount {
  readonly id: string
  readonly username: string
  readonly primaryDomain: string
  readonly movedAt: string
  readonly retainedImports: number
  readonly restorePending: boolean
  readonly wasSuspended: boolean
}

export interface AccountTrashDrawerProps {
  readonly open: boolean
  readonly onOpenChange: (open: boolean) => void
  /** Reads the account list again after an account came back. */
  readonly onChanged: () => Promise<void> | void
}

/** The accounts in the Trash: each comes back as it was, or is deleted for good. */
export function AccountTrashDrawer({ open, onOpenChange, onChanged }: AccountTrashDrawerProps) {
  const { locale } = useI18n()
  const { pushToast } = useToast()
  const [restoringId, setRestoringId] = useState<string | null>(null)
  const [doomed, setDoomed] = useState<readonly RetainedAccount[]>([])
  const deletion = useJobRun()
  const trash = useLiveResource(
    async (signal) => open
      ? apiGet<{ accounts: readonly RetainedAccount[], revision: number }>(trashPath, { signal })
      : null,
    { deps: [open] },
  )
  const accounts = trash.data?.accounts ?? []

  const restore = async (account: RetainedAccount, revision: number) => {
    setRestoringId(account.id)
    try {
      await apiPost(trashPath, { accountId: account.id, action: 'restore', expectedRevision: revision })
      pushToast({ title: translate(locale, 'xwhmAccounts.accounts.accountRestored'), description: account.username, tone: 'ok' })
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({ title: translate(locale, 'xwhmAccounts.accounts.couldNotRestoreAccount'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      await Promise.all([onChanged(), trash.reload()])
      setRestoringId(null)
    }
  }

  /**
   * Resolves once the accounts are gone from the panel; the job that removes them from the
   * server goes on, and the accounts past one request's limit follow when it ends.
   */
  const deleteForGood = async (targets: readonly RetainedAccount[]): Promise<void> => {
    const batch = targets.slice(0, BULK_LIMIT)
    let reply: BulkResult
    try {
      reply = await apiDelete<BulkResult>(trashPath, { accounts: batch.map(({ id }) => ({ id })) })
    } finally {
      await trash.reload()
    }
    const names = (kept: boolean) => batch
      .filter(account => reply.results.some(row => row.accountId === account.id && (row.outcome !== 'applied') === kept))
      .map(account => account.username).join(', ')
    const reason = reply.results.find(row => row.message)?.message ?? undefined
    if (reply.summary.applied === 0) throw new Error(reason ?? translate(locale, 'xwhmAccounts.trash.notDeleted'))
    if (names(true)) {
      pushToast({ title: translate(locale, 'xwhmAccounts.trash.notDeleted'), description: `${names(true)}: ${reason ?? ''}`, tone: 'warn' })
    }
    void deletion.follow(Promise.resolve(reply)).then(async () => {
      pushToast({ title: translate(locale, 'xwhmAccounts.trash.deleted'), description: names(false), tone: 'ok' })
      if (targets.length > BULK_LIMIT) await deleteForGood(targets.slice(BULK_LIMIT))
    }).catch((err: unknown) => {
      pushToast({ title: translate(locale, 'xwhmAccounts.trash.deletionFailed'), description: extractErrorMessage(err, locale).message, tone: 'bad' })
    })
  }

  return (
    <>
      <Drawer open={open} onOpenChange={onOpenChange}
        title={translate(locale, 'xwhmAccounts.accounts.accountTrash')}
        description={translate(locale, 'xwhmAccounts.accounts.accountsKeepTheirNamesFiles')}
      >
        <div className="grid gap-4">
          {deletion.job && <JobProgress job={deletion.job} />}
          <RunningJobs kindPrefix="account.delete" except={deletion.job?.id} />
          {trash.loading ? <TableSkeleton rows={3} columns={2} /> : trash.error || trash.stale || !trash.data ? (
            <ErrorState message={trash.error?.message ?? translate(locale, 'xwhmAccounts.accounts.reloadListBeforeRestoringAccount')} onRetry={() => void trash.reload()} />
          ) : (
            <DataTable<RetainedAccount>
              rows={accounts}
              getRowId={row => row.id}
              getRowLabel={row => row.username}
              searchMatcher={(row, q) => row.username.toLowerCase().includes(q) || row.primaryDomain.toLowerCase().includes(q)}
              emptyTitle={translate(locale, 'xwhmAccounts.accounts.accountTrashEmpty')}
              toolbarExtra={accounts.length > 0 && (
                <Button variant="danger" size="sm" leadingIcon={<Trash2 className="size-4" />}
                  disabled={restoringId !== null} onClick={() => setDoomed(accounts)}>
                  {translate(locale, 'xwhmAccounts.trash.emptyTrash')}
                </Button>
              )}
              columns={[
                { id: 'account', header: translate(locale, 'xwhmAccounts.common.account'), mobileRole: 'primary', sortValue: row => row.username,
                  cell: row => <div className="grid justify-items-start gap-1 wrap-anywhere">
                    <Bdi className="font-mono font-semibold">{row.username}</Bdi>
                    <Bdi className="text-muted">{row.primaryDomain}</Bdi>
                    <span className="text-muted">{translate(locale, 'xwhmAccounts.accounts.moved')} <Bdi>{formatDateTime(row.movedAt, locale)}</Bdi></span>
                    {row.restorePending && (
                      <span role="alert">{translate(locale, 'xwhmAccounts.accounts.unconfirmedRestoreCheckServicesBefore')}</span>
                    )}
                    {row.retainedImports > 0 && (
                      <span>{translate(locale, 'xwhmAccounts.accounts.savedImports')} <Bdi>{formatNumber(row.retainedImports, locale)}</Bdi></span>
                    )}
                    <span>{row.wasSuspended ? translate(locale, 'xwhmAccounts.accounts.returnsSuspended') : translate(locale, 'xwhmAccounts.accounts.returnsActive')}</span>
                  </div> },
                { id: 'actions', header: translate(locale, 'xwhmAccounts.accounts.action'), mobileRole: 'actions',
                  cell: row => <div className="flex flex-wrap gap-2 sm:grid">
                    <Button variant="secondary" size="sm" leadingIcon={<ArchiveRestore className="size-4" />}
                      loading={restoringId === row.id} disabled={restoringId !== null}
                      onClick={() => { if (trash.data) void restore(row, trash.data.revision) }}>
                      {translate(locale, 'xwhmAccounts.accounts.restore')}
                    </Button>
                    <Button variant="danger" size="sm" leadingIcon={<Trash2 className="size-4" />}
                      disabled={restoringId !== null} onClick={() => setDoomed([row])}>
                      {translate(locale, 'xwhmAccounts.trash.deletePermanently')}
                    </Button>
                  </div> },
              ]}
            />
          )}
        </div>
      </Drawer>

      <DeletionConfirm accounts={doomed} onClose={() => setDoomed([])} onConfirm={() => deleteForGood(doomed)} />
    </>
  )
}

export interface DeletionConfirmProps {
  readonly accounts: readonly Pick<RetainedAccount, 'username'>[]
  readonly onClose: () => void
  readonly onConfirm: () => Promise<void>
}

/** Names the accounts a permanent deletion takes, what goes with them and what stays. */
export function DeletionConfirm({ accounts, onClose, onConfirm }: DeletionConfirmProps) {
  const { locale } = useI18n()
  return (
    <ConfirmDialog
      reversible={false}
      open={accounts.length > 0}
      onOpenChange={next => { if (!next) onClose() }}
      title={accounts.length > 1
        ? translate(locale, 'xwhmAccounts.trash.emptyAccountTrash')
        : translate(locale, 'xwhmAccounts.trash.deleteAccountPermanently')}
      description={translate(locale, 'xwhmAccounts.trash.whatIsDeletedAndKept')}
      targetLabel={accounts.map(account => account.username).join(', ')}
      destructive
      confirmLabel={translate(locale, 'xwhmAccounts.trash.deletePermanently')}
      onConfirm={onConfirm}
    />
  )
}
