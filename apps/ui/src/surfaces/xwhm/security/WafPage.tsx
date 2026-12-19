import { useCallback, useMemo, useState } from 'react'
import { Plus, RefreshCw, Rocket, Save, Trash2 } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  DataTable,
  Drawer,
  Field,
  Input,
  LiveFormNotice,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, describeReconcile, useSecurityText } from './i18n.ts'
import { FactGrid, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface SecWafPolicy {
  readonly requestsPerSecond: number | null
  readonly burst: number | null
  readonly maxBodyMb: number | null
  readonly deniedResponse: 403 | 444
  readonly denyIps: readonly string[]
  readonly denyPaths: readonly string[]
  readonly denyUserAgents: readonly string[]
  readonly modsecurity: boolean
}

interface SecWafObservation {
  readonly observedAt: string
  readonly family: string | null
  readonly connector: { readonly nginx: boolean | null; readonly apache: boolean | null }
  readonly engineConf: { readonly path: string | null; readonly ruleEngine: string | null }
  readonly crs: { readonly dir: string | null; readonly version: string | null }
  readonly active: { readonly lists: boolean | null; readonly modsecurity: boolean | null }
}

interface WafResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly policy: SecWafPolicy | null
  readonly observation?: SecWafObservation | null
}

interface WafRuleItem {
  readonly id: number
  readonly text: string
  readonly note: string
  readonly enabled: boolean
}

interface WafRulesResponse {
  readonly revision: string
  readonly policy: {
    readonly engine: 'inherit' | 'On' | 'DetectionOnly'
    readonly deployedEngine: 'inherit' | 'On' | 'DetectionOnly'
    readonly staged: readonly WafRuleItem[]
    readonly deployed: readonly WafRuleItem[]
  } | null
}

interface WafVendorItem {
  readonly id: string
  readonly name: string
  readonly description: string
  readonly version: string
  readonly enabled: boolean
  readonly autoUpdate: boolean
  readonly disabledFiles: readonly string[]
}

interface WafVendorsResponse {
  readonly revision: string
  readonly policy: {
    readonly crsDisabledFiles: readonly string[]
    readonly vendors: readonly WafVendorItem[]
  } | null
}

export function WafPage(props: WorkspacePageProps) {
  const { locale, text, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'policy' | 'rules' | 'vendors'>('policy')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, reload: loadData } = useLiveResource(async (signal) => {
    const [wafR, rulesR, vendorsR] = await Promise.allSettled([
      apiGet<WafResponse>('/api/server/sec/waf', { signal }),
      apiGet<WafRulesResponse>('/api/server/sec/waf-rules', { signal }),
      apiGet<WafVendorsResponse>('/api/server/sec/waf-vendors', { signal }),
    ])
    if (wafR.status === 'rejected') throw wafR.reason
    return {
      wafResp: wafR.value,
      rulesResp: rulesR.status === 'fulfilled' ? rulesR.value : null,
      vendorsResp: vendorsR.status === 'fulfilled' ? vendorsR.value : null,
    }
  })
  const wafResp = data?.wafResp ?? null
  const rulesResp = data?.rulesResp ?? null
  const vendorsResp = data?.vendorsResp ?? null

  // WAF policy form
  const savedWaf = useMemo(() => {
    if (!wafResp) return null
    const p = wafResp.policy
    return {
      modsecurity: p ? p.modsecurity : true,
      reqPerSec: p && p.requestsPerSecond !== null ? String(p.requestsPerSecond) : '',
      burst: p && p.burst !== null ? String(p.burst) : '',
      maxBodyMb: p ? (p.maxBodyMb === null ? '' : String(p.maxBodyMb)) : '128',
      deniedResponse: p ? (String(p.deniedResponse) as '403' | '444') : '403',
      denyIpsText: p ? joinLineList(p.denyIps) : '',
      denyPathsText: p ? joinLineList(p.denyPaths) : '',
      denyUaText: p ? joinLineList(p.denyUserAgents) : '',
      revision: wafResp.revision,
    }
  }, [wafResp])
  const wafForm = useLiveForm(savedWaf, {
    modsecurity: true,
    reqPerSec: '',
    burst: '',
    maxBodyMb: '128',
    deniedResponse: '403' as '403' | '444',
    denyIpsText: '',
    denyPathsText: '',
    denyUaText: '',
    revision: '',
  })
  const { modsecurity, reqPerSec, burst, maxBodyMb, deniedResponse, denyIpsText, denyPathsText, denyUaText } =
    wafForm.values
  const setModsecurity = (value: boolean) => wafForm.set('modsecurity', value)
  const setReqPerSec = (value: string) => wafForm.set('reqPerSec', value)
  const setBurst = (value: string) => wafForm.set('burst', value)
  const setMaxBodyMb = (value: string) => wafForm.set('maxBodyMb', value)
  const setDeniedResponse = (value: '403' | '444') => wafForm.set('deniedResponse', value)
  const setDenyIpsText = (value: string) => wafForm.set('denyIpsText', value)
  const setDenyPathsText = (value: string) => wafForm.set('denyPathsText', value)
  const setDenyUaText = (value: string) => wafForm.set('denyUaText', value)

  // Custom rules form
  const savedEngine = useMemo(
    () => (rulesResp ? { engine: rulesResp.policy?.engine ?? ('inherit' as const) } : null),
    [rulesResp],
  )
  const engineForm = useLiveForm(savedEngine, { engine: 'inherit' as 'inherit' | 'On' | 'DetectionOnly' })
  const ruleEngine = engineForm.values.engine
  const setRuleEngine = (value: 'inherit' | 'On' | 'DetectionOnly') => engineForm.set('engine', value)
  const markEngineSaved = engineForm.markSaved
  // The revision the add-rule drawer was opened on, so a concurrent change is refused (409)
  const [addRuleOpen, setAddRuleOpenState] = useState(false)
  const [addRuleRevision, setAddRuleRevision] = useState('')
  const setAddRuleOpen = (open: boolean) => {
    if (open) setAddRuleRevision(rulesResp?.revision ?? '')
    setAddRuleOpenState(open)
  }
  const [newRuleId, setNewRuleId] = useState('90001')
  const [newRuleText, setNewRuleText] = useState('SecRule ARGS "@contains <script" "id:90001,phase:2,deny,status:403"')
  const [newRuleNote, setNewRuleNote] = useState('')

  const handleSaveWaf = async () => {
    if (!wafResp) return
    const rps = reqPerSec.trim() ? Number(reqPerSec) : null
    const bst = rps === null ? null : burst.trim() ? Number(burst) : 0
    setSaving(true)
    try {
      const res = await apiPut<WafResponse & { reconcile?: string }>('/api/server/sec/waf', {
        expectedRevision: wafForm.values.revision,
        policy: {
          requestsPerSecond: rps,
          burst: bst,
          maxBodyMb: maxBodyMb.trim() ? Number(maxBodyMb) : null,
          deniedResponse: Number(deniedResponse) as 403 | 444,
          denyIps: parseLineList(denyIpsText),
          denyPaths: parseLineList(denyPathsText),
          denyUserAgents: parseLineList(denyUaText),
          modsecurity,
        },
      })
      wafForm.markSaved()
      const rec = describeReconcile(res.reconcile ?? 'requested', locale)
      pushToast({
        tone: rec.tone === 'bad' ? 'warn' : 'ok',
        title: text('WAF policy saved', 'تم حفظ سياسة جدار حماية الويب'),
        description: rec.label,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Save failed', 'فشل الحفظ'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleAddRule = async () => {
    if (!rulesResp?.policy) return
    setSaving(true)
    try {
      const nextStaged = [
        ...rulesResp.policy.staged,
        {
          id: Number(newRuleId),
          text: newRuleText.trim(),
          note: newRuleNote.trim() || 'Custom rule',
          enabled: true,
        },
      ]
      await apiPut<WafRulesResponse>('/api/server/sec/waf-rules', {
        expectedRevision: addRuleRevision,
        policy: {
          ...rulesResp.policy,
          engine: ruleEngine,
          staged: nextStaged,
        },
      })
      engineForm.markSaved()
      await loadData()
      setAddRuleOpen(false)
      setNewRuleNote('')
      pushToast({
        tone: 'ok',
        title: text('Rule staged — deploy to activate', 'تم تجهيز القاعدة — انشرها للتفعيل'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Rule invalid', 'القاعدة غير صالحة'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRemoveRule = useCallback(
    async (id: number) => {
      if (!rulesResp?.policy) return
      setSaving(true)
      try {
        await apiPut<WafRulesResponse>('/api/server/sec/waf-rules', {
          expectedRevision: rulesResp.revision,
          policy: {
            ...rulesResp.policy,
            engine: ruleEngine,
            staged: rulesResp.policy.staged.filter((r) => r.id !== id),
          },
        })
        markEngineSaved()
        await loadData()
        pushToast({ tone: 'ok', title: text('Rule removed from staged set', 'تمت إزالة القاعدة من المسودة') })
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Remove failed', 'فشلت الإزالة'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [rulesResp, ruleEngine, markEngineSaved, locale, text, pushToast, loadData],
  )

  const handleDeployRules = async () => {
    if (!rulesResp) return
    setSaving(true)
    try {
      const res = await apiPost<WafRulesResponse & { reconcile?: string }>('/api/server/sec/waf-rules/deploy', {
        expectedRevision: rulesResp.revision,
      })
      await loadData()
      pushToast({
        tone: 'ok',
        title: text('WAF rules deployed', 'تم نشر قواعد جدار حماية الويب'),
        description: describeReconcile(res.reconcile ?? 'requested', locale).label,
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Deployment refused', 'تم رفض النشر'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleToggleVendor = useCallback(
    async (vendorId: string, nextEnabled: boolean) => {
      if (!vendorsResp?.policy) return
      setSaving(true)
      try {
        await apiPut<WafVendorsResponse>('/api/server/sec/waf-vendors', {
          expectedRevision: vendorsResp.revision,
          policy: {
            ...vendorsResp.policy,
            vendors: vendorsResp.policy.vendors.map((v) =>
              v.id === vendorId ? { ...v, enabled: nextEnabled } : v,
            ),
          },
        })
        await loadData()
        pushToast({ tone: 'ok', title: text('Vendor rule set updated', 'تم تحديث حزمة القواعد') })
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Update failed', 'فشل التحديث'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [vendorsResp, locale, text, pushToast, loadData],
  )

  const ruleColumns = useMemo<DataTableColumn<WafRuleItem>[]>(
    () => [
      {
        id: 'id',
        header: text('Rule ID', 'معرّف القاعدة'),
        numeric: true,
        sortValue: (row) => row.id,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{formatNum(row.id)}</Bdi>
          </span>
        ),
      },
      {
        id: 'note',
        header: text('Rule note & directive', 'الوصف والتوجيه'),
        mobileRole: 'secondary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-medium text-text">{row.note}</span>
            <span className="font-mono text-[12px] text-muted truncate max-w-md">
              <Bdi>{row.text}</Bdi>
            </span>
          </div>
        ),
      },
      {
        id: 'enabled',
        header: text('State', 'الحالة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.enabled ? 'ok' : 'neutral'}
            label={row.enabled ? text('Enabled', 'مفعّل') : text('Disabled', 'معطّل')}
          />
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              aria-label={text('Remove rule', 'إزالة القاعدة')}
              onClick={() => void handleRemoveRule(row.id)}
            >
              <Trash2 className="size-4 text-bad" aria-hidden="true" />
            </Button>
          </div>
        ),
      },
    ],
    [text, formatNum, saving, handleRemoveRule],
  )

  const vendorColumns = useMemo<DataTableColumn<WafVendorItem>[]>(
    () => [
      {
        id: 'name',
        header: text('Vendor / CRS set', 'المزود / حزمة القواعد'),
        sortValue: (row) => row.name,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.name}</span>
            <span className="text-[12px] text-muted">{row.description}</span>
          </div>
        ),
      },
      {
        id: 'version',
        header: text('Version', 'الإصدار'),
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="font-mono text-text-2">
            <Bdi>{row.version}</Bdi>
          </span>
        ),
      },
      {
        id: 'enabled',
        header: text('Status', 'الحالة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.enabled ? 'ok' : 'neutral'}
            label={row.enabled ? text('Enabled', 'مفعّل') : text('Disabled', 'معطّل')}
          />
        ),
      },
      {
        id: 'actions',
        header: text('Toggle', 'تبديل'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="secondary"
              size="sm"
              disabled={saving}
              onClick={() => void handleToggleVendor(row.id, !row.enabled)}
            >
              {row.enabled ? text('Disable', 'تعطيل') : text('Enable', 'تفعيل')}
            </Button>
          </div>
        ),
      },
    ],
    [text, saving, handleToggleVendor],
  )

  const obs = wafResp?.observation

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        wafResp?.policy ? (
          <StatusBadge
            tone={wafResp.policy.modsecurity ? 'ok' : 'warn'}
            label={
              wafResp.policy.modsecurity
                ? text('ModSecurity active', 'ModSecurity نشط')
                : text('ModSecurity off', 'ModSecurity معطّل')
            }
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Review & apply', 'مراجعة وتطبيق'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !wafResp,
        onClick: () => void handleSaveWaf(),
      }}
      secondaryActions={[
        {
          id: 'refresh',
          label: text('Refresh', 'تحديث'),
          icon: <RefreshCw className="size-4" aria-hidden="true" />,
          onSelect: () => void loadData(),
        },
      ]}
    >
      <Tabs
        value={tab}
        onValueChange={(next) => setTab(next as 'policy' | 'rules' | 'vendors')}
        items={[
          {
            value: 'policy',
            label: text('WAF & rate limits', 'سياسة WAF والحدود'),
            content: (
              <div className="space-y-6">
                {obs && (
                  <FactGrid
                    columns={4}
                    items={[
                      {
                        id: 'nginx-modsec',
                        label: text('NGINX ModSecurity connector', 'موصل ModSecurity لـ NGINX'),
                        value: obs.connector.nginx ? text('Present', 'متوفر') : text('Not detected', 'غير مرصود'),
                      },
                      {
                        id: 'crs',
                        label: text('OWASP CRS version', 'إصدار OWASP CRS'),
                        value: obs.crs.version ?? '—',
                        technical: true,
                      },
                      {
                        id: 'rule-engine',
                        label: text('Engine mode', 'وضع المحرك'),
                        value: obs.engineConf.ruleEngine ?? '—',
                        technical: true,
                      },
                      {
                        id: 'active-waf',
                        label: text('Active filtering', 'التصفية النشطة'),
                        value: obs.active.modsecurity ? text('Active', 'نشط') : text('Inactive', 'غير نشط'),
                      },
                    ]}
                  />
                )}

                <Card>
                  <CardHeader
                    title={text('Edge WAF & request filtering', 'جدار حماية الويب وتصفية الطلبات')}
                    subtitle={text(
                      'Configure ModSecurity enforcement, per-IP request limits, and edge blocklists.',
                      'ضبط تفعيل ModSecurity وحدود الطلبات لكل IP وقوائم الحظر على الحافة.',
                    )}
                  />
                  <CardBody>
                    <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                      <div className="ds-form">
                        <LiveFormNotice form={wafForm} />
                        <Switch
                          checked={modsecurity}
                          onCheckedChange={setModsecurity}
                          label={text('Enable ModSecurity WAF engine', 'تفعيل محرك ModSecurity WAF')}
                        />
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={text('Requests / second per IP', 'الطلبات / ثانية لكل IP')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={reqPerSec}
                                onChange={(e) => setReqPerSec(e.target.value)}
                                placeholder={text('Unlimited', 'غير محدود')}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Burst queue', 'حد الاندفاع')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={burst}
                                onChange={(e) => setBurst(e.target.value)}
                                disabled={reqPerSec.trim() === ''}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Max request body (MiB)', 'أقصى حجم جسم الطلب (MiB)')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={maxBodyMb}
                                onChange={(e) => setMaxBodyMb(e.target.value)}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={text('Denied HTTP status', 'رمز الرفض HTTP')}>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={deniedResponse}
                                onValueChange={(v) => setDeniedResponse(v as '403' | '444')}
                                options={[
                                  { value: '403', label: text('403 Forbidden', '403 Forbidden (وصول ممنوع)') },
                                  { value: '444', label: text('444 Drop connection', '444 (قطع الاتصال)') },
                                ]}
                              />
                            )}
                          </Field>
                        </div>
                      </div>

                      <div className="ds-form">
                        <ListTextareaField
                          label={text('Denied IP addresses / CIDRs (one per line)', 'عناوين IP / CIDR المحظورة')}
                          value={denyIpsText}
                          onChange={setDenyIpsText}
                          rows={3}
                        />
                        <ListTextareaField
                          label={text('Denied path patterns (one per line)', 'أنماط المسارات المحظورة')}
                          value={denyPathsText}
                          onChange={setDenyPathsText}
                          rows={3}
                        />
                        <ListTextareaField
                          label={text('Denied User-Agent patterns (one per line)', 'أنماط وكلاء المستخدم المحظورة')}
                          value={denyUaText}
                          onChange={setDenyUaText}
                          rows={3}
                        />
                      </div>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveWaf()}>
                      {text('Review & apply', 'مراجعة وتطبيق')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'rules',
            label: text('Custom ModSecurity rules ({count})', 'القواعد المخصصة ({count})', {
              count: formatNum(rulesResp?.policy?.staged.length ?? 0),
            }),
            content: (
              <DataTable
                rows={rulesResp?.policy?.staged ?? []}
                columns={ruleColumns}
                getRowId={(row) => String(row.id)}
                getRowLabel={(row) => `${row.id} ${row.note}`}
                searchPlaceholder={text('Search rules...', 'ابحث في القواعد...')}
                searchMatcher={(row, q) =>
                  String(row.id).includes(q) || row.note.toLowerCase().includes(q)
                }
                toolbarExtra={
                  <div className="flex flex-wrap items-center gap-2">
                    <Select
                      value={ruleEngine}
                      onValueChange={(v) => setRuleEngine(v as 'inherit' | 'On' | 'DetectionOnly')}
                      ariaLabel={text('Rule engine mode', 'وضع محرك القواعد')}
                      options={[
                        { value: 'inherit', label: text('Inherit global', 'وراثة العام') },
                        { value: 'On', label: text('On (Blocking)', 'On (حظر)') },
                        { value: 'DetectionOnly', label: text('DetectionOnly', 'DetectionOnly (رصد فقط)') },
                      ]}
                    />
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<Plus className="size-3.5" aria-hidden="true" />}
                      onClick={() => setAddRuleOpen(true)}
                    >
                      {text('Stage rule', 'إضافة للمسودة')}
                    </Button>
                    <Button
                      variant="primary"
                      size="sm"
                      leadingIcon={<Rocket className="size-3.5" aria-hidden="true" />}
                      loading={saving}
                      onClick={() => void handleDeployRules()}
                    >
                      {text('Deploy rules', 'نشر القواعد')}
                    </Button>
                  </div>
                }
                emptyTitle={text('No custom ModSecurity rules staged', 'لا توجد قواعد ModSecurity مخصصة')}
                emptyDescription={text(
                  'Stage custom SecRule directives and validate against nginx -t before deploying.',
                  'أضف توجيهات SecRule مخصصة وتحقق منها عبر nginx -t قبل النشر.',
                )}
              />
            ),
          },
          {
            value: 'vendors',
            label: text('Rule vendors ({count})', 'حزم القواعد ({count})', {
              count: formatNum(vendorsResp?.policy?.vendors.length ?? 0),
            }),
            content: (
              <DataTable
                rows={vendorsResp?.policy?.vendors ?? []}
                columns={vendorColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.name}
                searchPlaceholder={text('Search vendors...', 'ابحث في المزودين...')}
                searchMatcher={(row, q) => row.name.toLowerCase().includes(q)}
                emptyTitle={text('No external WAF vendors installed', 'لا توجد حزم قواعد خارجية مثبّتة')}
                emptyDescription={text(
                  'Built-in OWASP Core Rule Set configuration is managed in the WAF policy tab.',
                  'تُدار إعدادات مجموعة قواعد OWASP المدمجة من تبويب سياسة WAF.',
                )}
              />
            ),
          },
        ]}
      />

      <Drawer
        open={addRuleOpen}
        onOpenChange={setAddRuleOpen}
        title={text('Stage custom ModSecurity rule', 'تجهيز قاعدة ModSecurity مخصصة')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddRuleOpen(false)} disabled={saving}>
              {text('Cancel', 'إلغاء')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleAddRule()}>
              {text('Stage rule', 'حفظ في المسودة')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={text('Rule ID (1-99999)', 'معرّف القاعدة (1-99999)')}>
            {({ id }) => (
              <Input
                id={id}
                type="number"
                value={newRuleId}
                onChange={(e) => setNewRuleId(e.target.value)}
                technicalLtr
              />
            )}
          </Field>
          <Field label={text('Description note', 'وصف القاعدة')}>
            {({ id }) => (
              <Input
                id={id}
                value={newRuleNote}
                onChange={(e) => setNewRuleNote(e.target.value)}
                placeholder={text('Block XSS query pattern', 'منع نمط XSS في الاستعلام')}
              />
            )}
          </Field>
          <Field label={text('SecRule directive', 'توجيه SecRule')}>
            {({ id }) => (
              <textarea
                id={id}
                rows={5}
                value={newRuleText}
                onChange={(e) => setNewRuleText(e.target.value)}
                dir="ltr"
                className="ds-input font-mono py-2"
              />
            )}
          </Field>
        </div>
      </Drawer>
    </SecurityPageShell>
  )
}
