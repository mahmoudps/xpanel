import { useState } from 'react'
import { Bdi, Button, Dialog, ErrorState, Field, Input, Select, StatusBadge } from '../../../components/index.ts'
import { apiDelete, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { bi, extractErrorMessage, type AccountRecord, type PlanRecord, type ResellerRecord } from './shared.tsx'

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

/** The words an administrator types to confirm a change of several accounts at once. */
export function bulkConfirmation(change: BulkChange, count: number): string {
  return `${change} ${count}`
}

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

/** Changes several accounts after a typed confirmation and reports what happened to each one. */
export function BulkChangeDialog({ change, accounts, plans, resellers, onClose, onFinished }: BulkChangeDialogProps) {
  const { locale, t } = useI18n()
  const [value, setValue] = useState('')
  const [typed, setTyped] = useState('')
  const [busy, setBusy] = useState(false)
  const [result, setResult] = useState<BulkResult | null>(null)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  const confirmation = bulkConfirmation(change, accounts.length)
  const tooMany = accounts.length > BULK_LIMIT
  const title = {
    plan: bi(locale, 'Change the plan of the selected accounts', 'تغيير خطة الحسابات المحددة'),
    owner: bi(locale, 'Change the owner of the selected accounts', 'تغيير مالك الحسابات المحددة'),
    shell: bi(locale, 'Change the shell of the selected accounts', 'تغيير الطرفية للحسابات المحددة'),
    terminate: bi(locale, 'Terminate the selected accounts', 'إنهاء الحسابات المحددة'),
  }[change]
  const choices = {
    plan: plans.map(plan => ({ value: plan.id, label: plan.name })),
    owner: [{ value: ROOT, label: 'root' }, ...resellers.map(reseller => ({ value: reseller.id, label: reseller.username }))],
    shell: [
      { value: 'none', label: bi(locale, 'No shell', 'دون طرفية') },
      { value: 'jailed', label: bi(locale, 'Jailed shell', 'طرفية معزولة') },
    ],
    terminate: [],
  }[change]
  const label = {
    plan: bi(locale, 'New plan', 'الخطة الجديدة'),
    owner: bi(locale, 'New owner', 'المالك الجديد'),
    shell: bi(locale, 'Shell access', 'صلاحية الطرفية'),
    terminate: '',
  }[change]
  const outcomeLabel = (outcome: BulkResult['results'][number]['outcome']) => ({
    applied: bi(locale, 'Done', 'تم'),
    refused: bi(locale, 'Refused, nothing changed', 'مرفوض دون أي تغيير'),
    'review-required': bi(locale, 'Needs review', 'يحتاج إلى مراجعة'),
    'not-attempted': bi(locale, 'Not attempted', 'لم يُنفّذ'),
  })[outcome]

  const run = async () => {
    setBusy(true)
    setError(null)
    try {
      const next = change === 'terminate'
        ? await apiDelete<BulkResult>('/api/accounts/bulk-actions', {
            accounts: accounts.map(({ id, username }) => ({ id, confirmUsername: username })),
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
          ? bi(locale, 'Their files, databases and mail are deleted. This cannot be undone.', 'تُحذف ملفاتها وقواعد بياناتها وبريدها، ولا يمكن التراجع عن ذلك.')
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
              disabled={tooMany || typed !== confirmation || (change !== 'terminate' && !value) || error?.unknownOutcome}
              onClick={() => void run()}
            >
              {change === 'terminate' ? bi(locale, 'Terminate accounts', 'إنهاء الحسابات') : bi(locale, 'Apply change', 'تطبيق التغيير')}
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
            message={bi(locale, `Select at most ${formatNumber(BULK_LIMIT, locale)} accounts at once.`, `حدد ${formatNumber(BULK_LIMIT, locale)} حسابًا كحد أقصى في المرة الواحدة.`)}
          />
        )}
        <ul className="max-h-56 list-none space-y-2 overflow-y-auto p-0" aria-label={bi(locale, 'Selected accounts', 'الحسابات المحددة')}>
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
          <Field label={label} required>
            {({ id }) => <Select id={id} value={value} onValueChange={setValue} options={choices} />}
          </Field>
        )}
        {!result && (
          <Field
            label={<>{bi(locale, 'Type', 'اكتب')} <Bdi className="font-mono">{confirmation}</Bdi> {bi(locale, 'to confirm', 'للتأكيد')}</>}
            required
          >
            {({ id }) => (
              <Input id={id} value={typed} autoComplete="off" technicalLtr required onChange={e => setTyped(e.target.value)} />
            )}
          </Field>
        )}
      </div>
    </Dialog>
  )
}
