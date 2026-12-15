import {
  ArrowDown,
  ArrowUp,
  Code2,
  FlaskConical,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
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
import {
  ApplicationBadge,
  CopyButton,
  EmailPageShell,
  getErrorDetail,
  LtrCode,
  useEmailTx,
} from './shared.tsx'
import type { ServiceUserItem, WorkspacePageProps } from './types.ts'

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
    readonly rejected: boolean
    readonly markedRead: boolean
    readonly stopped: boolean
    readonly redirects: readonly (string | null)[]
  }
}

export function EmailFiltersPage(props: WorkspacePageProps) {
  const { t } = useI18n()
  const { locale, tx } = useEmailTx()
  const { pushToast } = useToast()

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [mailboxes, setMailboxes] = useState<string[]>([])
  const [scopeKey, setScopeKey] = useState('global')
  const [filters, setFilters] = useState<FilterRule[]>([])
  const [revision, setRevision] = useState<string | null>(null)
  const [compiledSieve, setCompiledSieve] = useState<string | null>(null)
  const [compilationStatus, setCompilationStatus] = useState<string>('ready')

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

  const loadMailboxesAndFilters = useCallback(async (targetScope = scopeKey) => {
    setLoading(true)
    setError(null)
    try {
      const query =
        targetScope === 'global'
          ? 'scope=global'
          : `scope=mailbox&mailbox=${encodeURIComponent(targetScope.slice('mailbox:'.length))}`
      const [usersRes, filtersRes] = await Promise.all([
        apiGet<{ serviceUsers?: ServiceUserItem[] }>('/api/service-users'),
        apiGet<FilterScopeResponse>(`/api/mail/filters?${query}`),
      ])
      const mbs = (usersRes.serviceUsers ?? [])
        .filter(u => u.services.email)
        .map(u => u.login.toLowerCase())
        .sort()
      setMailboxes(mbs)
      setFilters(Array.isArray(filtersRes.filters) ? [...filtersRes.filters] : [])
      setRevision(typeof filtersRes.revision === 'string' ? filtersRes.revision : null)
      setCompiledSieve(typeof filtersRes.compiledSieve === 'string' ? filtersRes.compiledSieve : null)
      setCompilationStatus(filtersRes.compilation?.status ?? 'ready')
    } catch (err) {
      setError(getErrorDetail(err, t('states.errorDefaultBody')))
    } finally {
      setLoading(false)
    }
  }, [scopeKey, t])

  useEffect(() => {
    void loadMailboxesAndFilters(scopeKey)
  }, [loadMailboxesAndFilters, scopeKey])

  const openNewEditor = () => {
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
          ...(revision ? { expectedRevision: revision } : {}),
        })
        pushToast({ title: tx('Filter rule updated', 'تم تحديث قاعدة التصفية'), description: ruleName.trim(), tone: 'ok' })
      } else {
        await apiPost('/api/mail/filters', {
          ...scopePayload,
          name: ruleName.trim(),
          enabled: ruleEnabled,
          matchAll: ruleMatchAll,
          conditions: normalizedConditions,
          actions: normalizedActions,
          ...(revision ? { expectedRevision: revision } : {}),
        })
        pushToast({ title: tx('Filter rule created', 'تم إنشاء قاعدة التصفية'), description: ruleName.trim(), tone: 'ok' })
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
      pushToast({ title: tx('Filter order updated', 'تم تحديث ترتيب الفلاتر'), tone: 'ok' })
      await loadMailboxesAndFilters()
    } catch (err) {
      pushToast({
        title: tx('Could not reorder filters', 'تعذر إعادة ترتيب الفلاتر'),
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
        title: !rule.enabled ? tx('Rule enabled', 'تم تفعيل القاعدة') : tx('Rule disabled', 'تم تعطيل القاعدة'),
        description: rule.name,
        tone: 'ok',
      })
      await loadMailboxesAndFilters()
    } catch (err) {
      pushToast({
        title: tx('Could not update rule', 'تعذر تحديث القاعدة'),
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
      { value: 'global', label: tx('Account-wide filters (Global)', 'فلاتر على مستوى الحساب (عام)') },
      ...mailboxes.map(mb => ({ value: `mailbox:${mb}`, label: mb })),
    ],
    [mailboxes, tx],
  )

  const columns = useMemo<DataTableColumn<FilterRule>[]>(() => [
    {
      id: 'priority',
      header: tx('Order', 'الترتيب'),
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
              aria-label={tx(`Move ${row.name} up`, `نقل ${row.name} للأعلى`)}
              disabled={idx <= 0}
              onClick={() => { void handleMove(idx, -1) }}
            >
              <ArrowUp className="size-3.5" />
            </Button>
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              aria-label={tx(`Move ${row.name} down`, `نقل ${row.name} للأسفل`)}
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
      header: tx('Filter rule', 'قاعدة التصفية'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: row => (
        <div className="space-y-0.5">
          <div className="font-medium text-text">{row.name}</div>
          <div className="text-[12px] text-muted">
            {row.matchAll ? tx('Match all (AND)', 'تطابق الكل (AND)') : tx('Match any (OR)', 'تطابق أي شرط (OR)')}
            {' · '}
            {formatNumber(row.conditions.length, locale)} {tx('conditions', 'شروط')}
            {' → '}
            {row.actions.map(a => (a.target ? `${a.type}: ${a.target}` : a.type)).join(', ')}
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
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: row => (
        <div className="flex flex-wrap items-center justify-end gap-2">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => { void handleToggleRule(row) }}
          >
            {row.enabled ? tx('Disable', 'تعطيل') : tx('Enable', 'تفعيل')}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<Pencil className="size-3.5" />}
            onClick={() => openEditEditor(row)}
          >
            {t('common.edit')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={t('common.delete')}
            onClick={() => setDeleteTarget(row)}
          >
            <Trash2 className="size-4 text-bad" />
          </Button>
        </div>
      ),
    },
  ], [t, tx, locale, filters])

  return (
    <EmailPageShell
      {...props}
      primaryAction={{
        label: props.page.primaryAction ?? tx('Create filter', 'إنشاء فلتر'),
        icon: <Plus className="size-4" />,
        onClick: openNewEditor,
      }}
      secondaryActions={[
        {
          id: 'test',
          label: tx('Test rules (dry run)', 'اختبار القواعد'),
          icon: <FlaskConical className="size-4" />,
          onSelect: () => {
            setTestResult(null)
            setTestError(null)
            setTestOpen(true)
          },
        },
        {
          id: 'sieve',
          label: tx('View compiled Sieve', 'عرض نص Sieve المترجم'),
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
          onRetry={() => {
            void loadMailboxesAndFilters()
          }}
        />
      ) : (
        <DataTable
          rows={filters}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => r.name}
          searchable
          searchPlaceholder={tx('Search filter rules...', 'ابحث في قواعد التصفية...')}
          searchMatcher={(r, q) => r.name.toLowerCase().includes(q)}
          emptyTitle={tx('No filter rules in this scope', 'لا توجد قواعد تصفية في هذا النطاق')}
          emptyDescription={tx(
            'Create Sieve rules to route, label, redirect, or discard incoming messages automatically.',
            'أنشئ قواعد Sieve لتوجيه الرسائل الواردة أو تصنيفها أو إعادة توجيهها تلقائياً.',
          )}
          emptyAction={
            <Button variant="primary" size="sm" leadingIcon={<Plus className="size-4" />} onClick={openNewEditor}>
              {tx('Create filter', 'إنشاء فلتر')}
            </Button>
          }
          toolbarExtra={
            <Select
              ariaLabel={tx('Filter scope', 'نطاق الفلاتر')}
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
        title={editingRule ? tx('Edit filter rule', 'تعديل قاعدة التصفية') : tx('Create filter rule', 'إنشاء قاعدة تصفية')}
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
        <form id="sieve-filter-form" className="ds-form" onSubmit={e => { void handleSaveRule(e) }}>
          <Field label={tx('Rule name', 'اسم القاعدة')} required>
            {({ id }) => (
              <Input
                id={id}
                value={ruleName}
                onChange={e => setRuleName(e.target.value)}
                placeholder={tx('e.g. Receipts to Finance', 'مثال: فواتير إلى المالية')}
                required
              />
            )}
          </Field>

          <Switch
            checked={ruleEnabled}
            onCheckedChange={setRuleEnabled}
            label={tx('Rule enabled', 'تفعيل القاعدة')}
          />

          <Field label={tx('Condition matching', 'مطابقة الشروط')}>
            {({ id }) => (
              <Select
                id={id}
                value={ruleMatchAll ? 'all' : 'any'}
                onValueChange={v => setRuleMatchAll(v === 'all')}
                options={[
                  { value: 'all', label: tx('All conditions match (AND)', 'تطابق جميع الشروط (AND)') },
                  { value: 'any', label: tx('Any condition matches (OR)', 'تطابق أي شرط (OR)') },
                ]}
              />
            )}
          </Field>

          <div className="space-y-3 pt-2 border-t border-line">
            <div className="flex items-center justify-between">
              <h3 className="m-0 text-[14px] font-semibold text-text">{tx('Conditions', 'الشروط')}</h3>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-3.5" />}
                onClick={() => setConditions(prev => [...prev, { field: 'subject', comparator: 'contains', value: '' }])}
              >
                {tx('Add condition', 'إضافة شرط')}
              </Button>
            </div>
            {conditions.map((cond, idx) => (
              <Card key={idx} className="space-y-3">
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
                  <Field label={tx('Field', 'الحقل')}>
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
                          { value: 'from', label: 'From' },
                          { value: 'to', label: 'To' },
                          { value: 'subject', label: tx('Subject', 'الموضوع') },
                          { value: 'header', label: tx('Header', 'ترويسة مخصصة') },
                          { value: 'body', label: tx('Body', 'محتوى الرسالة') },
                          { value: 'size', label: tx('Message size', 'حجم الرسالة') },
                        ]}
                      />
                    )}
                  </Field>

                  <Field label={tx('Operator', 'المعامل')}>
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
                                { value: 'over', label: tx('Over (bytes/K/M)', 'أكبر من') },
                                { value: 'under', label: tx('Under (bytes/K/M)', 'أصغر من') },
                              ]
                            : [
                                { value: 'contains', label: tx('Contains', 'يحتوي') },
                                { value: 'is', label: tx('Equals', 'يساوي') },
                                { value: 'matches', label: tx('Matches wildcard (*, ?)', 'يطابق نمط (*، ?)') },
                              ]
                        }
                      />
                    )}
                  </Field>
                </div>

                {cond.field === 'header' && (
                  <Field label={tx('Header name', 'اسم الترويسة')} required>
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

                <Field label={tx('Value', 'القيمة')} required>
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
                          aria-label={tx('Remove condition', 'إزالة الشرط')}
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
              <h3 className="m-0 text-[14px] font-semibold text-text">{tx('Actions', 'الإجراءات')}</h3>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Plus className="size-3.5" />}
                onClick={() => setActions(prev => [...prev, { type: 'stop' }])}
              >
                {tx('Add action', 'إضافة إجراء')}
              </Button>
            </div>
            {actions.map((act, idx) => {
              const needsTarget = ['fileinto', 'redirect', 'reject'].includes(act.type)
              return (
                <Card key={idx} className="space-y-3">
                  <div className="flex items-end gap-2">
                    <Field label={tx('Action type', 'نوع الإجراء')} className="flex-1">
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
                            { value: 'fileinto', label: tx('Deliver to folder (fileinto)', 'نقل إلى مجلد') },
                            { value: 'redirect', label: tx('Redirect to address', 'إعادة توجيه إلى عنوان') },
                            { value: 'mark-read', label: tx('Mark as read', 'تعيين كمقروء') },
                            { value: 'keep', label: tx('Keep in Inbox', 'الاحتفاظ في الوارد') },
                            { value: 'discard', label: tx('Discard message', 'تجاهل الرسالة') },
                            { value: 'reject', label: tx('Reject with message', 'رفض مع رسالة') },
                            { value: 'stop', label: tx('Stop processing rules', 'إيقاف معالجة القواعد') },
                          ]}
                        />
                      )}
                    </Field>
                    {actions.length > 1 && (
                      <Button
                        variant="ghost"
                        size="sm"
                        iconOnly
                        aria-label={tx('Remove action', 'إزالة الإجراء')}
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
                          ? tx('Folder name', 'اسم المجلد')
                          : act.type === 'redirect'
                            ? tx('Target email address', 'البريد المستهدف')
                            : tx('Rejection reason', 'سبب الرفض')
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
        </form>
      </Drawer>

      {/* Dry-run Test Drawer */}
      <Drawer
        open={testOpen}
        onOpenChange={setTestOpen}
        title={tx('Test filter rules (dry run)', 'اختبار قواعد التصفية')}
        description={tx(
          'Simulate delivery through the saved Sieve rules without sending or storing mail.',
          'محاكاة مسار رسالة عبر قواعد Sieve المحفوظة دون إرسال أو تخزين.',
        )}
      >
        <form className="ds-form" onSubmit={e => { void handleRunTest(e) }}>
          <Field label={tx('From', 'من')}>
            {({ id }) => <Input id={id} technicalLtr value={testFrom} onChange={e => setTestFrom(e.target.value)} />}
          </Field>
          <Field label={tx('To', 'إلى')}>
            {({ id }) => <Input id={id} technicalLtr value={testTo} onChange={e => setTestTo(e.target.value)} />}
          </Field>
          <Field label={tx('Subject', 'الموضوع')}>
            {({ id }) => <Input id={id} value={testSubject} onChange={e => setTestSubject(e.target.value)} />}
          </Field>
          <Field label={tx('Body', 'نص الرسالة')}>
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
            {tx('Run filter trace', 'تشغيل المحاكاة')}
          </Button>
          {testError && <ErrorState message={testError} />}
          {testResult && (
            <Card className="space-y-3">
              <CardHeader
                title={tx('Trace outcome', 'نتيجة المحاكاة')}
                subtitle={
                  testResult.outcome.discarded
                    ? tx('Message discarded', 'تم تجاهل الرسالة')
                    : testResult.outcome.rejected
                      ? tx('Message rejected', 'تم رفض الرسالة')
                      : testResult.outcome.folders.length > 0
                        ? `${tx('Delivered to folders:', 'تُسلّم إلى المجلدات:')} ${testResult.outcome.folders.join(', ')}`
                        : tx('Delivered to Inbox', 'تُسلّم إلى صندوق الوارد')
                }
              />
              <CardBody className="space-y-2">
                {testResult.rules.map((step, i) => (
                  <div key={i} className="flex items-center justify-between gap-2 rounded-control border border-line px-3 py-2 text-[13px]">
                    <span className="font-medium text-text">{step.hidden ? tx('Account-wide rule', 'قاعدة عامة') : step.name}</span>
                    <StatusBadge
                      tone={step.matched ? 'ok' : 'neutral'}
                      label={step.matched ? tx('Matched', 'تطابقت') : tx('Skipped', 'لم تتطابق')}
                    />
                  </div>
                ))}
              </CardBody>
            </Card>
          )}
        </form>
      </Drawer>

      {/* Compiled Sieve Drawer */}
      <Drawer
        open={sieveOpen}
        onOpenChange={setSieveOpen}
        title={tx('Compiled Sieve script', 'نص Sieve المترجم')}
        description={`${tx('Compilation status:', 'حالة الترجمة:')} ${compilationStatus}`}
        footer={
          compiledSieve ? <CopyButton value={compiledSieve} label={tx('Copy script', 'نسخ النص')} size="md" /> : undefined
        }
      >
        <pre
          tabIndex={0}
          dir="ltr"
          className="m-0 rounded-control bg-code text-code-text p-4 text-[12px] leading-[18px] font-mono overflow-x-auto"
        >
          <LtrCode>{compiledSieve || tx('# No active rules in this scope', '# لا توجد قواعد نشطة في هذا النطاق')}</LtrCode>
        </pre>
      </Drawer>

      {/* Delete Rule Confirm */}
      <ConfirmDialog
        open={Boolean(deleteTarget)}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={tx('Delete filter rule', 'حذف قاعدة التصفية')}
        description={tx('This rule will be removed from the compiled Sieve script.', 'ستتم إزالة هذه القاعدة من نص Sieve المترجم.')}
        targetLabel={deleteTarget?.name}
        destructive
        confirmLabel={t('common.delete')}
        onConfirm={async () => {
          if (!deleteTarget || !revision) return
          await apiDelete(`/api/mail/filters/${encodeURIComponent(deleteTarget.id)}`, {
            expectedRevision: revision,
          })
          pushToast({ title: tx('Filter rule deleted', 'تم حذف القاعدة'), description: deleteTarget.name, tone: 'ok' })
          await loadMailboxesAndFilters()
        }}
      />
    </EmailPageShell>
  )
}
