import { RefreshCw } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  DataTable,
  DateCell,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Wizard,
  useToast,
  type DataTableColumn,
  type WizardStep,
} from '../../../components/index.ts'
import { useWizardReview } from '../../../components/Wizard.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { isUsername } from '../../../lib/form-rules.ts'
import { translate } from '../../../lib/i18n.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

interface AddonCandidate {
  readonly domainId: string
  readonly domain: string
  readonly docRoot: string
  readonly account: { readonly id: string; readonly username: string; readonly status: string }
}

interface ConvertAddonPlan {
  readonly source: { readonly accountId: string; readonly username: string; readonly domainId: string; readonly domain: string; readonly docRoot: string }
  readonly target: { readonly username: string; readonly planId: string; readonly planName: string | null; readonly home: string | null; readonly documentRoot: string | null }
  readonly domains: readonly { readonly id: string; readonly name: string; readonly kind: string; readonly docRoot: string }[]
  readonly mail: { readonly mailboxes: readonly string[]; readonly otherServiceUsers: readonly string[] }
  readonly dns: readonly { readonly zone: string; readonly records: number }[]
  readonly certificates: number
  readonly conflicts: readonly { readonly kind: string; readonly value: string }[]
}

interface JournalEntry {
  readonly id?: string
  readonly domain?: string
  readonly sourceUsername?: string
  readonly targetUsername?: string
  readonly state?: string
  readonly startedAt?: string
}

interface ConvertAddonReadResponse {
  readonly candidates: readonly AddonCandidate[]
  readonly plans: readonly { readonly id: string; readonly name: string }[]
  readonly capabilities: { readonly preview: boolean; readonly apply: boolean; readonly reason: string }
  readonly journal: readonly JournalEntry[]
}

export default function ConvertAddonPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data, loading, error: loadError, reload: loadAll } = useLiveResource((signal) =>
    apiGet<ConvertAddonReadResponse>('/api/transfers/convert-addon', { signal }),
  )
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const [domainChoice, setDomainId] = useState('')
  const [username, setUsername] = useState('')
  const [planChoice, setPlanId] = useState('')
  const domainId = domainChoice || data?.candidates[0]?.domainId || ''
  const planId = planChoice || data?.plans[0]?.id || ''
  const { preflightKey, publish, refresh, review: preview } = useWizardReview<{ plan: ConvertAddonPlan; revision: string }>(
    domainId, username, planId,
  )
  const canApply = Boolean(data?.capabilities.apply && preview?.revision && preview.plan.conflicts.length === 0)
  const [submitting, setSubmitting] = useState(false)

  const selectedCandidate = useMemo(
    () => data?.candidates.find(c => c.domainId === domainId) ?? null,
    [data, domainId],
  )

  const runPreflight = useCallback(async (signal: AbortSignal) => {
    if (!domainId || !planId || !/^[a-z0-9]{1,32}$/.test(username.trim())) {
      return { ok: false, message: translate(locale, 'xwhmServer.convertAddon.enterValidLowercaseUsername') }
    }
    const res = await apiPost<{ plan: ConvertAddonPlan; revision: string }>('/api/transfers/convert-addon/preview', {
      domainId,
      username: username.trim(),
      planId,
    }, { signal })
    if (!res.revision || res.plan.source.domainId !== domainId || res.plan.target.username !== username.trim()
      || res.plan.target.planId !== planId) return { ok: false, message: t('wizard.preflightWarning') }
    publish(signal, res)
    return {
      ok: res.plan.conflicts.length === 0,
      message: res.plan.conflicts.length === 0
        ? t('wizard.preflightPassed')
        : translate(locale, 'xwhmServer.convertAddon.conflictscountConflictsFound', { conflictsCount: formatCount(res.plan.conflicts.length, locale) }),
    }
  }, [domainId, planId, username, locale, t, publish])

  const handleApply = async () => {
    if (!preview || !canApply || submitting) return
    setSubmitting(true)
    try {
      await apiPost('/api/transfers/convert-addon/apply', {
        domainId,
        username: username.trim(),
        planId,
        expectedRevision: preview.revision,
      })
      pushToast({ title: translate(locale, 'xwhmServer.convertAddon.addonDomainConverted'), tone: 'ok' })
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t('xwhmServer.convertAddon.convertAddonDomain') }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      refresh()
      setSubmitting(false)
    }
  }

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'select',
      title: translate(locale, 'xwhmServer.convertAddon.selectAddonDomainTarget'),
      blockedReason: data?.candidates.length ? undefined : translate(locale, 'xwhmServer.convertAddon.noAddonDomainsAvailable'),
      content: (
        <div className="grid grid-cols-1 items-start gap-4 @min-[32rem]/wizard:grid-cols-2">
          <Field className="@min-[32rem]/wizard:col-span-2" label={translate(locale, 'xwhmServer.convertAddon.addonDomain')} required>
            {({ id }) => (
              <Select
                id={id}
                value={domainId}
                onValueChange={setDomainId}
                disabled={(data?.candidates.length ?? 0) === 0}
                placeholder={translate(locale, 'xwhmServer.convertAddon.noAddonDomainsAvailable')}
                options={(data?.candidates ?? []).map(c => ({
                  value: c.domainId,
                  label: `${c.domain} (${c.account.username})`,
                }))}
              />
            )}
          </Field>

          <Field
            label={translate(locale, 'xwhmServer.convertAddon.newAccountUsername')}
            hint={translate(locale, 'xwhmServer.convertAddon.lowercaseAsciiLettersDigitsOnly')}
            required
            problem={isUsername(username.trim()) ? null : t('forms.username')}
          >
            {({ id }) => (
              <Input id={id} technicalLtr value={username} onChange={(e) => setUsername(e.target.value)} placeholder="newacct" />
            )}
          </Field>

          <Field label={translate(locale, 'xwhmServer.common.targetHostingPlan')} required>
            {({ id }) => (
              <Select
                id={id}
                value={planId}
                onValueChange={setPlanId}
                options={(data?.plans ?? []).map(p => ({ value: p.id, label: p.name }))}
              />
            )}
          </Field>
        </div>
      ),
    },
    {
      id: 'preview',
      title: translate(locale, 'xwhmServer.convertAddon.impactConflictCheck'),
      blockedReason: preview && !preview.plan.conflicts.length ? undefined
        : translate(locale, 'xwhmServer.convertAddon.reviewResolveConflictsBeforeContinuing'),
      content: !preview ? (
        <div className="space-y-3">
          <p className="text-[14px] text-text-2">
            {translate(locale, 'xwhmServer.convertAddon.runDryrunPreviewInspectDomains')}
          </p>
          <Button variant="secondary" onClick={refresh}>
            {translate(locale, 'xwhmServer.convertAddon.runPreview')}
          </Button>
        </div>
      ) : (
        <div className="space-y-4">
          {preview.plan.conflicts.length > 0 && (
            <ErrorState
              message={preview.plan.conflicts.map(c => `${c.kind}: ${c.value}`).join(' · ')}
              title={translate(locale, 'xwhmServer.convertAddon.blockingConflictsDetected')}
            />
          )}
          <div className="grid grid-cols-1 @min-[32rem]/wizard:grid-cols-3 gap-3 text-[13px]">
            <div className="rounded-control border border-line bg-subtle p-3">
              <div className="text-muted">{translate(locale, 'xwhmServer.convertAddon.movedDomains')}</div>
              <div className="text-[20px] font-bold tabular-nums">{formatCount(preview.plan.domains.length, locale)}</div>
            </div>
            <div className="rounded-control border border-line bg-subtle p-3">
              <div className="text-muted">{translate(locale, 'xwhmServer.common.mailboxes')}</div>
              <div className="text-[20px] font-bold tabular-nums">{formatCount(preview.plan.mail.mailboxes.length, locale)}</div>
            </div>
            <div className="rounded-control border border-line bg-subtle p-3">
              <div className="text-muted">{translate(locale, 'xwhmServer.common.dnsZones')}</div>
              <div className="text-[20px] font-bold tabular-nums">{formatCount(preview.plan.dns.length, locale)}</div>
            </div>
          </div>
        </div>
      ),
    },
    {
      id: 'confirm',
      title: translate(locale, 'xwhmServer.convertAddon.convert'),
      content: (
        <div className="ds-form">
          {!data?.capabilities.apply && (
            <ErrorState title={translate(locale, 'xwhmServer.convertAddon.hostAgentDisconnectedApplyUnavailable')} />
          )}
          <p className="text-[14px] text-text-2">
            {translate(locale, 'xwhmServer.convertAddon.domainFilesMailboxesDnsRecords')}
          </p>
        </div>
      ),
    },
  ], [locale, data, domainId, username, planId, preview, refresh])

  const journalColumns = useMemo<DataTableColumn<JournalEntry>[]>(() => [
    {
      id: 'domain',
      header: translate(locale, 'xwhmServer.common.domain'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.domain ?? '—'}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'accounts',
      header: translate(locale, 'xwhmServer.convertAddon.transfer'),
      cell: row => (
        <span className="font-mono text-[13px] text-text-2">
          <Bdi>{row.sourceUsername ?? '—'} → {row.targetUsername ?? '—'}</Bdi>
        </span>
      ),
      mobileRole: 'secondary',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: row => <StatusBadge tone={row.state === 'completed' ? 'ok' : 'info'} label={stateLabel(locale, row.state ?? 'recorded')} />,
      mobileRole: 'metric',
    },
    {
      id: 'startedAt',
      header: translate(locale, 'xwhmServer.convertAddon.started'),
      cell: row => <DateCell>{formatTimestamp(row.startedAt, locale)}</DateCell>,
    },
  ], [locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        secondaryActions={[
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => {
              void loadAll()
            },
          },
        ]}
      />

      {error ? (
        <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void loadAll()} />
      ) : loading ? (
        <Skeleton heightClass="h-72" />
      ) : (
        <div className="space-y-6">
          <Wizard
            steps={steps}
            preflightKey={preflightKey}
            submitDisabled={!canApply}
            onPreflight={domainId && planId && /^[a-z0-9]{1,32}$/.test(username.trim()) ? runPreflight : undefined}
            dryRunPlan={
              preview
                ? [
                    `${preview.plan.source.domain} -> ${preview.plan.target.username}`,
                    `${translate(locale, 'xwhmServer.convertAddon.documentRoot')} ${preview.plan.target.documentRoot ?? '—'}`,
                  ]
                : []
            }
            summaryItems={[
              { label: translate(locale, 'xwhmServer.convertAddon.sourceDomain'), value: selectedCandidate ? <Bdi>{selectedCandidate.domain}</Bdi> : '—' },
              { label: translate(locale, 'xwhmServer.convertAddon.targetAccount'), value: username ? <Bdi>{username}</Bdi> : '—' },
              { label: translate(locale, 'xwhmServer.convertAddon.applyStatus'), value: data?.capabilities.apply ? t('states.verified') : t('states.hostGated') },
            ]}
            submitting={submitting}
            submitLabel={translate(locale, 'xwhmServer.convertAddon.convertAddonDomain')}
            onSubmit={handleApply}
          />

          <DataTable
            rows={data?.journal ?? []}
            columns={journalColumns}
            getRowId={(r, ) => `${r.id ?? r.domain ?? 'entry'}-${r.startedAt ?? ''}`}
            searchable={false}
            emptyTitle={translate(locale, 'xwhmServer.convertAddon.noConversionHistory')}
          />
        </div>
      )}
    </div>
  )
}
