import { Pencil, Plus, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  ConfirmDialog,
  DataTable,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { isWholeNumber } from '../../../lib/form-rules.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

/** The highest amount the server takes. */
const MAX_AMOUNT = 1_000_000_000

interface EnhancementDefinition {
  readonly id: string
  readonly label: string
  readonly kind: 'flag' | 'limit'
  readonly min: number | null
  readonly max: number | null
}

type EnhancementValues = Readonly<Record<string, true | number>>

interface EnhancementsDocument {
  readonly definitions: readonly EnhancementDefinition[]
  readonly planAssignments: Readonly<Record<string, EnhancementValues>>
  readonly accountAssignments: Readonly<Record<string, EnhancementValues>>
  readonly resellerLimits: Readonly<Record<string, Readonly<Record<string, number | null>>>>
}

interface RootEnhancementsView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly document: EnhancementsDocument
  readonly directory: {
    readonly plans: readonly { readonly id: string; readonly name: string }[]
    readonly accounts: readonly { readonly id: string; readonly username: string; readonly planId: string; readonly ownerId: string | null }[]
    readonly resellers: readonly { readonly id: string; readonly username: string }[]
  }
}

interface ResellerEnhancementsView {
  readonly revision: string
  readonly definitions: readonly EnhancementDefinition[]
  readonly limits: Readonly<Record<string, number | null>> | null
  readonly usage: Readonly<Record<string, number>>
  readonly accounts: readonly {
    readonly id: string
    readonly username: string
    readonly values: EnhancementValues
  }[]
}

interface AssignmentRow {
  readonly key: string
  readonly scope: 'plan' | 'account'
  readonly targetId: string
  readonly targetLabel: string
  readonly enhancementId: string
  readonly enhancementLabel: string
  readonly value: true | number
}

interface ResellerLimitRow {
  readonly key: string
  readonly resellerId: string
  readonly resellerUsername: string
  readonly enhancementId: string
  readonly enhancementLabel: string
  readonly limit: number | null
  readonly used: number
}

export default function AccountEnhancementsPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'

  const { data, loading, error: loadError, reload: load } = useLiveResource(
    async (signal) => {
      if (isRoot) {
        const res = await apiGet<RootEnhancementsView>('/api/server/account-enhancements', { signal })
        return { rootView: res, resellerView: null }
      }
      const res = await apiGet<ResellerEnhancementsView>('/api/accounts/enhancements', { signal })
      return { rootView: null, resellerView: res }
    },
    { deps: [isRoot] },
  )
  const rootView = data?.rootView ?? null
  const resellerView = data?.resellerView ?? null
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  const [defDialogOpen, setDefDialogOpen] = useState(false)
  const [defId, setDefId] = useState('')
  const [defLabel, setDefLabel] = useState('')
  const [defKind, setDefKind] = useState<'flag' | 'limit'>('flag')
  const [defMin, setDefMin] = useState('0')
  const [defMax, setDefMax] = useState('100')
  const [deleteDefTarget, setDeleteDefTarget] = useState<EnhancementDefinition | null>(null)

  const [assignDialogOpen, setAssignDialogOpen] = useState(false)
  const [assignScope, setAssignScope] = useState<'plan' | 'account'>('account')
  const [assignTargetId, setAssignTargetId] = useState('')
  const [assignEnhId, setAssignEnhId] = useState('')
  const [assignValue, setAssignValue] = useState('1')

  const [limitDialogOpen, setLimitDialogOpen] = useState(false)
  const [limitResellerId, setLimitResellerId] = useState('')
  const [limitEnhId, setLimitEnhId] = useState('')
  const [limitValue, setLimitValue] = useState('')

  const [saving, setSaving] = useState(false)

  const saveRootDocument = async (mutate: (doc: {
    definitions: EnhancementDefinition[]
    planAssignments: Record<string, Record<string, true | number>>
    accountAssignments: Record<string, Record<string, true | number>>
    resellerLimits: Record<string, Record<string, number | null>>
  }) => void, successTitle: string) => {
    if (!rootView || saving) return
    const draft = JSON.parse(JSON.stringify(rootView.document)) as {
      definitions: EnhancementDefinition[]
      planAssignments: Record<string, Record<string, true | number>>
      accountAssignments: Record<string, Record<string, true | number>>
      resellerLimits: Record<string, Record<string, number | null>>
    }
    mutate(draft)
    setSaving(true)
    try {
      await apiPut<RootEnhancementsView>('/api/server/account-enhancements', {
        expectedRevision: rootView.revision,
        ...draft,
      })
      await load()
      pushToast({ title: successTitle, tone: 'ok' })
      return true
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.common.saveFailed'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
      return false
    } finally {
      setSaving(false)
    }
  }

  const assignmentRows = useMemo<AssignmentRow[]>(() => {
    if (isRoot && rootView) {
      const defMap = new Map(rootView.document.definitions.map(d => [d.id, d.label]))
      const planMap = new Map(rootView.directory.plans.map(p => [p.id, p.name]))
      const accMap = new Map(rootView.directory.accounts.map(a => [a.id, a.username]))
      const out: AssignmentRow[] = []
      for (const [planId, vals] of Object.entries(rootView.document.planAssignments)) {
        for (const [enhId, val] of Object.entries(vals)) {
          out.push({
            key: `plan:${planId}:${enhId}`,
            scope: 'plan',
            targetId: planId,
            targetLabel: `${translate(locale, 'xwhmAccounts.accountEnhancements.plan')}: ${planMap.get(planId) ?? planId}`,
            enhancementId: enhId,
            enhancementLabel: defMap.get(enhId) ?? enhId,
            value: val,
          })
        }
      }
      for (const [accId, vals] of Object.entries(rootView.document.accountAssignments)) {
        for (const [enhId, val] of Object.entries(vals)) {
          out.push({
            key: `account:${accId}:${enhId}`,
            scope: 'account',
            targetId: accId,
            targetLabel: `${translate(locale, 'xwhmAccounts.accountEnhancements.account')}: ${accMap.get(accId) ?? accId}`,
            enhancementId: enhId,
            enhancementLabel: defMap.get(enhId) ?? enhId,
            value: val,
          })
        }
      }
      return out
    }
    if (!isRoot && resellerView) {
      const defMap = new Map(resellerView.definitions.map(d => [d.id, d.label]))
      const out: AssignmentRow[] = []
      for (const acc of resellerView.accounts) {
        for (const [enhId, val] of Object.entries(acc.values)) {
          out.push({
            key: `account:${acc.id}:${enhId}`,
            scope: 'account',
            targetId: acc.id,
            targetLabel: acc.username,
            enhancementId: enhId,
            enhancementLabel: defMap.get(enhId) ?? enhId,
            value: val,
          })
        }
      }
      return out
    }
    return []
  }, [isRoot, rootView, resellerView, locale])

  const resellerLimitRows = useMemo<ResellerLimitRow[]>(() => {
    if (!rootView) return []
    const defMap = new Map(rootView.document.definitions.map(d => [d.id, d.label]))
    const resMap = new Map(rootView.directory.resellers.map(r => [r.id, r.username]))
    const out: ResellerLimitRow[] = []
    for (const [resellerId, limits] of Object.entries(rootView.document.resellerLimits)) {
      for (const [enhId, limit] of Object.entries(limits)) {
        const used = rootView.directory.accounts.filter(
          a => a.ownerId === resellerId && rootView.document.accountAssignments[a.id]?.[enhId] !== undefined,
        ).length
        out.push({
          key: `${resellerId}:${enhId}`,
          resellerId,
          resellerUsername: resMap.get(resellerId) ?? resellerId,
          enhancementId: enhId,
          enhancementLabel: defMap.get(enhId) ?? enhId,
          limit,
          used,
        })
      }
    }
    return out
  }, [rootView])

  const definitions = isRoot ? (rootView?.document.definitions ?? []) : (resellerView?.definitions ?? [])

  const assignDefinition = definitions.find(d => d.id === assignEnhId)

  const amountProblem = (raw: string, min = 0, max = MAX_AMOUNT) => (isWholeNumber(raw, min, max)
    ? null : t('forms.wholeRange', { min: formatNumber(min, locale), max: formatNumber(max, locale) }))

  const openAssignDialog = () => {
    const scope = isRoot ? 'plan' : 'account'
    setAssignScope(scope)
    if (isRoot && rootView) {
      setAssignTargetId(rootView.directory.plans[0]?.id ?? rootView.directory.accounts[0]?.id ?? '')
    } else if (resellerView) {
      setAssignTargetId(resellerView.accounts[0]?.id ?? '')
    }
    setAssignEnhId(definitions[0]?.id ?? '')
    setAssignValue(String(definitions[0]?.min ?? 1))
    setAssignDialogOpen(true)
  }

  const handleAssignSave = async () => {
    const def = assignDefinition
    if (!def || !assignTargetId) return
    const val: true | number = def.kind === 'flag' ? true : Number(assignValue)

    if (isRoot) {
      const ok = await saveRootDocument((doc) => {
        const map = assignScope === 'plan' ? doc.planAssignments : doc.accountAssignments
        map[assignTargetId] = { ...map[assignTargetId], [def.id]: val }
      }, translate(locale, 'xwhmAccounts.accountEnhancements.enhancementAssigned'))
      if (ok) setAssignDialogOpen(false)
    } else if (resellerView) {
      setSaving(true)
      try {
        await apiPut(`/api/accounts/${assignTargetId}/enhancements`, {
          enhancement: def.id,
          value: val,
          expectedRevision: resellerView.revision,
        })
        pushToast({ title: translate(locale, 'xwhmAccounts.accountEnhancements.enhancementAssigned'), tone: 'ok' })
        setAssignDialogOpen(false)
        await load()
      } catch (err) {
        const info = extractErrorMessage(err, locale)
        pushToast({ title: translate(locale, 'xwhmAccounts.accountEnhancements.assignmentFailed'), description: info.message, tone: 'bad' })
      } finally {
        setSaving(false)
      }
    }
  }

  const handleRemoveAssignment = useCallback(async (row: AssignmentRow) => {
    if (isRoot) {
      await saveRootDocument((doc) => {
        const map = row.scope === 'plan' ? doc.planAssignments : doc.accountAssignments
        const kept = { ...map[row.targetId] }
        delete kept[row.enhancementId]
        if (Object.keys(kept).length > 0) map[row.targetId] = kept
        else delete map[row.targetId]
      }, translate(locale, 'xwhmAccounts.accountEnhancements.assignmentRemoved'))
    } else if (resellerView) {
      setSaving(true)
      try {
        await apiPut(`/api/accounts/${row.targetId}/enhancements`, {
          enhancement: row.enhancementId,
          value: null,
          expectedRevision: resellerView.revision,
        })
        pushToast({ title: translate(locale, 'xwhmAccounts.accountEnhancements.assignmentRemoved'), tone: 'ok' })
        await load()
      } catch (err) {
        const info = extractErrorMessage(err, locale)
        pushToast({ title: translate(locale, 'xwhmAccounts.accountEnhancements.removalFailed'), description: info.message, tone: 'bad' })
      } finally {
        setSaving(false)
      }
    }
  }, [isRoot, resellerView, locale, pushToast, load])

  const assignmentColumns = useMemo<DataTableColumn<AssignmentRow>[]>(() => [
    {
      id: 'target',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.target'),
      sortValue: r => r.targetLabel,
      mobileRole: 'primary',
      cell: r => <span className="font-medium text-text"><Bdi>{r.targetLabel}</Bdi></span>,
    },
    {
      id: 'enhancement',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.enhancement'),
      sortValue: r => r.enhancementLabel,
      mobileRole: 'secondary',
      cell: r => r.enhancementLabel,
    },
    {
      id: 'value',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.value'),
      mobileRole: 'metric',
      cell: r => r.value === true
        ? <StatusBadge tone="ok" label={t('common.enabled')} />
        : <span className="font-mono tabular-nums"><Bdi>{formatNumber(r.value, locale)}</Bdi></span>,
    },
  ], [locale, t])

  const assignmentActions = useMemo<RowAction<AssignmentRow>[]>(() => [
    {
      id: 'delete',
      action: r => (
        <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => void handleRemoveAssignment(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [t, handleRemoveAssignment])

  const definitionColumns = useMemo<DataTableColumn<EnhancementDefinition>[]>(() => [
    {
      id: 'id',
      header: 'ID',
      sortValue: r => r.id,
      mobileRole: 'secondary',
      cell: r => <span className="font-mono text-[13px]"><Bdi>{r.id}</Bdi></span>,
    },
    {
      id: 'label',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.label'),
      sortValue: r => r.label,
      mobileRole: 'primary',
      cell: r => <span className="font-semibold text-text">{r.label}</span>,
    },
    {
      id: 'kind',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.type'),
      cell: r => r.kind === 'flag' ? translate(locale, 'xwhmAccounts.accountEnhancements.toggleOff') : translate(locale, 'xwhmAccounts.accountEnhancements.numericLimit'),
    },
    {
      id: 'range',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.range'),
      mobileRole: 'metric',
      cell: r => r.kind === 'flag' ? '—' : <span className="font-mono tabular-nums"><Bdi>{formatNumber(r.min ?? 0, locale)} – {formatNumber(r.max ?? 0, locale)}</Bdi></span>,
    },
  ], [locale])

  const definitionActions = useMemo<RowAction<EnhancementDefinition>[]>(() => [
    {
      id: 'edit',
      action: r => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Pencil className="size-3.5" />}
          onClick={() => {
            setDefId(r.id)
            setDefLabel(r.label)
            setDefKind(r.kind)
            setDefMin(r.min === null ? '0' : String(r.min))
            setDefMax(r.max === null ? '100' : String(r.max))
            setDefDialogOpen(true)
          }}
        >
          {t('common.edit')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: r => (
        <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => setDeleteDefTarget(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [t])

  const limitColumns = useMemo<DataTableColumn<ResellerLimitRow>[]>(() => [
    {
      id: 'reseller',
      header: translate(locale, 'xwhmAccounts.common.reseller'),
      sortValue: r => r.resellerUsername,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.resellerUsername}</Bdi></span>,
    },
    {
      id: 'enhancement',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.enhancement'),
      sortValue: r => r.enhancementLabel,
      mobileRole: 'secondary',
      cell: r => r.enhancementLabel,
    },
    {
      id: 'limit',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.cap'),
      mobileRole: 'metric',
      cell: r => r.limit === null ? translate(locale, 'xwhmAccounts.common.unlimited') : <span className="tabular-nums"><Bdi>{formatNumber(r.limit, locale)}</Bdi></span>,
    },
    {
      id: 'used',
      header: translate(locale, 'xwhmAccounts.accountEnhancements.use'),
      numeric: true,
      cell: r => <span className="tabular-nums"><Bdi>{formatNumber(r.used, locale)}</Bdi></span>,
    },
  ], [locale])

  const limitActions: readonly RowAction<ResellerLimitRow>[] = [
    {
      id: 'delete',
      action: r => (
        <Button
          variant="ghost"
          size="sm"
          leadingIcon={<Trash2 className="size-3.5 text-bad" />}
          onClick={() => {
            void saveRootDocument((doc) => {
              const kept = { ...doc.resellerLimits[r.resellerId] }
              delete kept[r.enhancementId]
              if (Object.keys(kept).length > 0) doc.resellerLimits[r.resellerId] = kept
              else delete doc.resellerLimits[r.resellerId]
            }, translate(locale, 'xwhmAccounts.accountEnhancements.resellerLimitRemoved'))
          }}
        >
          {t('common.delete')}
        </Button>
      ),
    },
  ]

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={rootView?.state === 'invalid' ? 'host-gated' : (page.disposition ?? 'verified')} />}
        primaryAction={{
          label: translate(locale, 'xwhmAccounts.accountEnhancements.assignEnhancement'),
          icon: <Plus className="size-4" />,
          disabled: definitions.length === 0,
          onClick: openAssignDialog,
        }}
        secondaryActions={isRoot ? [
          {
            id: 'new-def',
            label: translate(locale, 'xwhmAccounts.accountEnhancements.defineEnhancement'),
            icon: <Plus className="size-4" />,
            onSelect: () => {
              setDefId('')
              setDefLabel('')
              setDefKind('flag')
              setDefMin('0')
              setDefMax('100')
              setDefDialogOpen(true)
            },
          },
          {
            id: 'new-limit',
            label: translate(locale, 'xwhmAccounts.accountEnhancements.setResellerLimit'),
            icon: <Plus className="size-4" />,
            disabled: definitions.length === 0 || (rootView?.directory.resellers.length ?? 0) === 0,
            onSelect: () => {
              setLimitResellerId(rootView?.directory.resellers[0]?.id ?? '')
              setLimitEnhId(definitions[0]?.id ?? '')
              setLimitValue('')
              setLimitDialogOpen(true)
            },
          },
        ] : []}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : isRoot ? (
        <Tabs
          defaultValue="assignments"
          items={[
            {
              value: 'assignments',
              label: translate(locale, 'xwhmAccounts.accountEnhancements.assignments'),
              content: (
                <DataTable
                  rows={assignmentRows}
                  columns={assignmentColumns}
                  rowActions={assignmentActions}
                  getRowId={r => r.key}
                  getRowLabel={r => r.targetLabel}
                  searchable
                  emptyTitle={translate(locale, 'xwhmAccounts.accountEnhancements.noEnhancementAssignmentsYet')}
                  emptyDescription={translate(locale, 'xwhmAccounts.accountEnhancements.defineEnhancementFirstAssignPlans')}
                />
              ),
            },
            {
              value: 'definitions',
              label: translate(locale, 'xwhmAccounts.accountEnhancements.definitions'),
              content: (
                <DataTable
                  rows={definitions}
                  columns={definitionColumns}
                  rowActions={definitionActions}
                  getRowId={r => r.id}
                  getRowLabel={r => r.label}
                  searchable
                  toolbarExtra={
                    <Button
                      variant="primary"
                      size="sm"
                      leadingIcon={<Plus className="size-4" />}
                      onClick={() => {
                        setDefId('')
                        setDefLabel('')
                        setDefKind('flag')
                        setDefMin('0')
                        setDefMax('100')
                        setDefDialogOpen(true)
                      }}
                    >
                      {translate(locale, 'xwhmAccounts.accountEnhancements.defineEnhancementButton')}
                    </Button>
                  }
                  emptyTitle={translate(locale, 'xwhmAccounts.accountEnhancements.noEnhancementsDefined')}
                />
              ),
            },
            {
              value: 'limits',
              label: translate(locale, 'xwhmAccounts.accountEnhancements.resellerLimits'),
              content: (
                <DataTable
                  rows={resellerLimitRows}
                  columns={limitColumns}
                  rowActions={limitActions}
                  getRowId={r => r.key}
                  getRowLabel={r => r.resellerUsername}
                  searchable
                  emptyTitle={translate(locale, 'xwhmAccounts.accountEnhancements.noResellerCapsConfigured')}
                />
              ),
            },
          ]}
        />
      ) : (
        <DataTable
          rows={assignmentRows}
          columns={assignmentColumns}
          rowActions={assignmentActions}
          getRowId={r => r.key}
          getRowLabel={r => r.targetLabel}
          searchable
          emptyTitle={translate(locale, 'xwhmAccounts.accountEnhancements.noAccountEnhancementsAssigned')}
          emptyDescription={translate(locale, 'xwhmAccounts.accountEnhancements.assignAvailableEnhancementsGrantedRoot')}
        />
      )}

      <Dialog
        open={defDialogOpen}
        onOpenChange={(open) => { if (!open && !saving) setDefDialogOpen(false) }}
        title={translate(locale, 'xwhmAccounts.accountEnhancements.enhancementDefinition')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setDefDialogOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={saving}
              onClick={async () => {
                const id = defId.trim()
                const label = defLabel.trim()
                const def: EnhancementDefinition = defKind === 'flag'
                  ? { id, label, kind: 'flag', min: null, max: null }
                  : { id, label, kind: 'limit', min: Number(defMin), max: Number(defMax) }
                const ok = await saveRootDocument((doc) => {
                  const idx = doc.definitions.findIndex(d => d.id === id)
                  if (idx >= 0) doc.definitions[idx] = def
                  else doc.definitions.push(def)
                }, translate(locale, 'xwhmAccounts.accountEnhancements.enhancementSaved'))
                if (ok) setDefDialogOpen(false)
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field
            label="ID"
            required
            hint={translate(locale, 'xwhmAccounts.accountEnhancements.lowercaseLettersDigitsHyphens')}
            problem={/^[a-z][a-z0-9-]*$/.test(defId.trim()) ? null : translate(locale, 'xwhmAccounts.accountEnhancements.lowercaseLettersDigitsHyphens')}
          >
            {({ id, describedBy }) => (
              <Input id={id} aria-describedby={describedBy} technicalLtr maxLength={48} value={defId} onChange={e => setDefId(e.target.value)} />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmAccounts.accountEnhancements.label')} required>
            {({ id }) => <Input id={id} maxLength={80} value={defLabel} onChange={e => setDefLabel(e.target.value)} />}
          </Field>
          <Field label={translate(locale, 'xwhmAccounts.accountEnhancements.kind')}>
            {({ id }) => (
              <Select
                id={id}
                value={defKind}
                onValueChange={v => setDefKind(v as 'flag' | 'limit')}
                options={[
                  { value: 'flag', label: translate(locale, 'xwhmAccounts.accountEnhancements.off') },
                  { value: 'limit', label: translate(locale, 'xwhmAccounts.accountEnhancements.numericRange') },
                ]}
              />
            )}
          </Field>
          {defKind === 'limit' && (
            <div className="grid grid-cols-2 gap-4">
              <Field label={translate(locale, 'xwhmAccounts.accountEnhancements.minimum')} required problem={amountProblem(defMin)}>
                {({ id }) => <Input id={id} type="number" technicalLtr value={defMin} onChange={e => setDefMin(e.target.value)} />}
              </Field>
              <Field
                label={translate(locale, 'xwhmAccounts.accountEnhancements.maximum')}
                required
                problem={amountProblem(defMax)
                  ?? (Number(defMax) < Number(defMin) ? translate(locale, 'xwhmAccounts.accountEnhancements.maximumBelowMinimum') : null)}
              >
                {({ id }) => <Input id={id} type="number" technicalLtr value={defMax} onChange={e => setDefMax(e.target.value)} />}
              </Field>
            </div>
          )}
        </div>
      </Dialog>

      <Dialog
        open={assignDialogOpen}
        onOpenChange={(open) => { if (!open && !saving) setAssignDialogOpen(false) }}
        title={translate(locale, 'xwhmAccounts.accountEnhancements.assignEnhancement')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAssignDialogOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleAssignSave()}>
              {t('common.apply')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          {isRoot && rootView && (
            <Field label={translate(locale, 'xwhmAccounts.accountEnhancements.assign')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={assignScope}
                  onValueChange={(v) => {
                    const nextScope = v as 'plan' | 'account'
                    setAssignScope(nextScope)
                    setAssignTargetId(nextScope === 'plan' ? (rootView.directory.plans[0]?.id ?? '') : (rootView.directory.accounts[0]?.id ?? ''))
                  }}
                  options={[
                    { value: 'plan', label: translate(locale, 'xwhmAccounts.accountEnhancements.plan') },
                    { value: 'account', label: translate(locale, 'xwhmAccounts.accountEnhancements.account') },
                  ]}
                />
              )}
            </Field>
          )}
          <Field label={assignScope === 'plan' ? translate(locale, 'xwhmAccounts.common.plan') : translate(locale, 'xwhmAccounts.common.account')} required>
            {({ id }) => (
              <Select
                id={id}
                value={assignTargetId}
                onValueChange={setAssignTargetId}
                options={
                  isRoot && rootView
                    ? (assignScope === 'plan'
                        ? rootView.directory.plans.map(p => ({ value: p.id, label: p.name }))
                        : rootView.directory.accounts.map(a => ({ value: a.id, label: a.username })))
                    : (resellerView?.accounts ?? []).map(a => ({ value: a.id, label: a.username }))
                }
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmAccounts.accountEnhancements.enhancement')} required>
            {({ id }) => (
              <Select
                id={id}
                value={assignEnhId}
                onValueChange={setAssignEnhId}
                options={definitions.map(d => ({ value: d.id, label: d.label }))}
              />
            )}
          </Field>
          {assignDefinition?.kind === 'limit' && (
            <Field
              label={translate(locale, 'xwhmAccounts.accountEnhancements.value')}
              required
              problem={amountProblem(assignValue, assignDefinition.min ?? 0, assignDefinition.max ?? MAX_AMOUNT)}
            >
              {({ id }) => <Input id={id} type="number" technicalLtr value={assignValue} onChange={e => setAssignValue(e.target.value)} />}
            </Field>
          )}
        </div>
      </Dialog>

      <Dialog
        open={limitDialogOpen}
        onOpenChange={(open) => { if (!open && !saving) setLimitDialogOpen(false) }}
        title={translate(locale, 'xwhmAccounts.accountEnhancements.setResellerEnhancementLimit')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setLimitDialogOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button
              variant="primary"
              loading={saving}
              onClick={async () => {
                if (!limitResellerId || !limitEnhId) return
                const parsed = limitValue.trim() === '' ? null : Number(limitValue)
                const ok = await saveRootDocument((doc) => {
                  doc.resellerLimits[limitResellerId] = { ...doc.resellerLimits[limitResellerId], [limitEnhId]: parsed }
                }, translate(locale, 'xwhmAccounts.accountEnhancements.resellerLimitSaved'))
                if (ok) setLimitDialogOpen(false)
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={translate(locale, 'xwhmAccounts.common.reseller')} required>
            {({ id }) => (
              <Select
                id={id}
                value={limitResellerId}
                onValueChange={setLimitResellerId}
                options={(rootView?.directory.resellers ?? []).map(r => ({ value: r.id, label: r.username }))}
              />
            )}
          </Field>
          <Field label={translate(locale, 'xwhmAccounts.accountEnhancements.enhancement')} required>
            {({ id }) => (
              <Select
                id={id}
                value={limitEnhId}
                onValueChange={setLimitEnhId}
                options={definitions.map(d => ({ value: d.id, label: d.label }))}
              />
            )}
          </Field>
          <Field
            label={translate(locale, 'xwhmAccounts.accountEnhancements.maxAccountsBlankUnlimited')}
            problem={amountProblem(limitValue)}
          >
            {({ id }) => <Input id={id} type="number" technicalLtr value={limitValue} onChange={e => setLimitValue(e.target.value)} />}
          </Field>
        </div>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={deleteDefTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteDefTarget(null) }}
        title={translate(locale, 'xwhmAccounts.accountEnhancements.deleteEnhancement')}
        description={translate(locale, 'xwhmAccounts.accountEnhancements.enhancementAssignmentsResellerLimitsDeleted')}
        targetLabel={deleteDefTarget?.label ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteDefTarget) return
          await saveRootDocument((doc) => {
            doc.definitions = doc.definitions.filter(d => d.id !== deleteDefTarget.id)
            for (const map of [doc.planAssignments, doc.accountAssignments, doc.resellerLimits]) {
              for (const [targetId, values] of Object.entries(map)) {
                delete values[deleteDefTarget.id]
                if (Object.keys(values).length === 0) delete map[targetId]
              }
            }
          }, translate(locale, 'xwhmAccounts.accountEnhancements.enhancementDeleted'))
        }}
      />
    </div>
  )
}
