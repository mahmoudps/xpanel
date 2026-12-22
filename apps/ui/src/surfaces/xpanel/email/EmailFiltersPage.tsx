import {
  ArrowDown,
  ArrowRight,
  ArrowUp,
  Code2,
  FlaskConical,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Drawer } from '../../../components/Drawer.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { Select } from '../../../components/Select.tsx'
import { TableSkeleton } from '../../../components/Skeleton.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import {
  ApplicationBadge,
  EmailPageShell,
  getErrorDetail,
} from './shared.tsx'
import type { ServiceUserItem, WorkspacePageProps } from './types.ts'
import './messages.ts'

type ConditionField = 'from' | 'to' | 'subject' | 'header' | 'size' | 'body'
type ConditionComparator = 'contains' | 'is' | 'matches' | 'over' | 'under'
type ActionType = 'fileinto' | 'redirect' | 'discard' | 'reject' | 'keep' | 'mark-read' | 'stop'

interface FilterCondition {
  readonly field: ConditionField
  readonly headerName?: string
  readonly comparator: ConditionComparator
  readonly value: string
}

interface FilterAction {
  readonly type: ActionType
  readonly target?: string
}

interface FilterRule {
  readonly id: string
  readonly name: string
  readonly priority: number
  readonly enabled: boolean
  readonly matchAll: boolean
  readonly conditions: readonly FilterCondition[]
  readonly actions: readonly FilterAction[]
  readonly compiledSieve?: string | null
  readonly application?: { readonly state?: string }
  readonly validation?: { readonly status: string }
}

interface FilterScopeResponse {
  readonly filters?: readonly FilterRule[]
  readonly revision?: string | null
  readonly compilation?: { readonly status: string; readonly reason?: string }
  readonly compiledSieve?: string | null
}

interface FilterTraceResult {
  readonly rules: readonly {
    readonly id: string | null
    readonly name: string | null
    readonly scope: string
    readonly hidden: boolean
    readonly matched: boolean
    readonly stopped: boolean
  }[]
  readonly outcome: {
    readonly folders: readonly string[]
    readonly discarded: boolean
    /** The reject message, which may be empty; none when the message is not rejected. */
    readonly rejected: string | null
    readonly markedRead: boolean
    readonly stopped: boolean
    readonly redirects: readonly (string | null)[]
  }
}

export function EmailFiltersPage(props: WorkspacePageProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()

  const [scopeKey, setScopeKey] = useState('global')
  const { data, loading, error: loadError, reload: loadMailboxesAndFilters } = useLiveResource(async (signal) => {
    const query =
      scopeKey === 'global'
        ? 'scope=global'
        : `scope=mailbox&mailbox=${encodeURIComponent(scopeKey.slice('mailbox:'.length))}`
    const [usersRes, filtersRes] = await Promise.all([
      apiGet<{ serviceUsers?: ServiceUserItem[] }>('/api/service-users', { signal }),
      apiGet<FilterScopeResponse>(`/api/mail/filters?${query}`, { signal }),
    ])
    return {
      mailboxes: (usersRes.serviceUsers ?? [])
        .filter(u => u.services.email)
        .map(u => u.login.toLowerCase())
        .sort(),
      filters: Array.isArray(filtersRes.filters) ? [...filtersRes.filters] : [],
      revision: typeof filtersRes.revision === 'string' ? filtersRes.revision : null,
      compiledSieve: typeof filtersRes.compiledSieve === 'string' ? filtersRes.compiledSieve : null,
      compilationStatus: filtersRes.compilation?.status ?? 'ready',
    }
  }, { topics: ['state', 'job'], deps: [scopeKey] })
  const error = useMemo(
    () => (loadError ? getErrorDetail(loadError, t('states.errorDefaultBody')) : null),
    [loadError, t],
  )
  const mailboxes = useMemo(() => data?.mailboxes ?? [], [data])
  const filters = useMemo<FilterRule[]>(() => data?.filters ?? [], [data])
  const revision = data?.revision ?? null
  const compiledSieve = data?.compiledSieve ?? null
  const compilationStatus = data?.compilationStatus ?? 'ready'

  // Create/Edit drawer
  const [editorOpen, setEditorOpen] = useState(false)
  const [editingRule, setEditingRule] = useState<FilterRule | null>(null)
  const [ruleName, setRuleName] = useState('')
  const [ruleEnabled, setRuleEnabled] = useState(true)
  const [ruleMatchAll, setRuleMatchAll] = useState(true)
  const [conditions, setConditions] = useState<FilterCondition[]>([
    { field: 'from', comparator: 'contains', value: '' },
  ])
  const [actions, setActions] = useState<FilterAction[]>([
    { type: 'fileinto', target: 'Archive' },
  ])
  const [savePending, setSavePending] = useState(false)
  const [saveError, setSaveError] = useState<string | null>(null)

  // Dry-run test drawer
  const [testOpen, setTestOpen] = useState(false)
  const [testFrom, setTestFrom] = useState('sender@example.com')
  const [testTo, setTestTo] = useState('inbox@example.com')
  const [testSubject, setTestSubject] = useState('Invoice')
  const [testBody, setTestBody] = useState('')
  const [testPending, setTestPending] = useState(false)
  const [testError, setTestError] = useState<string | null>(null)
  const [testResult, setTestResult] = useState<FilterTraceResult | null>(null)

  // Sieve preview drawer
  const [sieveOpen, setSieveOpen] = useState(false)

  // Delete confirmation
  const [deleteTarget, setDeleteTarget] = useState<FilterRule | null>(null)

  const scopePayload = useMemo(() => {
    if (scopeKey === 'global') return { scope: 'global' as const }
    return { scope: 'mailbox' as const, mailbox: scopeKey.slice('mailbox:'.length) }
  }, [scopeKey])

  // The filters revision when the editor opened; a concurrent change then gets a 409.
  const [editorRevision, setEditorRevision] = useState<string | null>(null)

  const openNewEditor = () => {
    setEditorRevision(revision)
    setEditingRule(null)
    setRuleName('')
    setRuleEnabled(true)
    setRuleMatchAll(true)
    setConditions([{ field: 'from', comparator: 'contains', value: '' }])
    setActions([{ type: 'fileinto', target: 'Archive' }])
    setSaveError(null)
    setEditorOpen(true)
  }

  const openEditEditor = (rule: FilterRule) => {
    setEditorRevision(revision)
    setEditingRule(rule)
    setRuleName(rule.name)
    setRuleEnabled(rule.enabled)
    setRuleMatchAll(rule.matchAll)
    setConditions(rule.conditions.length > 0 ? [...rule.conditions] : [{ field: 'from', comparator: 'contains', value: '' }])
    setActions(rule.actions.length > 0 ? [...rule.actions] : [{ type: 'keep' }])
    setSaveError(null)
    setEditorOpen(true)
  }

  const handleSaveRule = async (e: React.FormEvent) => {
    e.preventDefault()
    if (savePending) return
    setSavePending(true)
    setSaveError(null)
    try {
      const normalizedConditions = conditions.map(c => {
        if (c.field === 'size') {
          return {
            field: 'size' as const,
            comparator: c.comparator === 'under' ? ('under' as const) : ('over' as const),
            value: c.value.trim(),
          }
        }
        return {
          field: c.field,
          comparator: ['contains', 'is', 'matches'].includes(c.comparator) ? c.comparator : 'contains',
          value: c.value,
          ...(c.field === 'header' ? { headerName: c.headerName?.trim() ?? '' } : {}),
        }
      })
      const normalizedActions = actions.map(a =>
        ['keep', 'discard', 'mark-read', 'stop'].includes(a.type)
          ? { type: a.type }
          : { type: a.type, target: a.target ?? '' },
      )

      if (editingRule) {
        await apiPatch(`/api/mail/filters/${encodeURIComponent(editingRule.id)}`, {
          name: ruleName.trim(),
          enabled: ruleEnabled,
          matchAll: ruleMatchAll,
          conditions: normalizedConditions,
          actions: normalizedActions,
          ...(editorRevision ? { expectedRevision: editorRevision } : {}),
        })
        pushToast({ title: t('xpanelEmail.emailFilters.filterRuleUpdated'), description: ruleName.trim(), tone: 'ok' })
      } else {
        await apiPost('/api/mail/filters', {
          ...scopePayload,
          name: ruleName.trim(),
          enabled: ruleEnabled,
          matchAll: ruleMatchAll,
          conditions: normalizedConditions,
          actions: normalizedActions,
          ...(editorRevision ? { expectedRevision: editorRevision } : {}),
        })
        pushToast({ title: t('xpanelEmail.emailFilters.filterRuleCreated'), description: ruleName.trim(), tone: 'ok' })
      }
      setEditorOpen(false)
      await loadMailboxesAndFilters()
    } catch (err) {
      setSaveError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setSavePending(false)
    }
  }

  const handleMove = async (index: number, delta: -1 | 1) => {
    const targetIdx = index + delta
    if (targetIdx < 0 || targetIdx >= filters.length || !revision) return
    const nextOrder = [...filters]
    const [moved] = nextOrder.splice(index, 1)
    nextOrder.splice(targetIdx, 0, moved!)
    try {
      await apiPost('/api/mail/filters/reorder', {
        ...scopePayload,
        orderedIds: nextOrder.map(r => r.id),
        expectedRevision: revision,
      })
      pushToast({ title: t('xpanelEmail.emailFilters.filterOrderUpdated'), tone: 'ok' })
      await loadMailboxesAndFilters()
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.emailFilters.couldNotReorderFilters'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    }
  }

  const handleToggleRule = async (rule: FilterRule) => {
    if (!revision) return
    try {
      await apiPatch(`/api/mail/filters/${encodeURIComponent(rule.id)}`, {
        enabled: !rule.enabled,
        expectedRevision: revision,
      })
      pushToast({
        title: !rule.enabled ? t('xpanelEmail.emailFilters.ruleEnabled') : t('xpanelEmail.emailFilters.ruleDisabled'),
        description: rule.name,
        tone: 'ok',
      })
      await loadMailboxesAndFilters()
    } catch (err) {
      pushToast({
        title: t('xpanelEmail.emailFilters.couldNotUpdateRule'),
        description: getErrorDetail(err, t('states.errorDefaultBody')).message,
        tone: 'bad',
      })
    }
  }

  const handleRunTest = async (e: React.FormEvent) => {
    e.preventDefault()
    if (testPending) return
    setTestPending(true)
    setTestError(null)
    setTestResult(null)
    try {
      const res = await apiPost<FilterTraceResult>('/api/mail/filters/test', {
        ...scopePayload,
        message: {
          from: testFrom,
          to: testTo,
          subject: testSubject,
          body: testBody,
        },
      })
      setTestResult(res)
    } catch (err) {
      setTestError(getErrorDetail(err, t('states.errorDefaultBody')).message)
    } finally {
      setTestPending(false)
    }
  }

  const scopeOptions = useMemo(
    () => [
      { value: 'global', label: t('xpanelEmail.emailFilters.accountwideFiltersGlobal') },
      ...mailboxes.map(mb => ({ value: `mailbox:${mb}`, label: mb })),
    ],
    [mailboxes, t],
  )

  const columns = useMemo<DataTableColumn<FilterRule>[]>(() => [
    {
      id: 'priority',
      header: t('xpanelEmail.emailFilters.order'),
      numeric: true,
      sortValue: row => row.priority,
      cell: row => {
        const idx = filters.findIndex(f => f.id === row.id)
        return (
          <div className="inline-flex items-center gap-1 tabular-nums">
            <span className="w-6 font-medium">{formatNumber(row.priority, locale)}</span>
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              aria-label={t('xpanelEmail.emailFilters.moveNameUp', { name: row.name })}
              disabled={idx <= 0}
              onClick={() => { void handleMove(idx, -1) }}
            >
              <ArrowUp className="size-3.5" />
            </Button>
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              aria-label={t('xpanelEmail.emailFilters.moveNameDown', { name: row.name })}
              disabled={idx < 0 || idx >= filters.length - 1}
              onClick={() => { void handleMove(idx, 1) }}
            >
              <ArrowDown className="size-3.5" />
            </Button>
          </div>
        )
      },
    },
    {
      id: 'name',
      header: t('xpanelEmail.emailFilters.filterRule'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">{row.name}</div>
          <div className="text-[12px] text-muted">
            {row.matchAll ? t('xpanelEmail.emailFilters.matchAll') : t('xpanelEmail.emailFilters.matchAny')}
            {' · '}
            {t('xpanelEmail.emailFilters.conditions', { count: formatNumber(row.conditions.length, locale) })}
            <ArrowRight className="mx-1 inline size-3 rtl:-scale-x-100" aria-hidden="true" />
            {row.actions.map(a => (a.target ? `${a.type}: ${a.type === 'fileinto' ? mailFolderLabel(a.target, locale) : a.target}` : a.type)).join(', ')}
          </div>
        </div>
      ),
    },
    {
      id: 'status',
      header: t('common.status'),
      mobileRole: 'metric',
      cell: row => (
        <div className="flex flex-wrap items-center gap-1.5">
          <StatusBadge
            tone={row.enabled ? 'ok' : 'neutral'}
            label={row.enabled ? t('common.enabled') : t('common.disabled')}
          />
          {row.application?.state && <ApplicationBadge state={row.application.state} />}
        </div>
      ),
    },
  ], [t, locale, filters])

  const rowActions: readonly RowAction<FilterRule>[] = [
    {
      id: 'edit',
      action: row => (
        <Button
          variant="secondary"
          size="sm"
          leadingIcon={<Pencil className="size-3.5" />}
          onClick={() => openEditEditor(row)}
        >
          {t('common.edit')}
        </Button>
      ),
    },
    {
      id: 'toggle',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          onClick={() => { void handleToggleRule(row) }}
        >
          {row.enabled ? t('xpanelEmail.emailFilters.disable') : t('xpanelEmail.emailFilters.enable')}
        </Button>
      ),
    },
    {
      id: 'delete',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={t('common.delete')}
          onClick={() => setDeleteTarget(row)}
        >
          <Trash2 className="size-4 text-bad" />
        </Button>
      ),
    },
  ]

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: t('xpanelEmail.emailFilters.createFilter'),
        icon: <Plus className="size-4" />,
        onClick: openNewEditor,
      }}
      secondaryActions={[
        {
          id: 'test',
          label: t('xpanelEmail.emailFilters.testRulesDryRun'),
          icon: <FlaskConical className="size-4" />,
          onSelect: () => {
            setTestResult(null)
            setTestError(null)
            setTestOpen(true)
          },
        },
        {
          id: 'sieve',
          label: t('xpanelEmail.emailFilters.viewCompiledSieve'),
          icon: <Code2 className="size-4" />,
          onSelect: () => setSieveOpen(true),
        },
        {
          id: 'refresh',
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          onSelect: () => {
            void loadMailboxesAndFilters()
          },
        },
      ]}
    >
      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadMailboxesAndFilters}
        />
      ) : (
        <DataTable
          rows={filters}
          columns={columns}
          rowActions={rowActions}
          getRowId={r => r.id}
          getRowLabel={r => r.name}
          searchable
          searchPlaceholder={t('xpanelEmail.emailFilters.searchFilterRules')}
          searchMatcher={(r, q) => r.name.toLowerCase().includes(q)}
          emptyTitle={t('xpanelEmail.emailFilters.noFilterRulesScope')}
          emptyDescription={t('xpanelEmail.emailFilters.createSieveRulesRouteLabel')}
          emptyAction={
            <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openNewEditor}>
              {t('xpanelEmail.emailFilters.createFilter')}
            </Button>
          }
          toolbarExtra={
            <Select
              ariaLabel={t('xpanelEmail.emailFilters.filterScope')}
              value={scopeKey}
              onValueChange={setScopeKey}
              options={scopeOptions}
              className="min-w-[230px]"
            />
          }
        />
      )}

      {/* Create / Edit Filter Drawer */}
      <Drawer
        open={editorOpen}
        onOpenChange={setEditorOpen}
        title={editingRule ? t('xpanelEmail.emailFilters.editFilterRule') : t('xpanelEmail.emailFilters.createFilterRule')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditorOpen(false)} disabled={savePending}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" form="sieve-filter-form" variant="primary" loading={savePending}>
              {t('common.save')}
            </Button>
          </>
        }
      >
        <Form id="sieve-filter-form" className="ds-form" onSubmit={e => { void handleSaveRule(e) }}>
          <Field label={t('xpanelEmail.emailFilters.ruleName')} required>
            {({ id }) => (
              <Input
                id={id}
                value={ruleName}
                onChange={e => setRuleName(e.target.value)}
                placeholder={t('xpanelEmail.emailFilters.eGReceiptsFinance')}
                required
              />
            )}
          </Field>

          <Switch
            checked={ruleEnabled}
            onCheckedChange={setRuleEnabled}
            label={t('xpanelEmail.emailFilters.ruleEnabledLabel')}
          />

          <Field label={t('xpanelEmail.emailFilters.conditionMatching')}>
            {({ id }) => (
              <Select
                id={id}
                value={ruleMatchAll ? 'all' : 'any'}
                onValueChange={v => setRuleMatchAll(v === 'all')}
                options={[
                  { value: 'all', label: t('xpanelEmail.emailFilters.allConditionsMatch') },
                  { value: 'any', label: t('xpanelEmail.emailFilters.anyConditionMatches') },
                ]}
              />
            )}
          </Field>

          <div className="space-y-3 pt-2 border-t border-line">
            <div className="flex items-center justify-between">
              <h3 className="text-[14px] font-semibold text-text">{t('xpanelEmail.emailFilters.conditionsH3')}</h3>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-3.5" />}
                onClick={() => setConditions(prev => [...prev, { field: 'subject', comparator: 'contains', value: '' }])}
              >
                {t('xpanelEmail.emailFilters.addCondition')}
              </Button>
            </div>
            {conditions.map((cond, idx) => (
              <Card key={idx} className="space-y-3">
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                  <Field label={t('xpanelEmail.emailFilters.field')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={cond.field}
                        onValueChange={val => {
                          const nextField = val as ConditionField
                          setConditions(prev =>
                            prev.map((c, i) =>
                              i === idx
                                ? {
                                    field: nextField,
                                    comparator: nextField === 'size' ? 'over' : 'contains',
                                    value: '',
                                    ...(nextField === 'header' ? { headerName: 'X-Custom' } : {}),
                                  }
                                : c,
                            ),
                          )
                        }}
                        options={[
                          { value: 'from', label: t('xpanelEmail.emailFilters.from') },
                          { value: 'to', label: t('xpanelEmail.emailFilters.to') },
                          { value: 'subject', label: t('xpanelEmail.emailFilters.subject') },
                          { value: 'header', label: t('xpanelEmail.emailFilters.header') },
                          { value: 'body', label: t('xpanelEmail.emailFilters.body') },
                          { value: 'size', label: t('xpanelEmail.emailFilters.messageSize') },
                        ]}
                      />
                    )}
                  </Field>

                  <Field label={t('xpanelEmail.emailFilters.operator')}>
                    {({ id }) => (
                      <Select
                        id={id}
                        value={cond.comparator}
                        onValueChange={val =>
                          setConditions(prev =>
                            prev.map((c, i) => (i === idx ? { ...c, comparator: val as ConditionComparator } : c)),
                          )
                        }
                        options={
                          cond.field === 'size'
                            ? [
                                { value: 'over', label: t('xpanelEmail.emailFilters.overBytesKM') },
                                { value: 'under', label: t('xpanelEmail.emailFilters.underBytesKM') },
                              ]
                            : [
                                { value: 'contains', label: t('xpanelEmail.emailFilters.contains') },
                                { value: 'is', label: t('xpanelEmail.emailFilters.equals') },
                                { value: 'matches', label: t('xpanelEmail.emailFilters.matchesWildcard') },
                              ]
                        }
                      />
                    )}
                  </Field>
                </div>

                {cond.field === 'header' && (
                  <Field label={t('xpanelEmail.emailFilters.headerName')} required>
                    {({ id }) => (
                      <Input
                        id={id}
                        technicalLtr
                        value={cond.headerName ?? ''}
                        onChange={e =>
                          setConditions(prev =>
                            prev.map((c, i) => (i === idx ? { ...c, headerName: e.target.value } : c)),
                          )
                        }
                        placeholder="List-Id"
                        required
                      />
                    )}
                  </Field>
                )}

                <Field label={t('xpanelEmail.emailFilters.value')} required>
                  {({ id }) => (
                    <div className="flex items-center gap-2">
                      <Input
                        id={id}
                        technicalLtr={cond.field !== 'subject' && cond.field !== 'body'}
                        value={cond.value}
                        onChange={e =>
                          setConditions(prev =>
                            prev.map((c, i) => (i === idx ? { ...c, value: e.target.value } : c)),
                          )
                        }
                        placeholder={cond.field === 'size' ? '5M' : 'billing@'}
                        className="flex-1"
                        required
                      />
                      {conditions.length > 0 && (
                        <Button
                          variant="ghost"
                          size="sm"
                          iconOnly
                          aria-label={t('xpanelEmail.emailFilters.removeCondition')}
                          onClick={() => setConditions(prev => prev.filter((_, i) => i !== idx))}
                        >
                          <Trash2 className="size-4 text-bad" />
                        </Button>
                      )}
                    </div>
                  )}
                </Field>
              </Card>
            ))}
          </div>

          <div className="space-y-3 pt-2 border-t border-line">
            <div className="flex items-center justify-between">
              <h3 className="text-[14px] font-semibold text-text">{t('xpanelEmail.emailFilters.actions')}</h3>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-3.5" />}
                onClick={() => setActions(prev => [...prev, { type: 'stop' }])}
              >
                {t('xpanelEmail.emailFilters.addAction')}
              </Button>
            </div>
            {actions.map((act, idx) => {
              const needsTarget = ['fileinto', 'redirect', 'reject'].includes(act.type)
              return (
                <Card key={idx} className="space-y-3">
                  <div className="flex items-end gap-2">
                    <Field label={t('xpanelEmail.emailFilters.actionType')} className="flex-1">
                      {({ id }) => (
                        <Select
                          id={id}
                          value={act.type}
                          onValueChange={val => {
                            const nextType = val as ActionType
                            setActions(prev =>
                              prev.map((a, i) =>
                                i === idx
                                  ? {
                                      type: nextType,
                                      ...(['fileinto', 'redirect', 'reject'].includes(nextType) ? { target: '' } : {}),
                                    }
                                  : a,
                              ),
                            )
                          }}
                          options={[
                            { value: 'fileinto', label: t('xpanelEmail.emailFilters.deliverFolderFileinto') },
                            { value: 'redirect', label: t('xpanelEmail.emailFilters.redirectAddress') },
                            { value: 'mark-read', label: t('xpanelEmail.emailFilters.markRead') },
                            { value: 'keep', label: t('xpanelEmail.emailFilters.keepInbox') },
                            { value: 'discard', label: t('xpanelEmail.emailFilters.discardMessage') },
                            { value: 'reject', label: t('xpanelEmail.emailFilters.rejectMessage') },
                            { value: 'stop', label: t('xpanelEmail.emailFilters.stopProcessingRules') },
                          ]}
                        />
                      )}
                    </Field>
                    {actions.length > 1 && (
                      <Button
                        variant="ghost"
                        size="sm"
                        iconOnly
                        aria-label={t('xpanelEmail.emailFilters.removeAction')}
                        onClick={() => setActions(prev => prev.filter((_, i) => i !== idx))}
                      >
                        <Trash2 className="size-4 text-bad" />
                      </Button>
                    )}
                  </div>
                  {needsTarget && (
                    <Field
                      label={
                        act.type === 'fileinto'
                          ? t('xpanelEmail.emailFilters.folderName')
                          : act.type === 'redirect'
                            ? t('xpanelEmail.emailFilters.targetEmailAddress')
                            : t('xpanelEmail.emailFilters.rejectionReason')
                      }
                      required
                    >
                      {({ id }) => (
                        <Input
                          id={id}
                          technicalLtr={act.type !== 'reject'}
                          value={act.target ?? ''}
                          onChange={e =>
                            setActions(prev =>
                              prev.map((a, i) => (i === idx ? { ...a, target: e.target.value } : a)),
                            )
                          }
                          placeholder={
                            act.type === 'fileinto'
                              ? 'Finance.Invoices'
                              : act.type === 'redirect'
                                ? 'archive@example.com'
                                : 'Rejected by mail filter'
                          }
                          required
                        />
                      )}
                    </Field>
                  )}
                </Card>
              )
            })}
          </div>
          {saveError && <ErrorState message={saveError} />}
        </Form>
      </Drawer>

      {/* Dry-run Test Drawer */}
      <Drawer
        open={testOpen}
        onOpenChange={setTestOpen}
        title={t('xpanelEmail.emailFilters.testFilterRulesDryRun')}
        description={t('xpanelEmail.emailFilters.simulateDeliveryThroughSavedSieve')}
      >
        <Form className="ds-form" onSubmit={e => { void handleRunTest(e) }}>
          <Field label={t('xpanelEmail.emailFilters.from')}>
            {({ id }) => <Input id={id} technicalLtr value={testFrom} onChange={e => setTestFrom(e.target.value)} />}
          </Field>
          <Field label={t('xpanelEmail.emailFilters.to')}>
            {({ id }) => <Input id={id} technicalLtr value={testTo} onChange={e => setTestTo(e.target.value)} />}
          </Field>
          <Field label={t('xpanelEmail.emailFilters.subject')}>
            {({ id }) => <Input id={id} value={testSubject} onChange={e => setTestSubject(e.target.value)} />}
          </Field>
          <Field label={t('xpanelEmail.emailFilters.bodyLabel')}>
            {({ id }) => (
              <textarea
                id={id}
                rows={4}
                className="ds-input"
                value={testBody}
                onChange={e => setTestBody(e.target.value)}
              />
            )}
          </Field>
          <Button type="submit" variant="primary" leadingIcon={<FlaskConical className="size-4" />} loading={testPending}>
            {t('xpanelEmail.emailFilters.runFilterTrace')}
          </Button>
          {testError && <ErrorState failedAction={t('xpanelEmail.emailFilters.runFilterTrace')} message={testError} />}
          {testResult && (
            <Card className="space-y-3">
              <CardHeader
                title={t('xpanelEmail.emailFilters.traceOutcome')}
                subtitle={
                  testResult.outcome.discarded
                    ? t('xpanelEmail.emailFilters.messageDiscarded')
                    : testResult.outcome.rejected !== null
                      ? t('xpanelEmail.emailFilters.messageRejected')
                      : testResult.outcome.folders.length > 0
                        ? `${t('xpanelEmail.emailFilters.deliveredFolders')} ${testResult.outcome.folders.map(folder => mailFolderLabel(folder, locale)).join(t('common.listSeparator'))}`
                        : t('xpanelEmail.emailFilters.deliveredInbox')
                }
              />
              <CardBody className="space-y-2">
                {testResult.rules.map((step, i) => (
                  <div key={i} className="flex items-center justify-between gap-2 rounded-control border border-line px-3 py-2 text-[13px]">
                    <span className="font-medium text-text">{step.hidden ? t('xpanelEmail.emailFilters.accountwideRule') : step.name}</span>
                    <StatusBadge
                      tone={step.matched ? 'ok' : 'neutral'}
                      label={step.matched ? t('xpanelEmail.emailFilters.matched') : t('xpanelEmail.emailFilters.skipped')}
                    />
                  </div>
                ))}
              </CardBody>
            </Card>
          )}
        </Form>
      </Drawer>

      {/* Compiled Sieve Drawer */}
      <Drawer
        open={sieveOpen}
        onOpenChange={setSieveOpen}
        title={t('xpanelEmail.emailFilters.compiledSieveScript')}
        description={`${t('xpanelEmail.emailFilters.compilationStatus')} ${compilationStatus}`}
      >
        {compiledSieve
          ? <CodeBlock title={t('xpanelEmail.emailFilters.mailFilters')} language="Sieve" code={compiledSieve} />
          : <p>{t('xpanelEmail.emailFilters.noActiveRulesScope')}</p>}
      </Drawer>

      {/* Delete Rule Confirm */}
      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('xpanelEmail.emailFilters.deleteFilterRule')}
        description={t('xpanelEmail.emailFilters.newMailNoLongerSorted')}
        targetLabel={deleteTarget?.name ?? ''}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget || !revision) return
          await apiDelete(`/api/mail/filters/${encodeURIComponent(deleteTarget.id)}`, {
            expectedRevision: revision,
          })
          pushToast({ title: t('xpanelEmail.emailFilters.filterRuleDeleted'), description: deleteTarget.name, tone: 'ok' })
          await loadMailboxesAndFilters()
        }}
      />
    </EmailPageShell>
  )
}
