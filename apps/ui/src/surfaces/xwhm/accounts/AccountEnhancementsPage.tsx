import { Pencil, Plus, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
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
} from '../../../components/index.ts'
import { apiGet, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [rootView, setRootView] = useState<RootEnhancementsView | null>(null)
  const [resellerView, setResellerView] = useState<ResellerEnhancementsView | null>(null)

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

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      if (isRoot) {
        const res = await apiGet<RootEnhancementsView>('/api/server/account-enhancements')
        setRootView(res)
      } else {
        const res = await apiGet<ResellerEnhancementsView>('/api/accounts/enhancements')
        setResellerView(res)
      }
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setLoading(false)
    }
  }, [isRoot, locale])

  useEffect(() => {
    void load()
  }, [load])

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
      const next = await apiPut<RootEnhancementsView>('/api/server/account-enhancements', {
        expectedRevision: rootView.revision,
        ...draft,
      })
      setRootView(next)
      pushToast({ title: successTitle, tone: 'ok' })
      return true
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Save failed', 'تعذر الحفظ'),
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
            targetLabel: `${bi(locale, 'Plan', 'خطة')}: ${planMap.get(planId) ?? planId}`,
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
            targetLabel: `${bi(locale, 'Account', 'حساب')}: ${accMap.get(accId) ?? accId}`,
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
    const def = definitions.find(d => d.id === assignEnhId)
    if (!def || !assignTargetId) return
    const val: true | number = def.kind === 'flag' ? true : Number(assignValue)
    if (def.kind === 'limit' && (!Number.isSafeInteger(val) || (val as number) < (def.min ?? 0) || (val as number) > (def.max ?? 1_000_000_000))) {
      pushToast({ title: bi(locale, 'Invalid enhancement value', 'قيمة الترقية غير صالحة'), tone: 'bad' })
      return
    }

    if (isRoot) {
      const ok = await saveRootDocument((doc) => {
        const map = assignScope === 'plan' ? doc.planAssignments : doc.accountAssignments
        map[assignTargetId] = { ...map[assignTargetId], [def.id]: val }
      }, bi(locale, 'Enhancement assigned', 'تم تعيين الترقية'))
      if (ok) setAssignDialogOpen(false)
    } else if (resellerView) {
      setSaving(true)
      try {
        await apiPut(`/api/accounts/${assignTargetId}/enhancements`, {
          enhancement: def.id,
          value: val,
          expectedRevision: resellerView.revision,
        })
        pushToast({ title: bi(locale, 'Enhancement assigned', 'تم تعيين الترقية'), tone: 'ok' })
        setAssignDialogOpen(false)
        await load()
      } catch (err) {
        const info = extractErrorMessage(err, locale)
        pushToast({ title: bi(locale, 'Assignment failed', 'تعذر التعيين'), description: info.message, tone: 'bad' })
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
      }, bi(locale, 'Assignment removed', 'تمت إزالة التعيين'))
    } else if (resellerView) {
      setSaving(true)
      try {
        await apiPut(`/api/accounts/${row.targetId}/enhancements`, {
          enhancement: row.enhancementId,
          value: null,
          expectedRevision: resellerView.revision,
        })
        pushToast({ title: bi(locale, 'Assignment removed', 'تمت إزالة التعيين'), tone: 'ok' })
        await load()
      } catch (err) {
        const info = extractErrorMessage(err, locale)
        pushToast({ title: bi(locale, 'Removal failed', 'تعذرت الإزالة'), description: info.message, tone: 'bad' })
      } finally {
        setSaving(false)
      }
    }
  }, [isRoot, resellerView, locale, pushToast, load])

  const assignmentColumns = useMemo<DataTableColumn<AssignmentRow>[]>(() => [
    {
      id: 'target',
      header: bi(locale, 'Target', 'الهدف'),
      sortValue: r => r.targetLabel,
      mobileRole: 'primary',
      cell: r => <span className="font-medium text-text"><Bdi>{r.targetLabel}</Bdi></span>,
    },
    {
      id: 'enhancement',
      header: bi(locale, 'Enhancement', 'الترقية'),
      sortValue: r => r.enhancementLabel,
      mobileRole: 'secondary',
      cell: r => r.enhancementLabel,
    },
    {
      id: 'value',
      header: bi(locale, 'Value', 'القيمة'),
      mobileRole: 'metric',
      cell: r => r.value === true
        ? <StatusBadge tone="ok" label={t('common.enabled')} />
        : <span className="font-mono tabular-nums"><Bdi>{formatNumber(r.value, locale)}</Bdi></span>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => void handleRemoveAssignment(r)}>
          {t('common.delete')}
        </Button>
      ),
    },
  ], [locale, t, handleRemoveAssignment])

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
      header: bi(locale, 'Label', 'الاسم'),
      sortValue: r => r.label,
      mobileRole: 'primary',
      cell: r => <span className="font-semibold text-text">{r.label}</span>,
    },
    {
      id: 'kind',
      header: bi(locale, 'Type', 'النوع'),
      cell: r => r.kind === 'flag' ? bi(locale, 'Toggle (On/Off)', 'مفتاح (تشغيل/إيقاف)') : bi(locale, 'Numeric limit', 'حد رقمي'),
    },
    {
      id: 'range',
      header: bi(locale, 'Range', 'النطاق'),
      mobileRole: 'metric',
      cell: r => r.kind === 'flag' ? '—' : <span className="font-mono tabular-nums"><Bdi>{formatNumber(r.min ?? 0, locale)} – {formatNumber(r.max ?? 0, locale)}</Bdi></span>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
        <div className="flex items-center justify-end gap-2">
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
          <Button variant="ghost" size="sm" leadingIcon={<Trash2 className="size-3.5 text-bad" />} onClick={() => setDeleteDefTarget(r)}>
            {t('common.delete')}
          </Button>
        </div>
      ),
    },
  ], [locale, t])

  const limitColumns = useMemo<DataTableColumn<ResellerLimitRow>[]>(() => [
    {
      id: 'reseller',
      header: bi(locale, 'Reseller', 'الموزع'),
      sortValue: r => r.resellerUsername,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.resellerUsername}</Bdi></span>,
    },
    {
      id: 'enhancement',
      header: bi(locale, 'Enhancement', 'الترقية'),
      sortValue: r => r.enhancementLabel,
      mobileRole: 'secondary',
      cell: r => r.enhancementLabel,
    },
    {
      id: 'limit',
      header: bi(locale, 'Cap', 'الحد'),
      mobileRole: 'metric',
      cell: r => r.limit === null ? bi(locale, 'Unlimited', 'غير محدود') : <span className="tabular-nums"><Bdi>{formatNumber(r.limit, locale)}</Bdi></span>,
    },
    {
      id: 'used',
      header: bi(locale, 'In use', 'المستخدم'),
      numeric: true,
      cell: r => <span className="tabular-nums"><Bdi>{formatNumber(r.used, locale)}</Bdi></span>,
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => (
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
            }, bi(locale, 'Reseller limit removed', 'تمت إزالة حد الموزع'))
          }}
        >
          {t('common.delete')}
        </Button>
      ),
    },
  ], [locale, t])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={rootView?.state === 'invalid' ? 'host-gated' : (page.disposition ?? 'verified')} />}
        primaryAction={{
          label: bi(locale, 'Assign enhancement', 'تعيين ترقية'),
          icon: <Plus className="size-4" />,
          disabled: definitions.length === 0,
          onClick: openAssignDialog,
        }}
        secondaryActions={isRoot ? [
          {
            id: 'new-def',
            label: bi(locale, 'Define enhancement', 'تعريف ترقية جديدة'),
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
            label: bi(locale, 'Set reseller limit', 'تعيين حد موزع'),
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
              label: bi(locale, 'Assignments', 'التعيينات'),
              content: (
                <DataTable
                  rows={assignmentRows}
                  columns={assignmentColumns}
                  getRowId={r => r.key}
                  getRowLabel={r => r.targetLabel}
                  searchable
                  emptyTitle={bi(locale, 'No enhancement assignments yet', 'لا توجد تعيينات ترقية بعد')}
                  emptyDescription={bi(locale, 'Define an enhancement first, then assign it to plans or accounts.', 'عرّف ترقية أولًا ثم عيّنها للخطط أو الحسابات.')}
                />
              ),
            },
            {
              value: 'definitions',
              label: bi(locale, 'Definitions', 'التعريفات'),
              content: (
                <DataTable
                  rows={definitions}
                  columns={definitionColumns}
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
                      {bi(locale, 'Define enhancement', 'تعريف ترقية')}
                    </Button>
                  }
                  emptyTitle={bi(locale, 'No enhancements defined', 'لا توجد ترقيات معرّفة')}
                />
              ),
            },
            {
              value: 'limits',
              label: bi(locale, 'Reseller limits', 'حدود الموزعين'),
              content: (
                <DataTable
                  rows={resellerLimitRows}
                  columns={limitColumns}
                  getRowId={r => r.key}
                  getRowLabel={r => r.resellerUsername}
                  searchable
                  emptyTitle={bi(locale, 'No reseller caps configured', 'لا توجد حدود مخصصة للموزعين')}
                />
              ),
            },
          ]}
        />
      ) : (
        <DataTable
          rows={assignmentRows}
          columns={assignmentColumns}
          getRowId={r => r.key}
          getRowLabel={r => r.targetLabel}
          searchable
          emptyTitle={bi(locale, 'No account enhancements assigned', 'لا توجد ترقيات معينة للحسابات')}
          emptyDescription={bi(locale, 'Assign available enhancements granted by root to your owned accounts.', 'عيّن الترقيات المتاحة الممنوحة من المدير العام لحساباتك.')}
        />
      )}

      <Dialog
        open={defDialogOpen}
        onOpenChange={(open) => { if (!open && !saving) setDefDialogOpen(false) }}
        title={bi(locale, 'Enhancement definition', 'تعريف الترقية')}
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
                }, bi(locale, 'Enhancement saved', 'تم حفظ الترقية'))
                if (ok) setDefDialogOpen(false)
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label="ID" required hint={bi(locale, 'Lowercase letters, digits, hyphens.', 'حروف إنجليزية صغيرة وأرقام وشرطات.')}>
            {({ id, describedBy }) => (
              <Input id={id} aria-describedby={describedBy} technicalLtr maxLength={48} value={defId} onChange={e => setDefId(e.target.value)} />
            )}
          </Field>
          <Field label={bi(locale, 'Label', 'الاسم')} required>
            {({ id }) => <Input id={id} maxLength={80} value={defLabel} onChange={e => setDefLabel(e.target.value)} />}
          </Field>
          <Field label={bi(locale, 'Kind', 'النوع')}>
            {({ id }) => (
              <Select
                id={id}
                value={defKind}
                onValueChange={v => setDefKind(v as 'flag' | 'limit')}
                options={[
                  { value: 'flag', label: bi(locale, 'On or off', 'تشغيل أو إيقاف') },
                  { value: 'limit', label: bi(locale, 'Numeric range', 'نطاق رقمي') },
                ]}
              />
            )}
          </Field>
          {defKind === 'limit' && (
            <div className="grid grid-cols-2 gap-4">
              <Field label={bi(locale, 'Minimum', 'الحد الأدنى')}>
                {({ id }) => <Input id={id} type="number" technicalLtr value={defMin} onChange={e => setDefMin(e.target.value)} />}
              </Field>
              <Field label={bi(locale, 'Maximum', 'الحد الأقصى')}>
                {({ id }) => <Input id={id} type="number" technicalLtr value={defMax} onChange={e => setDefMax(e.target.value)} />}
              </Field>
            </div>
          )}
        </div>
      </Dialog>

      <Dialog
        open={assignDialogOpen}
        onOpenChange={(open) => { if (!open && !saving) setAssignDialogOpen(false) }}
        title={bi(locale, 'Assign enhancement', 'تعيين ترقية')}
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
            <Field label={bi(locale, 'Assign to', 'تعيين إلى')}>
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
                    { value: 'plan', label: bi(locale, 'Plan', 'خطة') },
                    { value: 'account', label: bi(locale, 'Account', 'حساب') },
                  ]}
                />
              )}
            </Field>
          )}
          <Field label={assignScope === 'plan' ? bi(locale, 'Plan', 'الخطة') : bi(locale, 'Account', 'الحساب')}>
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
          <Field label={bi(locale, 'Enhancement', 'الترقية')}>
            {({ id }) => (
              <Select
                id={id}
                value={assignEnhId}
                onValueChange={setAssignEnhId}
                options={definitions.map(d => ({ value: d.id, label: d.label }))}
              />
            )}
          </Field>
          {definitions.find(d => d.id === assignEnhId)?.kind === 'limit' && (
            <Field label={bi(locale, 'Value', 'القيمة')}>
              {({ id }) => <Input id={id} type="number" technicalLtr value={assignValue} onChange={e => setAssignValue(e.target.value)} />}
            </Field>
          )}
        </div>
      </Dialog>

      <Dialog
        open={limitDialogOpen}
        onOpenChange={(open) => { if (!open && !saving) setLimitDialogOpen(false) }}
        title={bi(locale, 'Set reseller enhancement limit', 'تعيين حد الترقية للموزع')}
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
                }, bi(locale, 'Reseller limit saved', 'تم حفظ حد الموزع'))
                if (ok) setLimitDialogOpen(false)
              }}
            >
              {t('common.save')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={bi(locale, 'Reseller', 'الموزع')}>
            {({ id }) => (
              <Select
                id={id}
                value={limitResellerId}
                onValueChange={setLimitResellerId}
                options={(rootView?.directory.resellers ?? []).map(r => ({ value: r.id, label: r.username }))}
              />
            )}
          </Field>
          <Field label={bi(locale, 'Enhancement', 'الترقية')}>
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
            label={bi(locale, 'Max accounts (blank = unlimited)', 'الحد الأقصى للحسابات (فارغ = غير محدود)')}
          >
            {({ id }) => <Input id={id} type="number" technicalLtr value={limitValue} onChange={e => setLimitValue(e.target.value)} />}
          </Field>
        </div>
      </Dialog>

      <ConfirmDialog
        open={deleteDefTarget !== null}
        onOpenChange={(open) => { if (!open) setDeleteDefTarget(null) }}
        title={bi(locale, 'Delete enhancement', 'حذف الترقية')}
        description={bi(locale, 'This also removes all assignments and reseller limits referencing this enhancement.', 'سيؤدي ذلك أيضًا إلى إزالة جميع التعيينات وحدود الموزعين المرتبطة بهذه الترقية.')}
        targetLabel={deleteDefTarget?.label}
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
          }, bi(locale, 'Enhancement deleted', 'تم حذف الترقية'))
        }}
      />
    </div>
  )
}
