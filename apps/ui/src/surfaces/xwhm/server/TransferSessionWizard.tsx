import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  DataTable,
  EmptyState,
  Field,
  Input,
  LiveFormNotice,
  Select,
  StatusBadge,
  Wizard,
  useToast,
  type DataTableColumn,
  type WizardStep,
} from '../../../components/index.ts'
import { apiPatch } from '../../../lib/api-client.ts'
import { formatBytes } from '../../../lib/formatters.ts'
import { useLiveForm } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { bi, extractErrorInfo, formatCount } from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'

export interface TransferAccountProgress {
  readonly targetUsername: string
  readonly phase: string
  readonly error: string | null
  readonly phaseStartedAt?: string
  readonly bytes?: number
  readonly copied?: number
  readonly history?: readonly { readonly at: string; readonly phase: string; readonly error?: string }[]
}

// An unresolved live move or reversal protects the destination from another attempt.
export interface TransferAccountResult {
  readonly domains?: readonly string[]
  readonly droppedDomains?: readonly string[]
  readonly databases?: readonly string[]
  readonly databaseUsers?: number
  readonly mailboxes?: number
  readonly zones?: readonly string[]
  readonly cronJobs?: number
  readonly home?: string | null
  readonly plan?: string
  readonly createdAccountId?: string | null
  readonly rolledBack?: boolean
  readonly rollbackFailed?: boolean
  readonly recoveryRequired?: boolean
  readonly sourceRevertConfirmed?: boolean
  readonly live?: TransferLiveResult
  readonly verification?: TransferVerification
}

// The checks a moved account passed here before it counted as moved.
export interface TransferVerification {
  readonly state: 'passed' | 'differs' | 'unverified' | 'failed'
  readonly webCoverage?: { readonly total: number; readonly probed: number; readonly passed: number }
  readonly checks: readonly { readonly name: string; readonly state: string; readonly detail: string }[]
  readonly checkedAt: string
}

interface PreflightProblem {
  readonly code: string
  readonly message: string
  readonly fix: string
}

interface Preflight {
  readonly blocking: readonly PreflightProblem[]
  readonly warnings: readonly PreflightProblem[]
  readonly accounts: number
  readonly diskBytes: number
  readonly checkedAt: string
}

// What stays in account trash after a confirmed reversal; a category this server could not read is 'unknown'.
export interface TransferRevertImpact {
  readonly account: string
  readonly destination: string
  readonly destinationId: string
  readonly cutoverAt: string
  readonly mail: readonly { readonly mailbox: string; readonly messages: number }[] | 'unknown'
  readonly files: number | 'unknown'
  readonly databases: { readonly onCopy: number; readonly changes: 'unknown' }
  readonly zones: { readonly changed: number; readonly total: number } | 'unknown'
  readonly edgeNotCarriedBack: readonly string[] | 'unknown'
  readonly digest: string
}

export interface TransferLiveResult {
  readonly cutoverAt: string
  readonly zones: number
  readonly revertedAt: string | null
  readonly retained?: TransferRevertImpact
}

interface SourceAccount {
  readonly username: string
  readonly primaryDomain: string
  readonly domains: readonly string[]
  readonly plan: string
  readonly diskBytes: number
  readonly databases: readonly string[]
  readonly mailboxes: number
}

interface TransferConflict {
  readonly id: string
  readonly kind: string
  readonly subject: string
  readonly value: string
  readonly choices: readonly string[]
  readonly detail: string
}

interface TransferResolution {
  readonly action: string
  readonly to?: string
}

interface ReviewAccount {
  readonly source: string
  readonly target: string
  readonly plan: string
  readonly domains: readonly string[]
  readonly droppedDomains: readonly string[]
  readonly databases: readonly string[]
  readonly mailboxes: number
  readonly diskBytes: number
  readonly phpFallback: readonly string[]
  readonly dedicatedIpv4: boolean | null
}

export interface TransferSessionEntry {
  readonly session: {
    readonly id: string
    readonly state: string
    readonly createdAt: string
    readonly error?: string | null
    readonly source: { readonly hostname: string; readonly version: string } | null
    readonly inventory: { readonly accounts: readonly SourceAccount[]; readonly plans: readonly { readonly name: string }[] } | null
    readonly selection: { readonly accounts: readonly string[]; readonly plans: readonly string[] }
    readonly conflicts: readonly TransferConflict[]
    readonly resolutions: Readonly<Record<string, TransferResolution>>
    readonly progress?: Readonly<Record<string, TransferAccountProgress>>
    readonly results?: Readonly<Record<string, TransferAccountResult>>
    readonly log?: readonly { readonly at: string; readonly event: string; readonly detail: string }[]
    /** The job of the last run, which carries its progress. */
    readonly job?: string
  }
  readonly revision: string
  readonly digest: string | null
  readonly review: {
    readonly accounts: readonly ReviewAccount[]
    readonly skipped: readonly string[]
    readonly plans: readonly { readonly source: string; readonly action: string; readonly target: string }[]
  } | null
  readonly summary: {
    readonly source: string
    readonly state: string
    readonly foundCount: number | null
    readonly selectedCount: number | null
    readonly conflictCount: number | null
    readonly unresolvedConflictCount: number | null
    readonly readyCount: number | null
  }
}

// States a session passes through before it runs; the wizard walks them.
export const TRANSFER_SETUP_STATES = ['created', 'connected', 'inventoried', 'selected', 'reviewed']

function choiceLabel(locale: LocaleCode, choice: string): string {
  switch (choice) {
    case 'rename': return bi(locale, 'Rename', 'إعادة التسمية')
    case 'skip': return bi(locale, 'Skip', 'تخطٍّ')
    case 'new-uid': return bi(locale, 'Allocate a new UID', 'تخصيص معرّف UID جديد')
    case 'drop-domain': return bi(locale, 'Leave this domain behind', 'عدم نقل هذا النطاق')
    case 'map-plan': return bi(locale, 'Use an existing plan', 'استخدام خطة موجودة')
    default: return choice
  }
}

function conflictKindLabel(locale: LocaleCode, kind: string): string {
  switch (kind) {
    case 'username': return bi(locale, 'Account name', 'اسم الحساب')
    case 'uid': return 'UID'
    case 'domain': return bi(locale, 'Domain', 'النطاق')
    case 'plan': return bi(locale, 'Plan', 'الخطة')
    default: return kind
  }
}

interface TransferSessionWizardProps {
  readonly entry: TransferSessionEntry
  readonly locale: LocaleCode
  readonly canDiscover: boolean
  readonly canRun: boolean
  readonly localPlans: readonly string[]
  readonly onChanged: () => Promise<void>
}

/** Discover, select, resolve and review one transfer session, then run it. */
export function TransferSessionWizard({ entry, locale, canDiscover, canRun, localPlans, onChanged }: TransferSessionWizardProps) {
  const { pushToast } = useToast()
  const { session, summary, review } = entry
  const [busy, setBusy] = useState(false)
  const [stepError, setStepError] = useState<string | null>(null)

  const savedSelection = useMemo(
    () => ({ accounts: [...session.selection.accounts].sort(), plans: [...session.selection.plans].sort() }),
    [session.selection],
  )
  const selection = useLiveForm(savedSelection, savedSelection)
  // Edited resolution rows; a row nobody edited shows the live saved choice.
  const [drafts, setDrafts] = useState<Readonly<Record<string, { action: string; to: string }>>>({})
  const [bulk, setBulk] = useState<{ action: string; to: string }>({ action: '', to: '' })
  const [preflight, setPreflight] = useState<Preflight | null>(null)

  const selected = session.state === 'selected' || session.state === 'reviewed'
  const accounts = session.inventory?.accounts ?? []
  const sourcePlans = session.inventory?.plans.map(p => p.name) ?? []
  const planTargets = [...new Set([...localPlans, ...selection.values.plans])].sort()

  // Each step sends the revision this view read; a stale one is refused (409) and shown.
  const act = async (body: Record<string, unknown>, done: string): Promise<boolean> => {
    setBusy(true)
    setStepError(null)
    try {
      await apiPatch(`/api/transfers/sessions/${session.id}`, { expectedRevision: entry.revision, ...body })
      pushToast({ title: done, tone: 'ok' })
      await onChanged()
      return true
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      setStepError(info.message)
      pushToast({ title: bi(locale, 'The step was not saved', 'لم تُحفظ الخطوة'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
      return false
    } finally {
      setBusy(false)
    }
  }

  const toggle = (key: 'accounts' | 'plans', name: string) => {
    selection.setValues(current => {
      const list = current[key].includes(name) ? current[key].filter(x => x !== name) : [...current[key], name].sort()
      return { ...current, [key]: list }
    })
  }

  const openConflicts = session.conflicts.filter(c => !session.resolutions[c.id])
  // Choices every open conflict of a kind accepts with one answer; a rename needs a name per row.
  const bulkChoices = [...new Set(openConflicts.flatMap(c => c.choices))].filter(c => c !== 'rename')
  const bulkTargets = openConflicts.filter(c => c.choices.includes(bulk.action))
  const resolutionOf = (d: { action: string; to: string }): TransferResolution =>
    d.action === 'rename' || d.action === 'map-plan' ? { action: d.action, to: d.to } : { action: d.action }
  const editedDrafts = Object.entries(drafts).filter(([, d]) =>
    d.action && !((d.action === 'rename' || d.action === 'map-plan') && !d.to))

  const resolveMany = (items: readonly (readonly [string, { action: string; to: string }])[]) =>
    act(
      { action: 'resolve-many', resolutions: items.map(([conflictId, d]) => ({ conflictId, resolution: resolutionOf(d) })) },
      bi(locale, 'Resolutions saved', 'تم حفظ الحلول'),
    ).then(ok => {
      if (!ok) return
      setDrafts({})
      setBulk({ action: '', to: '' })
    })

  const runChecks = async () => {
    setBusy(true)
    setStepError(null)
    try {
      const res = await apiPatch<{ preflight: Preflight }>(`/api/transfers/sessions/${session.id}`, { action: 'preflight' })
      setPreflight(res.preflight)
    } catch (err) {
      setStepError(extractErrorInfo(err, locale).message)
    } finally {
      setBusy(false)
    }
  }

  const accountColumns: DataTableColumn<SourceAccount>[] = [
    {
      id: 'pick',
      header: bi(locale, 'Transfer', 'نقل'),
      cell: row => (
        <input
          type="checkbox"
          className="size-4 accent-accent"
          checked={selection.values.accounts.includes(row.username)}
          onChange={() => toggle('accounts', row.username)}
          aria-label={bi(locale, `Transfer ${row.username}`, `نقل ${row.username}`)}
        />
      ),
      mobileRole: 'actions',
    },
    {
      id: 'username',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (
        <div>
          <div className="font-mono font-medium"><Bdi>{row.username}</Bdi></div>
          <div className="text-[12px] text-muted font-mono"><Bdi>{row.primaryDomain}</Bdi></div>
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'plan',
      header: bi(locale, 'Plan', 'الخطة'),
      cell: row => <Bdi className="font-mono">{row.plan}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'contents',
      header: bi(locale, 'Domains / databases / mailboxes', 'النطاقات / قواعد البيانات / صناديق البريد'),
      cell: row => (
        <span className="tabular-nums text-text-2">
          {formatCount(row.domains.length, locale)} / {formatCount(row.databases.length, locale)} / {formatCount(row.mailboxes, locale)}
        </span>
      ),
    },
    {
      id: 'disk',
      header: bi(locale, 'Disk', 'المساحة'),
      align: 'end',
      cell: row => <span className="tabular-nums"><Bdi>{formatBytes(row.diskBytes, locale)}</Bdi></span>,
      mobileRole: 'metric',
    },
  ]

  const reviewColumns: DataTableColumn<ReviewAccount>[] = [
    {
      id: 'account',
      header: bi(locale, 'Account', 'الحساب'),
      cell: row => (
        <div>
          <div className="font-mono font-medium"><Bdi>{row.source}</Bdi></div>
          {row.target !== row.source && (
            <div className="text-[12px] text-muted font-mono"><Bdi>{`→ ${row.target}`}</Bdi></div>
          )}
        </div>
      ),
      mobileRole: 'primary',
    },
    {
      id: 'plan',
      header: bi(locale, 'Plan here', 'الخطة هنا'),
      cell: row => <div className="grid gap-2">
        <Bdi className="font-mono">{row.plan}</Bdi>
        {row.dedicatedIpv4 && <span className="text-sm text-muted">
          {bi(locale, 'Dedicated address', 'عنوان مخصّص')} <Bdi>IPv4</Bdi>
        </span>}
      </div>,
      mobileRole: 'secondary',
    },
    {
      id: 'domains',
      header: bi(locale, 'Domains', 'النطاقات'),
      cell: row => (
        <div className="space-y-1">
          <span className="tabular-nums">{formatCount(row.domains.length, locale)}</span>
          {row.droppedDomains.length > 0 && (
            <p className="text-[12px] text-warn">
              {bi(locale, 'Left behind:', 'لن يُنقل:')} <Bdi className="font-mono">{row.droppedDomains.join(', ')}</Bdi>
            </p>
          )}
          {row.phpFallback.length > 0 && (
            <p className="text-[12px] text-muted">
              {bi(locale, 'Nearest installed PHP replaces', 'يحلّ أقرب إصدار PHP مثبّت محل')} <Bdi className="font-mono">{row.phpFallback.join(', ')}</Bdi>
            </p>
          )}
        </div>
      ),
    },
    {
      id: 'contents',
      header: bi(locale, 'Databases / mailboxes', 'قواعد البيانات / صناديق البريد'),
      cell: row => (
        <span className="tabular-nums text-text-2">
          {formatCount(row.databases.length, locale)} / {formatCount(row.mailboxes, locale)}
        </span>
      ),
    },
    {
      id: 'disk',
      header: bi(locale, 'Disk', 'المساحة'),
      align: 'end',
      cell: row => <span className="tabular-nums"><Bdi>{formatBytes(row.diskBytes, locale)}</Bdi></span>,
      mobileRole: 'metric',
    },
  ]

  const errorLine = stepError && <p role="alert" className="text-sm text-bad">{stepError}</p>

  const steps: WizardStep[] = [
    {
      id: 'discover',
      title: bi(locale, 'Discover', 'الاكتشاف'),
      description: bi(locale, 'Read the source server and its accounts with the stored credential.', 'قراءة الخادم المصدر وحساباته بالاعتماد المحفوظ.'),
      validate: () => session.inventory !== null,
      content: (
        <div className="space-y-4">
          <dl className="grid grid-cols-1 sm:grid-cols-3 gap-4">
            <div className="space-y-2">
              <dt className="text-[12px] text-muted">{bi(locale, 'Source', 'المصدر')}</dt>
              <dd className="font-mono text-sm"><Bdi>{summary.source}</Bdi></dd>
            </div>
            <div className="space-y-2">
              <dt className="text-[12px] text-muted">{bi(locale, 'Host and version', 'المضيف والإصدار')}</dt>
              <dd className="font-mono text-sm">
                {session.source ? <Bdi>{`${session.source.hostname} ${session.source.version}`}</Bdi> : '—'}
              </dd>
            </div>
            <div className="space-y-2">
              <dt className="text-[12px] text-muted">{bi(locale, 'Accounts and plans found', 'الحسابات والخطط المكتشفة')}</dt>
              <dd className="tabular-nums text-sm">
                {session.inventory ? `${formatCount(accounts.length, locale)} / ${formatCount(sourcePlans.length, locale)}` : '—'}
              </dd>
            </div>
          </dl>
          {session.state === 'created' && (
            <div className="space-y-2">
              <p className="text-sm text-text-2">
                {bi(locale, 'The source has not been read yet, or the last attempt failed.', 'لم يُقرأ المصدر بعد، أو فشلت المحاولة الأخيرة.')}
              </p>
              <Button
                variant="primary"
                loading={busy}
                disabled={busy || !canDiscover}
                onClick={() => void act({ action: 'discover' }, bi(locale, 'Source discovered', 'تم اكتشاف المصدر'))}
              >
                {bi(locale, 'Discover source', 'اكتشاف المصدر')}
              </Button>
            </div>
          )}
          {errorLine}
        </div>
      ),
    },
    {
      id: 'select',
      title: bi(locale, 'Select', 'التحديد'),
      description: bi(locale, 'Choose the accounts and plans to bring to this server, then save the selection.', 'اختر الحسابات والخطط التي تُنقل إلى هذا الخادم ثم احفظ التحديد.'),
      validate: () => selected && !selection.dirty,
      content: (
        <div className="space-y-6">
          <LiveFormNotice form={selection} />
          <div className="flex flex-wrap items-center gap-2">
            <Button
              variant="secondary"
              size="sm"
              disabled={busy || accounts.length === 0}
              onClick={() => selection.setValues(current => ({
                accounts: accounts.map(a => a.username).sort(),
                plans: [...new Set([...current.plans, ...sourcePlans])].sort(),
              }))}
            >
              {bi(locale, 'Select the whole server', 'تحديد الخادم كاملاً')}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              disabled={busy || (selection.values.accounts.length === 0 && selection.values.plans.length === 0)}
              onClick={() => selection.setValues({ accounts: [], plans: [] })}
            >
              {bi(locale, 'Clear the selection', 'مسح التحديد')}
            </Button>
          </div>
          <DataTable
            rows={accounts}
            columns={accountColumns}
            getRowId={r => r.username}
            getRowLabel={r => r.username}
            emptyTitle={bi(locale, 'The source has no accounts', 'لا توجد حسابات على المصدر')}
          />
          {sourcePlans.length > 0 && (
            <fieldset className="space-y-2">
              <legend className="text-[13px] font-semibold text-text">{bi(locale, 'Plans', 'الخطط')}</legend>
              <div className="flex flex-wrap gap-2">
                {sourcePlans.map(name => {
                  const checked = selection.values.plans.includes(name)
                  return (
                    <label
                      key={name}
                      className={`inline-flex items-center gap-2 rounded-control border px-3 py-1.5 text-[13px] cursor-pointer ${
                        checked ? 'border-accent-line bg-accent-soft text-accent font-medium' : 'border-line bg-subtle text-text-2'
                      }`}
                    >
                      <input type="checkbox" checked={checked} onChange={() => toggle('plans', name)} className="size-4 accent-accent" />
                      <Bdi className="font-mono">{name}</Bdi>
                    </label>
                  )
                })}
              </div>
            </fieldset>
          )}
          <div className="flex flex-wrap items-center gap-4">
            <Button
              variant="primary"
              loading={busy}
              disabled={busy || session.inventory === null || (selection.values.accounts.length === 0 && selection.values.plans.length === 0)}
              onClick={() => void act(
                { action: 'select', accounts: selection.values.accounts, plans: selection.values.plans },
                bi(locale, 'Selection saved', 'تم حفظ التحديد'),
              )}
            >
              {bi(locale, 'Save selection', 'حفظ التحديد')}
            </Button>
            <span className="text-sm text-muted tabular-nums">
              {bi(locale, 'Selected', 'المحدد')}: {formatCount(selection.values.accounts.length, locale)} / {formatCount(selection.values.plans.length, locale)}
            </span>
          </div>
          {errorLine}
        </div>
      ),
    },
    {
      id: 'resolve',
      title: bi(locale, 'Resolve', 'حلّ التعارضات'),
      description: bi(locale, 'Choose what happens to each name, domain or plan that clashes with this server.', 'اختر ما يحدث لكل اسم أو نطاق أو خطة تتعارض مع هذا الخادم.'),
      validate: () => selected && summary.unresolvedConflictCount === 0,
      content: (
        <div className="space-y-4">
          {session.conflicts.length === 0 ? (
            <EmptyState
              title={bi(locale, 'No conflicts', 'لا توجد تعارضات')}
              description={bi(locale, 'Nothing in the selection clashes with this server.', 'لا شيء في التحديد يتعارض مع هذا الخادم.')}
            />
          ) : (
            <>
            {openConflicts.length > 1 && bulkChoices.length > 0 && (
              <div className="rounded-control border border-line bg-subtle p-4 space-y-4">
                <p className="text-sm font-medium text-text">
                  {bi(locale, `Answer the open conflicts together (${openConflicts.length})`, `حلّ التعارضات المفتوحة معاً (${formatCount(openConflicts.length, locale)})`)}
                </p>
                <div className="grid grid-cols-1 sm:grid-cols-3 gap-4 items-end">
                  <Field label={bi(locale, 'For every conflict that allows it', 'لكل تعارض يقبله')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={bulk.action}
                        onValueChange={action => setBulk({ action, to: '' })}
                        placeholder={bi(locale, 'Choose', 'اختر')}
                        options={bulkChoices.map(c => ({ value: c, label: choiceLabel(locale, c) }))}
                      />
                    )}
                  </Field>
                  {bulk.action === 'map-plan' && (
                    <Field label={bi(locale, 'Plan here', 'الخطة هنا')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={bulk.to}
                          onValueChange={to => setBulk({ ...bulk, to })}
                          placeholder={bi(locale, 'Choose', 'اختر')}
                          options={planTargets.map(p => ({ value: p, label: p }))}
                        />
                      )}
                    </Field>
                  )}
                  <div>
                    <Button
                      variant="secondary"
                      loading={busy}
                      disabled={busy || bulkTargets.length === 0 || (bulk.action === 'map-plan' && !bulk.to)}
                      onClick={() => void resolveMany(bulkTargets.map(c => [c.id, bulk] as const))}
                    >
                      {bi(locale, `Apply to ${bulkTargets.length}`, `تطبيق على ${formatCount(bulkTargets.length, locale)}`)}
                    </Button>
                  </div>
                </div>
              </div>
            )}
            {editedDrafts.length > 1 && (
              <Button variant="primary" loading={busy} disabled={busy} onClick={() => void resolveMany(editedDrafts)}>
                {bi(locale, `Save the ${editedDrafts.length} edited answers`, `حفظ الإجابات المعدّلة (${formatCount(editedDrafts.length, locale)})`)}
              </Button>
            )}
            <ul className="space-y-4 p-0 list-none">
              {session.conflicts.map(conflict => {
                const saved = session.resolutions[conflict.id]
                const draft = drafts[conflict.id] ?? { action: saved?.action ?? '', to: saved?.to ?? '' }
                const needsTarget = draft.action === 'rename' || draft.action === 'map-plan'
                const setDraft = (next: { action: string; to: string }) =>
                  setDrafts(current => ({ ...current, [conflict.id]: next }))
                return (
                  <li key={conflict.id} className="rounded-control border border-line p-4 space-y-4">
                    <div className="flex flex-wrap items-center gap-2">
                      <StatusBadge tone={saved ? 'ok' : 'warn'} label={saved ? choiceLabel(locale, saved.action) : bi(locale, 'Open', 'مفتوح')} />
                      <span className="font-mono text-sm font-medium"><Bdi>{conflict.subject}</Bdi></span>
                      {conflict.value !== conflict.subject && <span className="font-mono text-sm text-text-2"><Bdi>{conflict.value}</Bdi></span>}
                      <span className="text-sm text-muted">{conflictKindLabel(locale, conflict.kind)}: {conflict.detail}</span>
                    </div>
                    <div className="grid grid-cols-1 sm:grid-cols-3 gap-4 items-end">
                      <Field label={bi(locale, 'Resolution', 'الحل')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={draft.action}
                            onValueChange={action => setDraft({ action, to: action === saved?.action ? saved.to ?? '' : '' })}
                            placeholder={bi(locale, 'Choose', 'اختر')}
                            options={conflict.choices.map(c => ({ value: c, label: choiceLabel(locale, c) }))}
                          />
                        )}
                      </Field>
                      {draft.action === 'rename' && (
                        <Field label={bi(locale, 'New name', 'الاسم الجديد')}>
                          {({ id }) => <Input id={id} technicalLtr value={draft.to} onChange={e => setDraft({ ...draft, to: e.target.value.trim() })} />}
                        </Field>
                      )}
                      {draft.action === 'map-plan' && (
                        <Field label={bi(locale, 'Plan here', 'الخطة هنا')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={draft.to}
                              onValueChange={to => setDraft({ ...draft, to })}
                              placeholder={bi(locale, 'Choose', 'اختر')}
                              options={planTargets.map(p => ({ value: p, label: p }))}
                            />
                          )}
                        </Field>
                      )}
                      <div>
                        <Button
                          variant="secondary"
                          loading={busy}
                          disabled={busy || !draft.action || (needsTarget && !draft.to)}
                          onClick={() => void act(
                            {
                              action: 'resolve',
                              conflictId: conflict.id,
                              resolution: needsTarget ? { action: draft.action, to: draft.to } : { action: draft.action },
                            },
                            bi(locale, 'Resolution saved', 'تم حفظ الحل'),
                          ).then(ok => {
                            if (!ok) return
                            setDrafts(current => {
                              const next: Record<string, { action: string; to: string }> = { ...current }
                              delete next[conflict.id]
                              return next
                            })
                          })}
                        >
                          {bi(locale, 'Apply', 'تطبيق')}
                        </Button>
                      </div>
                    </div>
                  </li>
                )
              })}
            </ul>
            </>
          )}
          {errorLine}
        </div>
      ),
    },
    {
      id: 'review',
      title: bi(locale, 'Review', 'المراجعة'),
      description: bi(locale, 'Check what the run creates here. Running starts the copy in the background.', 'تحقق مما سيُنشئه التشغيل هنا. يبدأ النسخ في الخلفية عند التشغيل.'),
      validate: () => session.state === 'reviewed' && entry.digest !== null && canRun && (preflight?.blocking.length ?? 0) === 0,
      content: (
        <div className="space-y-4">
          {session.state === 'selected' && (
            <div className="space-y-2">
              <p className="text-sm text-text-2">
                {bi(locale, 'Build the review to check names and plans against this server.', 'أنشئ المراجعة للتحقق من الأسماء والخطط مقابل هذا الخادم.')}
              </p>
              <Button
                variant="primary"
                loading={busy}
                disabled={busy}
                onClick={() => void act({ action: 'review' }, bi(locale, 'Review ready', 'المراجعة جاهزة'))}
              >
                {bi(locale, 'Build review', 'إنشاء المراجعة')}
              </Button>
            </div>
          )}
          {review && (
            <DataTable
              rows={review.accounts}
              columns={reviewColumns}
              getRowId={r => r.source}
              getRowLabel={r => r.source}
              searchable={false}
              emptyTitle={bi(locale, 'No accounts are transferred', 'لا تُنقل أي حسابات')}
            />
          )}
          {session.state === 'reviewed' && (
            <section aria-labelledby={`preflight-${session.id}`} className="rounded-control border border-line p-4 space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-4">
                <div className="space-y-2">
                  <h3 id={`preflight-${session.id}`} className="text-[14px] font-semibold text-text">
                    {bi(locale, 'Checks before the move', 'فحوص ما قبل النقل')}
                  </h3>
                  <p className="text-[13px] text-text-2">
                    {bi(locale, 'Free space, PHP versions and the xPanel version here. They run again when the transfer starts.', 'المساحة الحرة ونسخ PHP وإصدار xPanel هنا. تُعاد عند بدء النقل.')}
                  </p>
                </div>
                <Button variant="secondary" loading={busy} disabled={busy} onClick={() => void runChecks()}>
                  {preflight ? bi(locale, 'Check again', 'فحص مجدداً') : bi(locale, 'Run the checks', 'تشغيل الفحوص')}
                </Button>
              </div>
              {preflight && (
                <div className="space-y-2" role="status">
                  {preflight.blocking.length === 0 && preflight.warnings.length === 0 && (
                    <StatusBadge tone="ok" label={bi(locale, 'Nothing stops the move', 'لا شيء يمنع النقل')} />
                  )}
                  {[...preflight.blocking.map(p => ['bad', p] as const), ...preflight.warnings.map(p => ['warn', p] as const)].map(([tone, p]) => (
                    <div key={`${p.code}-${p.message}`} className="flex flex-wrap items-start gap-2 text-[13px]">
                      <StatusBadge tone={tone} label={tone === 'bad' ? bi(locale, 'Blocks the move', 'يمنع النقل') : bi(locale, 'Check', 'للتحقق')} />
                      <span className="text-text">{p.message}</span>
                      <span className="text-muted">{p.fix}</span>
                    </div>
                  ))}
                  <p className="text-[12px] text-muted tabular-nums">
                    {bi(locale, 'Accounts', 'الحسابات')}: {formatCount(preflight.accounts, locale)} · <Bdi>{formatBytes(preflight.diskBytes, locale)}</Bdi>
                  </p>
                </div>
              )}
            </section>
          )}
          {!canRun && (
            <p className="text-sm text-muted">
              {bi(locale, 'Running the copy is not available on this server.', 'تشغيل النسخ غير متاح على هذا الخادم.')}
            </p>
          )}
          {errorLine}
        </div>
      ),
    },
  ]

  const dryRunPlan = review
    ? [
        ...review.plans.map(p => p.action === 'map'
          ? bi(locale, `Plan ${p.source} uses ${p.target} here`, `الخطة ${p.source} تستخدم ${p.target} هنا`)
          : bi(locale, `Plan ${p.source} is created here as ${p.target}`, `تُنشأ الخطة ${p.source} هنا باسم ${p.target}`)),
        ...(review.skipped.length > 0 ? [`${bi(locale, 'Skipped accounts:', 'الحسابات المتخطّاة:')} ${review.skipped.join(', ')}`] : []),
      ]
    : []

  return (
    <Wizard
      steps={steps}
      dryRunPlan={dryRunPlan}
      summaryItems={[
        { label: bi(locale, 'State', 'الحالة'), value: <StatusBadge tone="info" label={stateLabel(locale, session.state)} /> },
        { label: bi(locale, 'Accounts found', 'الحسابات المكتشفة'), value: formatCount(summary.foundCount, locale) },
        { label: bi(locale, 'Selected', 'المحدد'), value: formatCount(summary.selectedCount, locale) },
        { label: bi(locale, 'Open conflicts', 'التعارضات المفتوحة'), value: formatCount(summary.unresolvedConflictCount, locale) },
        { label: bi(locale, 'Ready to run', 'جاهز للتشغيل'), value: formatCount(summary.readyCount, locale) },
      ]}
      submitting={busy}
      submitLabel={bi(locale, 'Run transfer', 'تشغيل النقل')}
      onSubmit={() => act({ action: 'run', digest: entry.digest }, bi(locale, 'Transfer started', 'بدأ النقل')).then(() => undefined)}
    />
  )
}
