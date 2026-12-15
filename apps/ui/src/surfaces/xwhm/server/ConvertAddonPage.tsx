import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  DataTable,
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
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import {
  bi,
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<ConvertAddonReadResponse | null>(null)

  const [domainId, setDomainId] = useState('')
  const [username, setUsername] = useState('')
  const [planId, setPlanId] = useState('')
  const [confirmText, setConfirmText] = useState('')
  const [preview, setPreview] = useState<{ plan: ConvertAddonPlan; revision: string } | null>(null)
  const [submitting, setSubmitting] = useState(false)

  const loadAll = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<ConvertAddonReadResponse>('/api/transfers/convert-addon')
      setData(res)
      if (!domainId && res.candidates[0]) setDomainId(res.candidates[0].domainId)
      if (!planId && res.plans[0]) setPlanId(res.plans[0].id)
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale, domainId, planId])

  useEffect(() => {
    void loadAll()
  }, [loadAll])

  const selectedCandidate = useMemo(
    () => data?.candidates.find(c => c.domainId === domainId) ?? null,
    [data, domainId],
  )

  const runPreflight = useCallback(async () => {
    if (!domainId || !planId || !/^[a-z0-9]{1,32}$/.test(username.trim())) {
      return { ok: false, message: bi(locale, 'Enter a valid lowercase username', 'أدخل اسم مستخدم صالحاً بأحرف صغيرة') }
    }
    const res = await apiPost<{ plan: ConvertAddonPlan; revision: string }>('/api/transfers/convert-addon/preview', {
      domainId,
      username: username.trim(),
      planId,
    })
    setPreview(res)
    return {
      ok: res.plan.conflicts.length === 0,
      message: res.plan.conflicts.length === 0
        ? t('wizard.preflightPassed')
        : bi(locale, `${formatCount(res.plan.conflicts.length, locale)} conflicts found`, `تم العثور على ${formatCount(res.plan.conflicts.length, locale)} تعارضات`),
    }
  }, [domainId, planId, username, locale, t])

  const handleApply = async () => {
    if (!preview) return
    setSubmitting(true)
    try {
      await apiPost('/api/transfers/convert-addon/apply', {
        domainId,
        username: username.trim(),
        planId,
        expectedRevision: preview.revision,
        confirm: confirmText.trim(),
      })
      pushToast({ title: bi(locale, 'Addon domain converted', 'تم تحويل النطاق الإضافي'), tone: 'ok' })
      setConfirmText('')
      await loadAll()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.errorDefaultTitle'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setSubmitting(false)
    }
  }

  const steps = useMemo<WizardStep[]>(() => [
    {
      id: 'select',
      title: bi(locale, 'Select addon domain & target', 'اختيار النطاق الإضافي والهدف'),
      validate: () => Boolean(domainId && planId && /^[a-z0-9]{1,32}$/.test(username.trim())),
      content: (
        <div className="ds-form">
          <Field label={bi(locale, 'Addon domain', 'النطاق الإضافي')} required>
            {({ id }) => (
              <Select
                id={id}
                value={domainId}
                onValueChange={setDomainId}
                disabled={(data?.candidates.length ?? 0) === 0}
                placeholder={bi(locale, 'No addon domains available', 'لا توجد نطاقات إضافية متاحة')}
                options={(data?.candidates ?? []).map(c => ({
                  value: c.domainId,
                  label: `${c.domain} (${c.account.username})`,
                }))}
              />
            )}
          </Field>

          <Field
            label={bi(locale, 'New account username', 'اسم المستخدم للحساب الجديد')}
            hint={bi(locale, 'Lowercase ASCII letters and digits only (1-32 characters).', 'أحرف إنجليزية صغيرة وأرقام فقط (1-32 حرفاً).')}
            required
          >
            {({ id }) => (
              <Input id={id} technicalLtr value={username} onChange={(e) => setUsername(e.target.value)} placeholder="newacct" />
            )}
          </Field>

          <Field label={bi(locale, 'Target hosting plan', 'خطة الاستضافة المستهدفة')} required>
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
      title: bi(locale, 'Impact & conflict check', 'فحص الأثر والتعارضات'),
      content: !preview ? (
        <div className="space-y-3">
          <p className="m-0 text-[14px] text-text-2">
            {bi(locale, 'Run a dry-run preview to inspect domains, mailboxes, DNS zones, and conflicts.', 'قم بتشغيل معاينة جافة لفحص النطاقات وصناديق البريد ومناطق DNS والتعارضات.')}
          </p>
          <Button variant="secondary" onClick={() => void runPreflight()}>
            {bi(locale, 'Run preview', 'تشغيل المعاينة')}
          </Button>
        </div>
      ) : (
        <div className="space-y-4">
          {preview.plan.conflicts.length > 0 && (
            <ErrorState
              message={preview.plan.conflicts.map(c => `${c.kind}: ${c.value}`).join(' · ')}
              title={bi(locale, 'Blocking conflicts detected', 'تعارضات تمنع التحويل')}
            />
          )}
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-3 text-[13px]">
            <div className="rounded-control border border-line bg-subtle p-3">
              <div className="text-muted">{bi(locale, 'Moved domains', 'النطاقات المنقولة')}</div>
              <div className="text-[20px] font-bold tabular-nums">{formatCount(preview.plan.domains.length, locale)}</div>
            </div>
            <div className="rounded-control border border-line bg-subtle p-3">
              <div className="text-muted">{bi(locale, 'Mailboxes', 'صناديق البريد')}</div>
              <div className="text-[20px] font-bold tabular-nums">{formatCount(preview.plan.mail.mailboxes.length, locale)}</div>
            </div>
            <div className="rounded-control border border-line bg-subtle p-3">
              <div className="text-muted">{bi(locale, 'DNS zones', 'مناطق DNS')}</div>
              <div className="text-[20px] font-bold tabular-nums">{formatCount(preview.plan.dns.length, locale)}</div>
            </div>
          </div>
        </div>
      ),
    },
    {
      id: 'confirm',
      title: bi(locale, 'Confirm conversion', 'تأكيد التحويل'),
      validate: () => Boolean(preview && preview.plan.conflicts.length === 0 && confirmText.trim() === `convert ${preview.plan.source.domain}`),
      content: (
        <div className="ds-form">
          {!data?.capabilities.apply && (
            <ErrorState message={bi(locale, 'Host agent is disconnected; apply is unavailable.', 'وكيل الخادم غير متصل؛ التنفيذ غير متاح حالياً.')} />
          )}
          <Field
            label={bi(
              locale,
              `Type "convert ${preview?.plan.source.domain ?? selectedCandidate?.domain ?? ''}" to confirm`,
              `اكتب "convert ${preview?.plan.source.domain ?? selectedCandidate?.domain ?? ''}" للتأكيد`,
            )}
            required
          >
            {({ id }) => (
              <Input
                id={id}
                technicalLtr
                value={confirmText}
                onChange={(e) => setConfirmText(e.target.value)}
                placeholder={`convert ${preview?.plan.source.domain ?? selectedCandidate?.domain ?? 'example.com'}`}
              />
            )}
          </Field>
        </div>
      ),
    },
  ], [locale, data, domainId, username, planId, preview, runPreflight, selectedCandidate, confirmText])

  const journalColumns = useMemo<DataTableColumn<JournalEntry>[]>(() => [
    {
      id: 'domain',
      header: bi(locale, 'Domain', 'النطاق'),
      cell: row => <span className="font-mono font-medium"><Bdi>{row.domain ?? '—'}</Bdi></span>,
      mobileRole: 'primary',
    },
    {
      id: 'accounts',
      header: bi(locale, 'Transfer', 'النقل'),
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
      cell: row => <StatusBadge tone={row.state === 'completed' ? 'ok' : 'info'} label={row.state ?? 'recorded'} />,
      mobileRole: 'metric',
    },
    {
      id: 'startedAt',
      header: bi(locale, 'Started', 'الوقت'),
      cell: row => <span data-ds-ts="true"><Bdi>{formatTimestamp(row.startedAt, locale)}</Bdi></span>,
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
            preflightKey={`${domainId}:${username}:${planId}`}
            onPreflight={domainId && planId && /^[a-z0-9]{1,32}$/.test(username.trim()) ? runPreflight : undefined}
            dryRunPlan={
              preview
                ? [
                    `${preview.plan.source.domain} -> ${preview.plan.target.username}`,
                    `${bi(locale, 'Document root:', 'المجلد الجذري:')} ${preview.plan.target.documentRoot ?? '—'}`,
                  ]
                : []
            }
            summaryItems={[
              { label: bi(locale, 'Source domain', 'النطاق المصدر'), value: selectedCandidate ? <Bdi>{selectedCandidate.domain}</Bdi> : '—' },
              { label: bi(locale, 'Target account', 'الحساب المستهدف'), value: username ? <Bdi>{username}</Bdi> : '—' },
              { label: bi(locale, 'Apply status', 'حالة التنفيذ'), value: data?.capabilities.apply ? t('states.verified') : t('states.hostGated') },
            ]}
            submitting={submitting}
            submitLabel={bi(locale, 'Convert addon domain', 'تحويل النطاق الإضافي')}
            onSubmit={handleApply}
          />

          <DataTable
            rows={data?.journal ?? []}
            columns={journalColumns}
            getRowId={(r, ) => `${r.id ?? r.domain ?? 'entry'}-${r.startedAt ?? ''}`}
            searchable={false}
            emptyTitle={bi(locale, 'No conversion history', 'لا يوجد سجل تحويلات')}
          />
        </div>
      )}
    </div>
  )
}
