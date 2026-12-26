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
import { extractErrorInfo, formatCount } from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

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

/** The kinds of settings a transfer does not carry, as the source names them. */
const LEFT_KINDS: Readonly<Record<string, Parameters<typeof translate>[1]>> = {
  'web-extras': 'xwhmServer.transferSessionWizard.kindWebExtras',
  'installed-apps': 'xwhmServer.transferSessionWizard.kindInstalledApps',
  'nginx-cache': 'xwhmServer.transferSessionWizard.kindNginxCache',
  'leech-protection': 'xwhmServer.transferSessionWizard.kindLeechProtection',
  'proxy-projects': 'xwhmServer.transferSessionWizard.kindProxyProjects',
  'proxy-rules': 'xwhmServer.transferSessionWizard.kindProxyRules',
  'git': 'xwhmServer.transferSessionWizard.kindGit',
  'team': 'xwhmServer.transferSessionWizard.kindTeam',
  'staging': 'xwhmServer.transferSessionWizard.kindStaging',
  'mail-archive': 'xwhmServer.transferSessionWizard.kindMailArchive',
  'applications': 'xwhmServer.transferSessionWizard.kindApplications',
  'web-directives': 'xwhmServer.transferSessionWizard.kindWebDirectives',
  'boxtrapper': 'xwhmServer.transferSessionWizard.kindBoxtrapper',
  'remote-database-hosts': 'xwhmServer.transferSessionWizard.kindRemoteDatabaseHosts',
  'shell': 'xwhmServer.transferSessionWizard.kindShell',
  'server-php': 'xwhmServer.transferSessionWizard.kindServerPhp',
}

interface ReviewAccount {
  readonly source: string
  readonly target: string
  readonly plan: string
  readonly domains: readonly string[]
  readonly droppedDomains: readonly string[]
  readonly databases: readonly string[]
  readonly renamedDatabases: readonly { readonly source: string; readonly target: string }[]
  readonly mailboxes: number
  readonly diskBytes: number
  readonly phpFallback: readonly string[]
  readonly leftBehind: readonly string[]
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
    case 'rename': return translate(locale, 'xwhmServer.transferSessionWizard.rename')
    case 'skip': return translate(locale, 'xwhmServer.transferSessionWizard.skip')
    case 'new-uid': return translate(locale, 'xwhmServer.transferSessionWizard.allocateNewUid')
    case 'drop-domain': return translate(locale, 'xwhmServer.transferSessionWizard.leaveDomainBehind')
    case 'map-plan': return translate(locale, 'xwhmServer.transferSessionWizard.useExistingPlan')
    default: return choice
  }
}

function conflictKindLabel(locale: LocaleCode, kind: string): string {
  switch (kind) {
    case 'username': return translate(locale, 'xwhmServer.transferSessionWizard.accountName')
    case 'uid': return 'UID'
    case 'domain': return translate(locale, 'xwhmServer.common.domain')
    case 'plan': return translate(locale, 'xwhmServer.transferSessionWizard.plan')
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
      pushToast({ title: translate(locale, 'xwhmServer.transferSessionWizard.stepNotSaved'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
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
      translate(locale, 'xwhmServer.transferSessionWizard.resolutionsSaved'),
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
      header: translate(locale, 'xwhmServer.transferSessionWizard.transfer'),
      cell: row => (
        <input
          type="checkbox"
          className="size-4 accent-accent"
          checked={selection.values.accounts.includes(row.username)}
          onChange={() => toggle('accounts', row.username)}
          aria-label={translate(locale, 'xwhmServer.transferSessionWizard.transferUsername', { username: row.username })}
        />
      ),
      mobileRole: 'actions',
    },
    {
      id: 'username',
      header: translate(locale, 'xwhmServer.common.account'),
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
      header: translate(locale, 'xwhmServer.transferSessionWizard.plan'),
      cell: row => <Bdi className="font-mono">{row.plan}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'contents',
      header: translate(locale, 'xwhmServer.transferSessionWizard.domainsDatabasesMailboxes'),
      cell: row => (
        <span className="tabular-nums text-text-2">
          {formatCount(row.domains.length, locale)} / {formatCount(row.databases.length, locale)} / {formatCount(row.mailboxes, locale)}
        </span>
      ),
    },
    {
      id: 'disk',
      header: translate(locale, 'xwhmServer.common.disk'),
      align: 'end',
      cell: row => <span className="tabular-nums"><Bdi>{formatBytes(row.diskBytes, locale)}</Bdi></span>,
      mobileRole: 'metric',
    },
  ]

  const reviewColumns: DataTableColumn<ReviewAccount>[] = [
    {
      id: 'account',
      header: translate(locale, 'xwhmServer.common.account'),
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
      header: translate(locale, 'xwhmServer.transferSessionWizard.planHere'),
      cell: row => <div className="grid gap-2">
        <Bdi className="font-mono">{row.plan}</Bdi>
        {row.dedicatedIpv4 && <span className="text-sm text-muted">
          {translate(locale, 'xwhmServer.transferSessionWizard.dedicatedAddress')} <Bdi>IPv4</Bdi>
        </span>}
      </div>,
      mobileRole: 'secondary',
    },
    {
      id: 'domains',
      header: translate(locale, 'xwhmServer.common.domains'),
      cell: row => (
        <div className="space-y-1">
          <span className="tabular-nums">{formatCount(row.domains.length, locale)}</span>
          {row.droppedDomains.length > 0 && (
            <p className="text-[12px] text-warn">
              {translate(locale, 'xwhmServer.transferSessionWizard.leftBehind')} <Bdi className="font-mono">{row.droppedDomains.join(', ')}</Bdi>
            </p>
          )}
          {row.phpFallback.length > 0 && (
            <p className="text-[12px] text-muted">
              {translate(locale, 'xwhmServer.transferSessionWizard.nearestInstalledPhpReplaces')} <Bdi className="font-mono">{row.phpFallback.join(', ')}</Bdi>
            </p>
          )}
        </div>
      ),
    },
    {
      id: 'contents',
      header: translate(locale, 'xwhmServer.transferSessionWizard.databasesMailboxes'),
      cell: row => (
        <span className="tabular-nums text-text-2">
          {formatCount(row.databases.length, locale)} / {formatCount(row.mailboxes, locale)}
          {row.renamedDatabases.length > 0 && (
            <p className="text-[12px] text-warn">
              {translate(locale, 'xwhmServer.transferSessionWizard.databasesRenamed')}{' '}
              <Bdi className="font-mono">{row.renamedDatabases.map(d => `${d.source} → ${d.target}`).join(', ')}</Bdi>
            </p>
          )}
          {row.leftBehind.length > 0 && (
            <p className="text-[12px] text-warn">
              {translate(locale, 'xwhmServer.transferSessionWizard.settingsLeftBehind')}{' '}
              {new Intl.ListFormat(locale, { style: 'short', type: 'unit' }).format(row.leftBehind.map(kind => LEFT_KINDS[kind] ? translate(locale, LEFT_KINDS[kind]) : kind))}
            </p>
          )}
        </span>
      ),
    },
    {
      id: 'disk',
      header: translate(locale, 'xwhmServer.common.disk'),
      align: 'end',
      cell: row => <span className="tabular-nums"><Bdi>{formatBytes(row.diskBytes, locale)}</Bdi></span>,
      mobileRole: 'metric',
    },
  ]

  const errorLine = stepError && <p role="alert" className="text-sm text-bad">{stepError}</p>

  const steps: WizardStep[] = [
    {
      id: 'discover',
      title: translate(locale, 'xwhmServer.transferSessionWizard.discover'),
      description: translate(locale, 'xwhmServer.transferSessionWizard.readSourceServerAccountsStored'),
      validate: () => session.inventory !== null,
      content: (
        <div className="space-y-4">
          <dl className="grid grid-cols-1 gap-4 @min-[32rem]/wizard:grid-cols-3">
            <div className="space-y-2">
              <dt className="text-[12px] text-muted">{translate(locale, 'xwhmServer.transferSessionWizard.source')}</dt>
              <dd className="font-mono text-sm"><Bdi>{summary.source}</Bdi></dd>
            </div>
            <div className="space-y-2">
              <dt className="text-[12px] text-muted">{translate(locale, 'xwhmServer.transferSessionWizard.hostVersion')}</dt>
              <dd className="font-mono text-sm">
                {session.source ? <Bdi>{`${session.source.hostname} ${session.source.version}`}</Bdi> : '—'}
              </dd>
            </div>
            <div className="space-y-2">
              <dt className="text-[12px] text-muted">{translate(locale, 'xwhmServer.transferSessionWizard.accountsPlansFound')}</dt>
              <dd className="tabular-nums text-sm">
                {session.inventory ? `${formatCount(accounts.length, locale)} / ${formatCount(sourcePlans.length, locale)}` : '—'}
              </dd>
            </div>
          </dl>
          {session.state === 'created' && (
            <div className="space-y-2">
              <p className="text-sm text-text-2">
                {translate(locale, 'xwhmServer.transferSessionWizard.sourceHasNotBeenRead')}
              </p>
              <Button
                variant="primary"
                loading={busy}
                disabled={busy || !canDiscover}
                onClick={() => void act({ action: 'discover' }, translate(locale, 'xwhmServer.transferSessionWizard.sourceDiscovered'))}
              >
                {translate(locale, 'xwhmServer.transferSessionWizard.discoverSource')}
              </Button>
            </div>
          )}
          {errorLine}
        </div>
      ),
    },
    {
      id: 'select',
      title: translate(locale, 'xwhmServer.transferSessionWizard.select'),
      description: translate(locale, 'xwhmServer.transferSessionWizard.chooseAccountsPlansBringServer'),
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
              {translate(locale, 'xwhmServer.transferSessionWizard.selectWholeServer')}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              disabled={busy || (selection.values.accounts.length === 0 && selection.values.plans.length === 0)}
              onClick={() => selection.setValues({ accounts: [], plans: [] })}
            >
              {translate(locale, 'xwhmServer.transferSessionWizard.clearSelection')}
            </Button>
          </div>
          <DataTable
            rows={accounts}
            columns={accountColumns}
            getRowId={r => r.username}
            getRowLabel={r => r.username}
            emptyTitle={translate(locale, 'xwhmServer.transferSessionWizard.sourceHasNoAccounts')}
          />
          {sourcePlans.length > 0 && (
            <fieldset className="space-y-2">
              <legend className="text-[13px] font-semibold text-text">{translate(locale, 'xwhmServer.transferSessionWizard.plans')}</legend>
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
                translate(locale, 'xwhmServer.transferSessionWizard.selectionSaved'),
              )}
            >
              {translate(locale, 'xwhmServer.transferSessionWizard.saveSelection')}
            </Button>
            <span className="text-sm text-muted tabular-nums">
              {translate(locale, 'xwhmServer.transferSessionWizard.selected')}: {formatCount(selection.values.accounts.length, locale)} / {formatCount(selection.values.plans.length, locale)}
            </span>
          </div>
          {errorLine}
        </div>
      ),
    },
    {
      id: 'resolve',
      title: translate(locale, 'xwhmServer.transferSessionWizard.resolve'),
      description: translate(locale, 'xwhmServer.transferSessionWizard.chooseWhatHappensEachName'),
      validate: () => selected && summary.unresolvedConflictCount === 0,
      content: (
        <div className="space-y-4">
          {session.conflicts.length === 0 ? (
            <EmptyState
              title={translate(locale, 'xwhmServer.transferSessionWizard.noConflicts')}
              description={translate(locale, 'xwhmServer.transferSessionWizard.nothingSelectionClashesServer')}
            />
          ) : (
            <>
            {openConflicts.length > 1 && bulkChoices.length > 0 && (
              <div className="rounded-control border border-line bg-subtle p-4 space-y-4">
                <p className="text-sm font-medium text-text">
                  {translate(locale, 'xwhmServer.transferSessionWizard.answerOpenConflictsTogetherOpenconflictscount', { openConflictsCount: formatCount(openConflicts.length, locale) })}
                </p>
                <div className="grid grid-cols-1 items-end gap-4 @min-[32rem]/wizard:grid-cols-2 @min-[68rem]/wizard:grid-cols-3">
                  <Field label={translate(locale, 'xwhmServer.transferSessionWizard.everyConflictAllows')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={bulk.action}
                        onValueChange={action => setBulk({ action, to: '' })}
                        placeholder={translate(locale, 'xwhmServer.transferSessionWizard.choose')}
                        options={bulkChoices.map(c => ({ value: c, label: choiceLabel(locale, c) }))}
                      />
                    )}
                  </Field>
                  {bulk.action === 'map-plan' && (
                    <Field label={translate(locale, 'xwhmServer.transferSessionWizard.planHere')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={bulk.to}
                          onValueChange={to => setBulk({ ...bulk, to })}
                          placeholder={translate(locale, 'xwhmServer.transferSessionWizard.choose')}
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
                      {translate(locale, 'xwhmServer.transferSessionWizard.applyBulktargetscount', { bulkTargetsCount: formatCount(bulkTargets.length, locale) })}
                    </Button>
                  </div>
                </div>
              </div>
            )}
            {editedDrafts.length > 1 && (
              <Button variant="primary" loading={busy} disabled={busy} onClick={() => void resolveMany(editedDrafts)}>
                {translate(locale, 'xwhmServer.transferSessionWizard.saveEditeddraftscountEditedAnswers', { editedDraftsCount: formatCount(editedDrafts.length, locale) })}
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
                      <StatusBadge tone={saved ? 'ok' : 'warn'} label={saved ? choiceLabel(locale, saved.action) : translate(locale, 'xwhmServer.transferSessionWizard.open')} />
                      <span className="font-mono text-sm font-medium"><Bdi>{conflict.subject}</Bdi></span>
                      {conflict.value !== conflict.subject && <span className="font-mono text-sm text-text-2"><Bdi>{conflict.value}</Bdi></span>}
                      <span className="text-sm text-muted">{conflictKindLabel(locale, conflict.kind)}: {conflict.detail}</span>
                    </div>
                    <div className="grid grid-cols-1 items-end gap-4 @min-[32rem]/wizard:grid-cols-2 @min-[68rem]/wizard:grid-cols-3">
                      <Field label={translate(locale, 'xwhmServer.transferSessionWizard.resolution')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={draft.action}
                            onValueChange={action => setDraft({ action, to: action === saved?.action ? saved.to ?? '' : '' })}
                            placeholder={translate(locale, 'xwhmServer.transferSessionWizard.choose')}
                            options={conflict.choices.map(c => ({ value: c, label: choiceLabel(locale, c) }))}
                          />
                        )}
                      </Field>
                      {draft.action === 'rename' && (
                        <Field label={translate(locale, 'xwhmServer.transferSessionWizard.newName')}>
                          {({ id }) => <Input id={id} technicalLtr value={draft.to} onChange={e => setDraft({ ...draft, to: e.target.value.trim() })} />}
                        </Field>
                      )}
                      {draft.action === 'map-plan' && (
                        <Field label={translate(locale, 'xwhmServer.transferSessionWizard.planHere')}>
                          {({ id }) => (
                            <Select
                              id={id}
                              value={draft.to}
                              onValueChange={to => setDraft({ ...draft, to })}
                              placeholder={translate(locale, 'xwhmServer.transferSessionWizard.choose')}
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
                            translate(locale, 'xwhmServer.transferSessionWizard.resolutionSaved'),
                          ).then(ok => {
                            if (!ok) return
                            setDrafts(current => {
                              const next: Record<string, { action: string; to: string }> = { ...current }
                              delete next[conflict.id]
                              return next
                            })
                          })}
                        >
                          {translate(locale, 'common.apply')}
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
      title: translate(locale, 'xwhmServer.transferSessionWizard.review'),
      description: translate(locale, 'xwhmServer.transferSessionWizard.checkWhatRunCreatesHere'),
      validate: () => session.state === 'reviewed' && entry.digest !== null && canRun && (preflight?.blocking.length ?? 0) === 0,
      content: (
        <div className="space-y-4">
          {session.state === 'selected' && (
            <div className="space-y-2">
              <p className="text-sm text-text-2">
                {translate(locale, 'xwhmServer.transferSessionWizard.buildReviewCheckNamesPlans')}
              </p>
              <Button
                variant="primary"
                loading={busy}
                disabled={busy}
                onClick={() => void act({ action: 'review' }, translate(locale, 'xwhmServer.transferSessionWizard.reviewReady'))}
              >
                {translate(locale, 'xwhmServer.transferSessionWizard.buildReview')}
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
              emptyTitle={translate(locale, 'xwhmServer.transferSessionWizard.noAccountsTransferred')}
            />
          )}
          {session.state === 'reviewed' && (
            <section aria-labelledby={`preflight-${session.id}`} className="rounded-control border border-line p-4 space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-4">
                <div className="space-y-2">
                  <h3 id={`preflight-${session.id}`} className="text-[14px] font-semibold text-text">
                    {translate(locale, 'xwhmServer.transferSessionWizard.checksBeforeMove')}
                  </h3>
                  <p className="text-[13px] text-text-2">
                    {translate(locale, 'xwhmServer.transferSessionWizard.freeSpacePhpVersionsXpanel')}
                  </p>
                </div>
                <Button variant="secondary" loading={busy} disabled={busy} onClick={() => void runChecks()}>
                  {preflight ? translate(locale, 'xwhmServer.transferSessionWizard.checkAgain') : translate(locale, 'xwhmServer.transferSessionWizard.runChecks')}
                </Button>
              </div>
              {preflight && (
                <div className="space-y-2" role="status">
                  {preflight.blocking.length === 0 && preflight.warnings.length === 0 && (
                    <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.transferSessionWizard.nothingStopsMove')} />
                  )}
                  {[...preflight.blocking.map(p => ['bad', p] as const), ...preflight.warnings.map(p => ['warn', p] as const)].map(([tone, p]) => (
                    <div key={`${p.code}-${p.message}`} className="flex flex-wrap items-start gap-2 text-[13px]">
                      <StatusBadge tone={tone} label={tone === 'bad' ? translate(locale, 'xwhmServer.transferSessionWizard.blocksMove') : translate(locale, 'xwhmServer.transferSessionWizard.check')} />
                      <span className="text-text">{p.message}</span>
                      <span className="text-muted">{p.fix}</span>
                    </div>
                  ))}
                  <p className="text-[12px] text-muted tabular-nums">
                    {translate(locale, 'xwhmServer.common.accounts')}: {formatCount(preflight.accounts, locale)} · <Bdi>{formatBytes(preflight.diskBytes, locale)}</Bdi>
                  </p>
                </div>
              )}
            </section>
          )}
          {!canRun && (
            <p className="text-sm text-muted">
              {translate(locale, 'xwhmServer.transferSessionWizard.runningCopyNotAvailableServer')}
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
          ? translate(locale, 'xwhmServer.transferSessionWizard.planSourceUsesTargetHere', { source: p.source, target: p.target })
          : translate(locale, 'xwhmServer.transferSessionWizard.planSourceCreatedHereTarget', { source: p.source, target: p.target })),
        ...(review.skipped.length > 0 ? [`${translate(locale, 'xwhmServer.transferSessionWizard.skippedAccounts')} ${review.skipped.join(', ')}`] : []),
      ]
    : []

  return (
    <Wizard
      steps={steps}
      dryRunPlan={dryRunPlan}
      summaryItems={[
        { label: translate(locale, 'xwhmServer.common.state'), value: <StatusBadge tone="info" label={stateLabel(locale, session.state)} /> },
        { label: translate(locale, 'xwhmServer.transferSessionWizard.accountsFound'), value: formatCount(summary.foundCount, locale) },
        { label: translate(locale, 'xwhmServer.transferSessionWizard.selected'), value: formatCount(summary.selectedCount, locale) },
        { label: translate(locale, 'xwhmServer.transferSessionWizard.openConflicts'), value: formatCount(summary.unresolvedConflictCount, locale) },
        { label: translate(locale, 'xwhmServer.transferSessionWizard.readyRun'), value: formatCount(summary.readyCount, locale) },
      ]}
      submitting={busy}
      submitLabel={translate(locale, 'xwhmServer.transferSessionWizard.runTransfer')}
      onSubmit={() => act({ action: 'run', digest: entry.digest }, translate(locale, 'xwhmServer.transferSessionWizard.transferStarted')).then(() => undefined)}
    />
  )
}
