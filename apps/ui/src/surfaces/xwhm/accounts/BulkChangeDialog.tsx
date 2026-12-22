import { useState } from 'react'
import { Bdi, Button, Dialog, ErrorState, Field, Select, StatusBadge } from '../../../components/index.ts'
import type { SelectOption } from '../../../components/Select.tsx'
import { apiDelete, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { extractErrorMessage, planOptions, planOptionsHint, type AccountRecord, type PlanRecord, type ResellerRecord } from './shared.tsx'
import './messages.ts'

export type BulkChange = 'plan' | 'owner' | 'shell' | 'terminate'

/** The most accounts one request takes (`ACCOUNT_BULK_LIMIT` in the API). */
export const BULK_LIMIT = 25

export interface BulkResult {
  readonly status: 'completed' | 'stopped'
  readonly results: readonly {
    readonly accountId: string
    readonly outcome: 'applied' | 'refused' | 'review-required' | 'not-attempted'
    readonly code: string | null
    readonly reason: string | null
    readonly message: string | null
  }[]
  readonly summary: {
    readonly applied: number
    readonly refused: number
    readonly reviewRequired: number
    readonly notAttempted: number
  }
}

const ROOT = 'root'

export function bulkRequest(change: Exclude<BulkChange, 'terminate'>, accounts: readonly Pick<AccountRecord, 'id'>[], value: string) {
  const targets = { operationId: crypto.randomUUID(), accounts: accounts.map(({ id }) => ({ id })) }
  if (change === 'plan') return { ...targets, planId: value }
  if (change === 'shell') return { ...targets, shell: value }
  return { ...targets, ownerId: value === ROOT ? null : value }
}

export interface BulkChangeDialogProps {
  readonly change: BulkChange
  readonly accounts: readonly AccountRecord[]
  readonly plans: readonly PlanRecord[]
  readonly resellers: readonly ResellerRecord[]
  readonly onClose: () => void
  readonly onFinished: () => Promise<void> | void
}

/** Changes several accounts at once and reports what happened to each one. */
export function BulkChangeDialog({ change, accounts, plans, resellers, onClose, onFinished }: BulkChangeDialogProps) {
  const { locale, t } = useI18n()
  const canUnlimited = useAuth().canAccessRoles(['root', 'reseller:allow-unlimited-plans'])
  const [value, setValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [result, setResult] = useState<BulkResult | null>(null)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const tooMany = accounts.length > BULK_LIMIT
  const title = {
    plan: translate(locale, 'xwhmAccounts.bulkChangeDialog.changePlanSelectedAccounts'),
    owner: translate(locale, 'xwhmAccounts.bulkChangeDialog.changeOwnerSelectedAccounts'),
    shell: translate(locale, 'xwhmAccounts.bulkChangeDialog.changeShellSelectedAccounts'),
    terminate: translate(locale, 'xwhmAccounts.bulkChangeDialog.terminateSelectedAccounts'),
  }[change]
  const choices: readonly SelectOption[] = {
    plan: planOptions(plans, canUnlimited, locale),
    owner: [{ value: ROOT, label: 'root' }, ...resellers.map(reseller => ({ value: reseller.id, label: reseller.username }))],
    shell: [
      { value: 'none', label: translate(locale, 'xwhmAccounts.bulkChangeDialog.noShell') },
      { value: 'jailed', label: translate(locale, 'xwhmAccounts.bulkChangeDialog.jailedShell') },
    ],
    terminate: [],
  }[change]
  const label = {
    plan: translate(locale, 'xwhmAccounts.bulkChangeDialog.newPlan'),
    owner: translate(locale, 'xwhmAccounts.bulkChangeDialog.newOwner'),
    shell: translate(locale, 'xwhmAccounts.bulkChangeDialog.shellAccess'),
    terminate: '',
  }[change]
  const outcomeLabel = (outcome: BulkResult['results'][number]['outcome']) => ({
    applied: translate(locale, 'xwhmAccounts.bulkChangeDialog.done'),
    refused: translate(locale, 'xwhmAccounts.bulkChangeDialog.refusedNothingChanged'),
    'review-required': translate(locale, 'xwhmAccounts.bulkChangeDialog.needsReview'),
    'not-attempted': translate(locale, 'xwhmAccounts.bulkChangeDialog.notAttempted'),
  })[outcome]

  const run = async () => {
    setBusy(true)
    setError(null)
    try {
      const next = change === 'terminate'
        ? await apiDelete<BulkResult>('/api/accounts/bulk-actions', {
            accounts: accounts.map(({ id }) => ({ id })),
          })
        : await apiPost<BulkResult>(`/api/accounts/bulk-actions/${change}`, bulkRequest(change, accounts, value))
      setResult(next)
      await onFinished()
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open
      onOpenChange={open => { if (!open) onClose() }}
      busy={busy}
      title={title}
      description={
        change === 'terminate'
          ? translate(locale, 'xwhmAccounts.bulkChangeDialog.theirFilesDatabasesMailDeleted')
          : undefined
      }
      footer={
        result ? (
          <Button variant="primary" onClick={onClose}>{t('common.close')}</Button>
        ) : (
          <>
            <Button variant="secondary" disabled={busy} onClick={onClose}>{t('common.cancel')}</Button>
            <Button
              variant={change === 'terminate' ? 'danger' : 'primary'}
              loading={busy}
              disabled={tooMany || (change !== 'terminate' && !value) || error?.unknownOutcome}
              onClick={() => void run()}
            >
              {change === 'terminate' ? translate(locale, 'xwhmAccounts.bulkChangeDialog.terminateAccounts') : translate(locale, 'xwhmAccounts.bulkChangeDialog.applyChange')}
            </Button>
          </>
        )
      }
    >
      <div className="ds-form">
        {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} />}
        {tooMany && (
          <ErrorState
            tone="warn"
            message={translate(locale, 'xwhmAccounts.bulkChangeDialog.selectMostBulkLimitAccounts', { BULK_LIMIT: formatNumber(BULK_LIMIT, locale) })}
          />
        )}
        <ul className="max-h-56 list-none space-y-2 overflow-y-auto p-0" aria-label={translate(locale, 'xwhmAccounts.bulkChangeDialog.selectedAccounts')}>
          {accounts.map((account) => {
            const row = result?.results.find(item => item.accountId === account.id)
            return (
              <li key={account.id} className="flex flex-wrap items-center justify-between gap-2 text-[14px] leading-(--ds-lh-14)">
                <span className="flex min-w-0 flex-wrap items-baseline gap-x-3 wrap-anywhere">
                  <Bdi className="font-mono font-semibold">{account.username}</Bdi>
                  <Bdi className="font-mono text-[13px] text-muted">{account.primaryDomain}</Bdi>
                </span>
                {row && (
                  <StatusBadge
                    tone={row.outcome === 'applied' ? 'ok' : row.outcome === 'refused' ? 'warn' : row.outcome === 'review-required' ? 'bad' : 'neutral'}
                    label={outcomeLabel(row.outcome)}
                  />
                )}
                {row?.message && <p className="basis-full wrap-anywhere text-[13px] text-muted">{row.message}</p>}
              </li>
            )
          })}
        </ul>
        {!result && change !== 'terminate' && (
          <Field label={label} required hint={change === 'plan' ? planOptionsHint(choices, locale) : undefined}>
            {({ id, describedBy }) => <Select id={id} ariaDescribedBy={describedBy} value={value} onValueChange={setValue} options={choices} />}
          </Field>
        )}
      </div>
    </Dialog>
  )
}
