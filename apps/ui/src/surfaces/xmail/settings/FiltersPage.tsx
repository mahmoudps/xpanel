import { ArrowDown, ArrowUp, Code2, FlaskConical, Pencil, Plus, Trash2 } from 'lucide-react'
import { useCallback, useMemo, useState, type FormEvent } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Form } from '../../../components/Form.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { CodeBlock } from '../../../components/CodeBlock.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiDelete, apiGet, apiPatch, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import { formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import {
  formatApiError,
  RoutingBadge,
  SettingsLoadError,
  SettingsTableLoading,
  useXmailPageMeta,
  type MailRoutingRecordState,
  type WorkspacePageProps,
} from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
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

interface FilterRuleItem {
  readonly id: string
  readonly name: string | null
  readonly priority: number | null
  readonly enabled: boolean | null
  readonly matchAll: boolean | null
  readonly conditions: readonly FilterCondition[]
  readonly actions: readonly FilterAction[]
  readonly compiledSieve: string | null
  readonly validation?: { readonly status: 'valid' | 'invalid'; readonly reasonCode?: string }
  readonly application?: MailRoutingRecordState
}

interface FiltersResponse {
  readonly filters: readonly FilterRuleItem[]
  readonly revision: string | null
  readonly compilation: { readonly status: 'ready' | 'blocked' | 'selection_required'; readonly reason?: string }
  readonly compiledSieve: string | null
}

interface DryRunRuleResult {
  readonly id: string | null
  readonly name: string | null
  readonly scope: string
  readonly hidden: boolean
  readonly matched: boolean
  readonly stopped: boolean
  readonly actions: readonly { readonly type: string; readonly target?: string | null }[]
}

interface DryRunResponse {
  readonly rules: readonly DryRunRuleResult[]
  readonly notRun: number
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

interface EditableCondition {
  field: ConditionField
  headerName: string
  comparator: ConditionComparator
  value: string
}

interface EditableAction {
  type: ActionType
  target: string
}

const STRING_COMPARATORS: readonly ConditionComparator[] = ['contains', 'is', 'matches']
const COMPARATOR_LABELS: Record<ConditionComparator, (locale: LocaleCode) => string> = {
  contains: (locale) => translate(locale, 'xmailSettings.filters.contains'),
  is: (locale) => translate(locale, 'xmailSettings.filters.is'),
  matches: (locale) => translate(locale, 'xmailSettings.filters.matchesWildcard'),
  over: (locale) => translate(locale, 'xmailSettings.filters.over'),
  under: (locale) => translate(locale, 'xmailSettings.filters.under'),
}
const SIZE_COMPARATORS: readonly ConditionComparator[] = ['over', 'under']
const TARGETED_ACTIONS: readonly ActionType[] = ['fileinto', 'redirect', 'reject']

const DEFAULT_CONDITION: EditableCondition = {
  field: 'from',
  headerName: '',
  comparator: 'contains',
  value: '',
}

const DEFAULT_ACTION: EditableAction = {
  type: 'fileinto',
  target: 'INBOX',
}

export function FiltersPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)
  const { pushToast } = useToast()

  const { data, loading, error, reload: loadFilters } = useLiveResource((signal) =>
    apiGet<FiltersResponse>('/api/webmail/filters', { signal }),
  )
  const loadError = error ? formatApiError(error, locale) : null
  const [mutating, setMutating] = useState(false)

  // Editor dialog state
  const [editorOpen, setEditorOpen] = useState(false)
  const [editingRule, setEditingRule] = useState<FilterRuleItem | null>(null)
  // The revision the open editor's fields were copied from, so a concurrent change is refused.
  const [editorRevision, setEditorRevision] = useState<string | null>(null)
  const [ruleName, setRuleName] = useState('')
  const [ruleEnabled, setRuleEnabled] = useState(true)
  const [matchAll, setMatchAll] = useState(true)
  const [conditions, setConditions] = useState<EditableCondition[]>([{ ...DEFAULT_CONDITION }])
  const [actions, setActions] = useState<EditableAction[]>([{ ...DEFAULT_ACTION }])
  const [formError, setFormError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)

  // Delete dialog state
  const [deleteTarget, setDeleteTarget] = useState<FilterRuleItem | null>(null)

  // Compiled Sieve preview dialog
  const [sieveOpen, setSieveOpen] = useState(false)

  // Dry-run test dialog
  const [testOpen, setTestOpen] = useState(false)
  const [testFrom, setTestFrom] = useState('')
  const [testTo, setTestTo] = useState('')
  const [testSubject, setTestSubject] = useState('')
  const [testBody, setTestBody] = useState('')
  const [testSize, setTestSize] = useState('')
  const [testing, setTesting] = useState(false)
  const [testError, setTestError] = useState<string | null>(null)
  const [testResult, setTestResult] = useState<DryRunResponse | null>(null)

  const filters = useMemo(() => {
    const list = data?.filters ?? []
    return [...list].sort((a, b) => (a.priority ?? Number.MAX_SAFE_INTEGER) - (b.priority ?? Number.MAX_SAFE_INTEGER))
  }, [data])

  const openCreate = () => {
    setEditingRule(null)
    setEditorRevision(data?.revision ?? null)
    setRuleName('')
    setRuleEnabled(true)
    setMatchAll(true)
    setConditions([{ ...DEFAULT_CONDITION }])
    setActions([{ ...DEFAULT_ACTION }])
    setFormError(null)
    setEditorOpen(true)
  }

  const openEdit = (rule: FilterRuleItem) => {
    setEditingRule(rule)
    setEditorRevision(data?.revision ?? null)
    setRuleName(rule.name ?? '')
    setRuleEnabled(rule.enabled ?? true)
    setMatchAll(rule.matchAll ?? true)
    setConditions(
      rule.conditions.length > 0
        ? rule.conditions.map(c => ({
            field: c.field,
            headerName: c.headerName ?? '',
            comparator: c.comparator,
            value: c.value,
          }))
        : [{ ...DEFAULT_CONDITION }],
    )
    setActions(
      rule.actions.length > 0
        ? rule.actions.map(a => ({
            type: a.type,
            target: a.target ?? '',
          }))
        : [{ ...DEFAULT_ACTION }],
    )
    setFormError(null)
    setEditorOpen(true)
  }

  const handleSaveRule = async (e: FormEvent) => {
    e.preventDefault()
    if (mutating) return
    const trimmedName = ruleName.trim()
    if (!trimmedName) {
      setFormError({ message: translate(locale, 'xmailSettings.filters.filterNameRequired'), unknownOutcome: false })
      return
    }
    if (actions.length === 0) {
      setFormError({ message: translate(locale, 'xmailSettings.filters.leastOneActionRequired'), unknownOutcome: false })
      return
    }
    for (const cond of conditions) {
      if (cond.field === 'header' && !cond.headerName.trim()) {
        setFormError({ message: translate(locale, 'xmailSettings.filters.headerNameRequiredHeaderConditions'), unknownOutcome: false })
        return
      }
      if (!cond.value.trim()) {
        setFormError({ message: translate(locale, 'xmailSettings.filters.everyConditionRequiresComparisonValue'), unknownOutcome: false })
        return
      }
    }
    for (const act of actions) {
      if (TARGETED_ACTIONS.includes(act.type) && !act.target.trim()) {
        setFormError({ message: translate(locale, 'xmailSettings.filters.selectedActionRequiresTargetValue'), unknownOutcome: false })
        return
      }
    }

    const payloadConditions = conditions.map(c => ({
      field: c.field,
      ...(c.field === 'header' ? { headerName: c.headerName.trim() } : {}),
      comparator: c.comparator,
      value: c.value.trim(),
    }))
    const payloadActions = actions.map(a => ({
      type: a.type,
      ...(TARGETED_ACTIONS.includes(a.type) ? { target: a.target.trim() } : {}),
    }))

    setMutating(true)
    setFormError(null)
    try {
      if (editingRule) {
        await apiPatch<FiltersResponse>(`/api/webmail/filters/${encodeURIComponent(editingRule.id)}`, {
          name: trimmedName,
          enabled: ruleEnabled,
          matchAll,
          conditions: payloadConditions,
          actions: payloadActions,
          expectedRevision: editorRevision ?? undefined,
        })
        pushToast({ title: translate(locale, 'xmailSettings.filters.filterUpdated'), tone: 'ok' })
      } else {
        await apiPost<FiltersResponse>('/api/webmail/filters', {
          name: trimmedName,
          enabled: ruleEnabled,
          matchAll,
          conditions: payloadConditions,
          actions: payloadActions,
          ...(editorRevision ? { expectedRevision: editorRevision } : {}),
        })
        pushToast({ title: translate(locale, 'xmailSettings.filters.filterCreated'), tone: 'ok' })
      }
      await loadFilters()
      setEditorOpen(false)
    } catch (err) {
      setFormError(formatApiError(err, locale))
    } finally {
      setMutating(false)
    }
  }

  const handleToggleEnabled = useCallback(async (rule: FilterRuleItem, nextEnabled: boolean) => {
    if (mutating || !data?.revision) return
    setMutating(true)
    try {
      await apiPatch<FiltersResponse>(`/api/webmail/filters/${encodeURIComponent(rule.id)}`, {
        enabled: nextEnabled,
        expectedRevision: data.revision,
      })
      await loadFilters()
      pushToast({
        title: nextEnabled
          ? translate(locale, 'xmailSettings.filters.filterEnabled')
          : translate(locale, 'xmailSettings.filters.filterDisabled'),
        tone: 'ok',
      })
    } catch (err) {
      const parsed = formatApiError(err, locale)
      pushToast({ title: parsed.message, tone: 'bad' })
    } finally {
      setMutating(false)
    }
  }, [mutating, data?.revision, locale, pushToast, loadFilters])

  const handleMove = useCallback(async (index: number, delta: -1 | 1) => {
    if (mutating || !data?.revision) return
    const targetIndex = index + delta
    if (targetIndex < 0 || targetIndex >= filters.length) return
    const reordered = [...filters]
    const current = reordered[index]
    const swapWith = reordered[targetIndex]
    if (!current || !swapWith) return
    reordered[index] = swapWith
    reordered[targetIndex] = current
    setMutating(true)
    try {
      await apiPost<FiltersResponse>('/api/webmail/filters/reorder', {
        orderedIds: reordered.map(r => r.id),
        expectedRevision: data.revision,
      })
      await loadFilters()
      pushToast({ title: translate(locale, 'xmailSettings.filters.filterOrderUpdated'), tone: 'ok' })
    } catch (err) {
      const parsed = formatApiError(err, locale)
      pushToast({ title: parsed.message, tone: 'bad' })
    } finally {
      setMutating(false)
    }
  }, [mutating, data?.revision, filters, locale, pushToast, loadFilters])

  const handleDelete = async (rule: FilterRuleItem) => {
    if (!data?.revision) return
    await apiDelete<FiltersResponse>(`/api/webmail/filters/${encodeURIComponent(rule.id)}`, {
      expectedRevision: data.revision,
    })
    await loadFilters()
    pushToast({ title: translate(locale, 'xmailSettings.filters.filterDeleted'), tone: 'ok' })
  }

  const handleRunTest = async (e: FormEvent) => {
    e.preventDefault()
    if (testing) return
    setTesting(true)
    setTestError(null)
    try {
      const trimmedSize = testSize.trim()
      const parsedSize = trimmedSize ? Number(trimmedSize) : undefined
      if (trimmedSize && (!Number.isSafeInteger(parsedSize) || (parsedSize ?? -1) < 0)) {
        setTestError(translate(locale, 'xmailSettings.filters.messageSizeMustWholeNumber'))
        setTesting(false)
        return
      }
      const res = await apiPost<DryRunResponse>('/api/webmail/filters/test', {
        message: {
          from: testFrom,
          to: testTo,
          subject: testSubject,
          body: testBody,
          ...(parsedSize !== undefined ? { size: parsedSize } : {}),
        },
      })
      setTestResult(res)
    } catch (err) {
      setTestError(formatApiError(err, locale).message)
    } finally {
      setTesting(false)
    }
  }

  const formatConditionSummary = useCallback((cond: FilterCondition): string => {
    const fieldName = cond.field === 'header' && cond.headerName ? cond.headerName : cond.field
    return `${fieldName} ${cond.comparator} "${cond.value}"`
  }, [])

  const formatActionSummary = useCallback((act: FilterAction): string => {
    if (act.target) return `${act.type}: ${act.type === 'fileinto' ? mailFolderLabel(act.target, locale) : act.target}`
    return act.type
  }, [locale])

  const columns = useMemo<DataTableColumn<FilterRuleItem>[]>(() => [
    {
      id: 'priority',
      header: translate(locale, 'xmailSettings.filters.order'),
      numeric: true,
      mobileRole: 'metric',
      sortValue: row => row.priority ?? 9999,
      cell: (row) => {
        const idx = filters.findIndex(item => item.id === row.id)
        return (
          <div className="inline-flex items-center gap-1">
            <span className="tabular-nums font-medium text-text-2 w-6 text-start">
              {row.priority !== null ? formatNumber(row.priority, locale) : '—'}
            </span>
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              disabled={mutating || idx <= 0}
              aria-label={translate(locale, 'xmailSettings.filters.moveUp')}
              onClick={() => {
                void handleMove(idx, -1)
              }}
            >
              <ArrowUp className="size-3.5" aria-hidden="true" />
            </Button>
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              disabled={mutating || idx < 0 || idx >= filters.length - 1}
              aria-label={translate(locale, 'xmailSettings.filters.moveDown')}
              onClick={() => {
                void handleMove(idx, 1)
              }}
            >
              <ArrowDown className="size-3.5" aria-hidden="true" />
            </Button>
          </div>
        )
      },
    },
    {
      id: 'name',
      header: translate(locale, 'xmailSettings.filters.rule'),
      mobileRole: 'primary',
      sortValue: row => row.name ?? '',
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">{row.name ?? translate(locale, 'xmailSettings.filters.unnamedRule')}</div>
          <div className="text-[12px] leading-[18px] text-muted">
            {row.matchAll === false
              ? translate(locale, 'xmailSettings.filters.matchAnyCondition')
              : translate(locale, 'xmailSettings.filters.matchAllConditions')}
          </div>
        </div>
      ),
    },
    {
      id: 'conditions',
      header: translate(locale, 'xmailSettings.filters.conditionsActions'),
      mobileRole: 'secondary',
      cell: row => (
        <div className="space-y-1 text-[13px] leading-[20px]">
          <div className="flex flex-wrap gap-x-2 text-text-2">
            {row.conditions.length > 0
              ? row.conditions.map(c => (
                  <Bdi key={`${c.field}-${c.comparator}-${c.value}`} className="font-mono text-[12px]">
                    {toAsciiDigits(formatConditionSummary(c))}
                  </Bdi>
                ))
              : translate(locale, 'xmailSettings.filters.alwaysMatches')}
          </div>
          <div className="flex flex-wrap gap-x-2 text-muted">
            {row.actions.map((a, idx) => (
              <Bdi key={`${a.type}-${idx}`} className="font-mono text-[12px]">
                {toAsciiDigits(formatActionSummary(a))}
              </Bdi>
            ))}
          </div>
        </div>
      ),
    },
    {
      id: 'status',
      header: t('common.status'),
      cell: row => (
        <div className="flex flex-wrap items-center gap-2">
          <Switch
            label={translate(locale, 'xmailSettings.filters.active')}
            checked={Boolean(row.enabled)}
            disabled={mutating || row.validation?.status === 'invalid'}
            onCheckedChange={(checked) => {
              void handleToggleEnabled(row, checked)
            }}
          />
          {row.validation?.status === 'invalid' ? (
            <StatusBadge tone="bad" label={translate(locale, 'xmailSettings.filters.invalidRule')} />
          ) : (
            <RoutingBadge state={row.application?.state} locale={locale} />
          )}
        </div>
      ),
    },
  ], [locale, filters, mutating, handleMove, formatConditionSummary, formatActionSummary, t, handleToggleEnabled])

  const rowActions = useMemo<readonly RowAction<FilterRuleItem>[]>(() => [
    {
      id: 'edit',
      action: row => (
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label={`${t('common.edit')} ${row.name ?? ''}`.trim()}
          onClick={() => openEdit(row)}
        >
          <Pencil className="size-4" aria-hidden="true" />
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
          aria-label={`${t('common.delete')} ${row.name ?? ''}`.trim()}
          onClick={() => setDeleteTarget(row)}
        >
          <Trash2 className="size-4 text-bad" aria-hidden="true" />
        </Button>
      ),
    },
  ], [t])

  const compilationBadge = data ? (
    <StatusBadge
      tone={data.compilation.status === 'ready' ? 'ok' : 'warn'}
      label={
        data.compilation.status === 'ready'
          ? translate(locale, 'xmailSettings.filters.sieveReady')
          : translate(locale, 'xmailSettings.common.reviewRequired')
      }
    />
  ) : undefined

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={compilationBadge}
        primaryAction={{
          label: translate(locale, 'xmailSettings.filters.createFilter'),
          icon: <Plus className="size-4" />,
          onClick: openCreate,
          disabled: loading || Boolean(loadError),
        }}
        secondaryActions={[
          {
            id: 'test-filters',
            label: translate(locale, 'xmailSettings.filters.testFilterRules'),
            icon: <FlaskConical className="size-4" />,
            disabled: loading || Boolean(loadError),
            onSelect: () => {
              setTestResult(null)
              setTestError(null)
              setTestOpen(true)
            },
          },
          {
            id: 'view-sieve',
            label: translate(locale, 'xmailSettings.common.viewCompiledSieve'),
            icon: <Code2 className="size-4" />,
            disabled: !data?.compiledSieve,
            onSelect: () => setSieveOpen(true),
          },
        ]}
      />

      {loading ? (
        <SettingsTableLoading rows={4} columns={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadFilters() }} />
      ) : (
        <DataTable
          rows={filters}
          columns={columns}
          rowActions={rowActions}
          getRowId={row => row.id}
          getRowLabel={row => row.name ?? row.id}
          searchable
          searchMatcher={(row, q) =>
            (row.name ?? '').toLowerCase().includes(q)
            || row.conditions.some(c => c.value.toLowerCase().includes(q) || c.field.toLowerCase().includes(q))
            || row.actions.some(a => formatActionSummary(a).toLowerCase().includes(q))
          }
          emptyTitle={translate(locale, 'xmailSettings.filters.noEmailFiltersYet')}
          emptyDescription={translate(locale, 'xmailSettings.filters.createSieveRulesSortIncoming')}
          emptyAction={
            <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openCreate}>
              {translate(locale, 'xmailSettings.filters.createFilter')}
            </Button>
          }
        />
      )}

      <Dialog
        open={editorOpen}
        onOpenChange={(next) => {
          if (!mutating) setEditorOpen(next)
        }}
        title={
          editingRule
            ? translate(locale, 'xmailSettings.filters.editEmailFilter')
            : translate(locale, 'xmailSettings.filters.createEmailFilter')
        }
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditorOpen(false)} disabled={mutating}>
              {t('common.cancel')}
            </Button>
            <Button
              type="submit"
              form="xmail-filter-form"
              variant="primary"
              loading={mutating}
              disabled={mutating}
            >
              {mutating ? t('common.saving') : t('common.save')}
            </Button>
          </>
        }
      >
        <Form id="xmail-filter-form" className="ds-form" onSubmit={(e) => { void handleSaveRule(e) }}>
          {formError && <ErrorState message={formError.message} unknownOutcome={formError.unknownOutcome} />}

          <Field label={translate(locale, 'xmailSettings.filters.filterName')} required>
            {({ id, invalid }) => (
              <Input
                id={id}
                value={ruleName}
                onChange={e => setRuleName(e.target.value)}
                aria-invalid={invalid || undefined}
                placeholder={translate(locale, 'xmailSettings.filters.invoicesBilling')}
                disabled={mutating}
              />
            )}
          </Field>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <Field label={translate(locale, 'xmailSettings.filters.conditionMatching')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={matchAll ? 'all' : 'any'}
                  onValueChange={val => setMatchAll(val === 'all')}
                  disabled={mutating}
                  options={[
                    { value: 'all', label: translate(locale, 'xmailSettings.filters.matchAllConditionsLabel') },
                    { value: 'any', label: translate(locale, 'xmailSettings.filters.matchAnyConditionLabel') },
                  ]}
                />
              )}
            </Field>
            <div className="flex items-end pb-1">
              <Switch
                label={translate(locale, 'xmailSettings.filters.enableRule')}
                checked={ruleEnabled}
                onCheckedChange={setRuleEnabled}
                disabled={mutating}
              />
            </div>
          </div>

          <div className="space-y-3 pt-2 border-t border-line">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[14px] leading-[22px] font-semibold text-text">
                {translate(locale, 'xmailSettings.filters.conditions')}
              </span>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-3.5" />}
                onClick={() => setConditions(prev => [...prev, { ...DEFAULT_CONDITION }])}
                disabled={mutating || conditions.length >= 50}
              >
                {translate(locale, 'xmailSettings.filters.addCondition')}
              </Button>
            </div>

            {conditions.map((cond, idx) => {
              const compOptions = (cond.field === 'size' ? SIZE_COMPARATORS : STRING_COMPARATORS).map(c => ({
                value: c,
                label: COMPARATOR_LABELS[c](locale),
              }))
              return (
                <div key={idx} className="rounded-card border border-line bg-subtle p-3 space-y-3">
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                    <Field label={translate(locale, 'xmailSettings.filters.field')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={cond.field}
                          onValueChange={(nextField) => {
                            const typedField = nextField as ConditionField
                            setConditions(prev =>
                              prev.map((item, i) => {
                                if (i !== idx) return item
                                const nextComp: ConditionComparator =
                                  typedField === 'size'
                                    ? SIZE_COMPARATORS.includes(item.comparator) ? item.comparator : 'over'
                                    : STRING_COMPARATORS.includes(item.comparator) ? item.comparator : 'contains'
                                return { ...item, field: typedField, comparator: nextComp }
                              }),
                            )
                          }}
                          options={[
                            { value: 'from', label: translate(locale, 'xmailSettings.filters.from') },
                            { value: 'to', label: translate(locale, 'xmailSettings.filters.to') },
                            { value: 'subject', label: translate(locale, 'xmailSettings.filters.subject') },
                            { value: 'body', label: translate(locale, 'xmailSettings.filters.body') },
                            { value: 'header', label: translate(locale, 'xmailSettings.filters.header') },
                            { value: 'size', label: translate(locale, 'xmailSettings.common.size') },
                          ]}
                        />
                      )}
                    </Field>

                    <Field label={translate(locale, 'xmailSettings.filters.comparator')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={cond.comparator}
                          onValueChange={(nextComp) => {
                            setConditions(prev =>
                              prev.map((item, i) => (i === idx ? { ...item, comparator: nextComp as ConditionComparator } : item)),
                            )
                          }}
                          options={compOptions}
                        />
                      )}
                    </Field>
                  </div>

                  {cond.field === 'header' && (
                    <Field label={translate(locale, 'xmailSettings.filters.headerName')} required>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={cond.headerName}
                          onChange={e =>
                            setConditions(prev => prev.map((item, i) => (i === idx ? { ...item, headerName: e.target.value } : item)))
                          }
                          placeholder="X-Spam-Flag"
                          technicalLtr
                        />
                      )}
                    </Field>
                  )}

                  <div className="flex items-end gap-2">
                    <div className="flex-1">
                      <Field
                        label={
                          cond.field === 'size'
                            ? translate(locale, 'xmailSettings.filters.sizeEG10m512k')
                            : translate(locale, 'xmailSettings.filters.value')
                        }
                        required
                      >
                        {({ id }) => (
                          <Input
                            id={id}
                            value={cond.value}
                            onChange={e =>
                              setConditions(prev => prev.map((item, i) => (i === idx ? { ...item, value: e.target.value } : item)))
                            }
                            technicalLtr={cond.field === 'size' || cond.field === 'from' || cond.field === 'to'}
                          />
                        )}
                      </Field>
                    </div>
                    {conditions.length > 0 && (
                      <Button
                        variant="ghost"
                        size="sm"
                        iconOnly
                        aria-label={t('common.delete')}
                        onClick={() => setConditions(prev => prev.filter((_, i) => i !== idx))}
                      >
                        <Trash2 className="size-4 text-bad" aria-hidden="true" />
                      </Button>
                    )}
                  </div>
                </div>
              )
            })}
          </div>

          <div className="space-y-3 pt-2 border-t border-line">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[14px] leading-[22px] font-semibold text-text">
                {translate(locale, 'xmailSettings.filters.actions')}
              </span>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-3.5" />}
                onClick={() => setActions(prev => [...prev, { type: 'stop', target: '' }])}
                disabled={mutating || actions.length >= 10}
              >
                {translate(locale, 'xmailSettings.filters.addAction')}
              </Button>
            </div>

            {actions.map((act, idx) => (
              <div key={idx} className="rounded-card border border-line bg-subtle p-3 space-y-3">
                <div className="flex items-end gap-2">
                  <div className="flex-1">
                    <Field label={translate(locale, 'xmailSettings.filters.actionType')}>
                      {({ id }) => (
                        <Select
                          id={id}
                          value={act.type}
                          onValueChange={(nextType) => {
                            setActions(prev =>
                              prev.map((item, i) =>
                                i === idx
                                  ? { ...item, type: nextType as ActionType, target: TARGETED_ACTIONS.includes(nextType as ActionType) ? item.target : '' }
                                  : item,
                              ),
                            )
                          }}
                          options={[
                            { value: 'fileinto', label: translate(locale, 'xmailSettings.filters.fileFolder') },
                            { value: 'redirect', label: translate(locale, 'xmailSettings.filters.redirectEmail') },
                            { value: 'mark-read', label: translate(locale, 'xmailSettings.filters.markRead') },
                            { value: 'keep', label: translate(locale, 'xmailSettings.filters.keepInbox') },
                            { value: 'discard', label: translate(locale, 'xmailSettings.filters.discardSilently') },
                            { value: 'reject', label: translate(locale, 'xmailSettings.filters.rejectMessage') },
                            { value: 'stop', label: translate(locale, 'xmailSettings.filters.stopProcessingRules') },
                          ]}
                        />
                      )}
                    </Field>
                  </div>
                  {actions.length > 1 && (
                    <Button
                      variant="ghost"
                      size="sm"
                      iconOnly
                      aria-label={t('common.delete')}
                      onClick={() => setActions(prev => prev.filter((_, i) => i !== idx))}
                    >
                      <Trash2 className="size-4 text-bad" aria-hidden="true" />
                    </Button>
                  )}
                </div>

                {TARGETED_ACTIONS.includes(act.type) && (
                  <Field
                    label={
                      act.type === 'fileinto'
                        ? translate(locale, 'xmailSettings.filters.targetFolder')
                        : act.type === 'redirect'
                          ? translate(locale, 'xmailSettings.filters.redirectAddress')
                          : translate(locale, 'xmailSettings.filters.rejectionReason')
                    }
                    required
                  >
                    {({ id }) => (
                      <Input
                        id={id}
                        value={act.target}
                        onChange={e =>
                          setActions(prev => prev.map((item, i) => (i === idx ? { ...item, target: e.target.value } : item)))
                        }
                        technicalLtr={act.type !== 'reject'}
                        placeholder={act.type === 'redirect' ? 'archive@example.com' : act.type === 'fileinto' ? 'Archive' : undefined}
                      />
                    )}
                  </Field>
                )}
              </div>
            ))}
          </div>
        </Form>
      </Dialog>

      <ConfirmDialog
        reversible={false}
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={translate(locale, 'xmailSettings.filters.deleteEmailFilter')}
        description={translate(locale, 'xmailSettings.filters.filterNoLongerActsNew')}
        targetLabel={deleteTarget?.name ?? deleteTarget?.id ?? ''}
        confirmLabel={t('common.delete')}
        destructive
        onConfirm={async () => {
          if (deleteTarget) await handleDelete(deleteTarget)
        }}
      />

      <Dialog
        open={sieveOpen}
        onOpenChange={setSieveOpen}
        title={translate(locale, 'xmailSettings.filters.compiledSieveScript')}
        footer={
          <Button variant="secondary" onClick={() => setSieveOpen(false)}>
            {t('common.close')}
          </Button>
        }
      >
        <CodeBlock title={translate(locale, 'xmailSettings.filters.mailFilters')} language="Sieve" code={data?.compiledSieve ?? ''} />
      </Dialog>

      <Dialog
        open={testOpen}
        onOpenChange={setTestOpen}
        title={translate(locale, 'xmailSettings.filters.testFilterRulesTitle')}
        description={translate(locale, 'xmailSettings.filters.runDryrunTraceAgainstSample')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setTestOpen(false)} disabled={testing}>
              {t('common.close')}
            </Button>
            <Button type="submit" form="xmail-filter-test-form" variant="primary" loading={testing} disabled={testing}>
              {translate(locale, 'xmailSettings.filters.runTrace')}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          <Form id="xmail-filter-test-form" className="ds-form" onSubmit={(e) => { void handleRunTest(e) }}>
            {testError && <ErrorState message={testError} />}
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xmailSettings.filters.fromLabel')}>
                {({ id }) => <Input id={id} value={testFrom} onChange={e => setTestFrom(e.target.value)} technicalLtr placeholder="sender@example.com" />}
              </Field>
              <Field label={translate(locale, 'xmailSettings.filters.toLabel')}>
                {({ id }) => <Input id={id} value={testTo} onChange={e => setTestTo(e.target.value)} technicalLtr placeholder="user@example.com" />}
              </Field>
            </div>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
              <Field label={translate(locale, 'xmailSettings.filters.subject')}>
                {({ id }) => <Input id={id} value={testSubject} onChange={e => setTestSubject(e.target.value)} />}
              </Field>
              <Field label={translate(locale, 'xmailSettings.filters.sizeBytes')}>
                {({ id }) => <Input id={id} value={testSize} onChange={e => setTestSize(e.target.value)} technicalLtr placeholder="2048" />}
              </Field>
            </div>
            <Field label={translate(locale, 'xmailSettings.filters.bodyText')}>
              {({ id }) => (
                <textarea
                  id={id}
                  value={testBody}
                  onChange={e => setTestBody(e.target.value)}
                  rows={3}
                  className="ds-input"
                />
              )}
            </Field>
          </Form>

          {testResult && (
            <Card>
              <CardHeader
                title={translate(locale, 'xmailSettings.filters.traceOutcome')}
                actions={
                  <StatusBadge
                    tone={testResult.outcome.rejected !== null || testResult.outcome.discarded ? 'warn' : 'info'}
                    label={
                      testResult.outcome.rejected !== null
                        ? translate(locale, 'xmailSettings.filters.rejected')
                        : testResult.outcome.discarded
                          ? translate(locale, 'xmailSettings.filters.discarded')
                          : translate(locale, 'xmailSettings.filters.delivered')
                    }
                  />
                }
              />
              <CardBody>
                <div className="space-y-2 text-[13px] leading-[20px]">
                  {testResult.rules.map((step, idx) => (
                    <div key={`${step.id ?? 'hidden'}-${idx}`} className="flex items-center justify-between gap-2 py-1 border-b border-line last:border-b-0">
                      <span className="font-medium text-text">
                        {step.hidden ? translate(locale, 'xmailSettings.filters.accountwideRule') : (step.name ?? step.id)}
                      </span>
                      <StatusBadge
                        tone={step.matched ? 'ok' : 'neutral'}
                        label={step.matched ? translate(locale, 'xmailSettings.filters.matched') : translate(locale, 'xmailSettings.filters.skipped')}
                      />
                    </div>
                  ))}
                  {testResult.rules.length === 0 && (
                    <p className="text-muted">{translate(locale, 'xmailSettings.filters.noActiveRulesEvaluated')}</p>
                  )}
                </div>
              </CardBody>
            </Card>
          )}
        </div>
      </Dialog>
    </div>
  )
}
