import { useCallback, useMemo, useState } from 'react'
import { Plus, RefreshCw, Rocket, Save, Trash2 } from 'lucide-react'
import { useNavigate } from 'react-router'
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
  RunningBadge,
  runningState,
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
import { WafVendors } from './WafVendors.tsx'
import './messages.ts'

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
  readonly modsecurity: { readonly state: 'verified' | 'off' | 'host_gated'; readonly message?: string } | null
  readonly crs: { readonly dir: string | null; readonly version: string | null }
  readonly active: { readonly lists: boolean | null; readonly modsecurity: boolean | null; readonly engine: RuleEngine | null }
}

type RuleEngine = 'On' | 'DetectionOnly'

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
    readonly engine: RuleEngine
    readonly deployedEngine: RuleEngine
    readonly staged: readonly WafRuleItem[]
    readonly deployed: readonly WafRuleItem[]
  } | null
}

export function WafPage(props: WorkspacePageProps) {
  const { locale, t, formatNum } = useSecurityText()
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const [tab, setTab] = useState<'policy' | 'rules' | 'vendors'>('policy')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, reload: loadData } = useLiveResource(async (signal) => {
    const [wafR, rulesR] = await Promise.allSettled([
      apiGet<WafResponse>('/api/server/sec/waf', { signal }),
      apiGet<WafRulesResponse>('/api/server/sec/waf-rules', { signal }),
    ])
    if (wafR.status === 'rejected') throw wafR.reason
    return {
      wafResp: wafR.value,
      rulesResp: rulesR.status === 'fulfilled' ? rulesR.value : null,
    }
  })
  const wafResp = data?.wafResp ?? null
  const rulesResp = data?.rulesResp ?? null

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
    () => (rulesResp ? { engine: rulesResp.policy?.engine ?? ('DetectionOnly' as const) } : null),
    [rulesResp],
  )
  const engineForm = useLiveForm(savedEngine, { engine: 'DetectionOnly' as RuleEngine })
  const ruleEngine = engineForm.values.engine
  const setRuleEngine = (value: RuleEngine) => engineForm.set('engine', value)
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
        title: t('xwhmSecurity.waf.wafPolicySaved'),
        description: rec.label,
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.common.saveFailed'),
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
        title: t('xwhmSecurity.waf.ruleStagedDeployActivate'),
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.waf.ruleInvalid'),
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
        pushToast({ tone: 'ok', title: t('xwhmSecurity.waf.ruleRemovedStagedSet') })
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: t('xwhmSecurity.common.removeFailed'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [rulesResp, ruleEngine, markEngineSaved, locale, t, pushToast, loadData],
  )

  const handleDeployRules = async () => {
    if (!rulesResp?.policy) return
    setSaving(true)
    try {
      // The mode shown beside this button is part of what it deploys.
      const draft = await apiPut<WafRulesResponse>('/api/server/sec/waf-rules', {
        expectedRevision: rulesResp.revision,
        policy: { ...rulesResp.policy, engine: ruleEngine },
      })
      markEngineSaved()
      const res = await apiPost<WafRulesResponse & { reconcile?: string }>('/api/server/sec/waf-rules/deploy', {
        expectedRevision: draft.revision,
      })
      await loadData()
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.waf.wafRulesDeployed'),
        description: describeReconcile(res.reconcile ?? 'requested', locale).label,
      })
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.waf.deploymentRefused'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const ruleColumns = useMemo<DataTableColumn<WafRuleItem>[]>(
    () => [
      {
        id: 'id',
        header: t('xwhmSecurity.waf.ruleId'),
        numeric: true,
        sortValue: (row) => row.id,
        mobileRole: 'primary',
        cell: (row) => (
          <span className="font-mono font-semibold text-text">
            <Bdi>{String(row.id)}</Bdi>
          </span>
        ),
      },
      {
        id: 'note',
        header: t('xwhmSecurity.waf.ruleNoteDirective'),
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
        header: t('xwhmSecurity.common.state'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.enabled ? 'ok' : 'neutral'}
            label={row.enabled ? t('common.enabled') : t('common.disabled')}
          />
        ),
      },
      {
        id: 'actions',
        header: t('xwhmSecurity.common.actions'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) => (
          <div className="flex justify-end">
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              aria-label={t('xwhmSecurity.common.removeRule')}
              onClick={() => void handleRemoveRule(row.id)}
            >
              <Trash2 className="size-4 text-bad" aria-hidden="true" />
            </Button>
          </div>
        ),
      },
    ],
    [t, saving, handleRemoveRule],
  )

  const obs = wafResp?.observation
  // Why the engine cannot run; turning the saved choice off stays possible.
  const gated = obs?.modsecurity?.state === 'host_gated' ? obs.modsecurity.message : undefined

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        wafResp?.policy ? (
          <RunningBadge
            state={runningState(wafResp.policy.modsecurity, obs?.active.modsecurity)}
            running={t('xwhmSecurity.waf.modsecurityActive')}
            off={t('xwhmSecurity.waf.modsecurityOff')}
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={tab === 'policy' ? {
        label: t('xwhmSecurity.common.reviewApply'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving || !wafResp,
        onClick: () => void handleSaveWaf(),
      } : undefined}
      secondaryActions={[
        {
          id: 'refresh',
          label: t('common.refresh'),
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
            label: t('xwhmSecurity.waf.wafRateLimits'),
            content: (
              <div className="space-y-6">
                {obs && (
                  <FactGrid
                    columns={4}
                    items={[
                      {
                        id: 'modsecurity',
                        label: 'ModSecurity',
                        value: gated
                          ? (
                              <span className="flex flex-wrap items-center gap-2">
                                {gated}
                                <Button size="sm" variant="secondary" onClick={() => navigate('/whm/software/catalog')}>
                                  {t('xwhmSecurity.common.install')}
                                </Button>
                              </span>
                            )
                          : obs.active.modsecurity ? t('xwhmSecurity.waf.running') : t('xwhmSecurity.common.off'),
                      },
                      {
                        id: 'mode',
                        label: t('xwhmSecurity.waf.mode'),
                        value: !obs.active.modsecurity || obs.active.engine === null
                          ? '—'
                          : obs.active.engine === 'On' ? t('xwhmSecurity.waf.blocksRequests') : t('xwhmSecurity.waf.detectsOnly'),
                      },
                      {
                        id: 'crs',
                        label: t('xwhmSecurity.waf.owaspRulesVersion'),
                        value: obs.crs.version ?? '—',
                        technical: true,
                      },
                      {
                        id: 'lists',
                        label: t('xwhmSecurity.waf.blocklists'),
                        value: obs.active.lists ? t('xwhmSecurity.waf.active') : t('xwhmSecurity.waf.notApplied'),
                      },
                    ]}
                  />
                )}

                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.waf.edgeWafRequestFiltering')}
                    subtitle={t('xwhmSecurity.waf.configureModsecurityEnforcementPeripRequest')}
                  />
                  <CardBody>
                    <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                      <div className="ds-form">
                        <LiveFormNotice form={wafForm} />
                        <Switch
                          checked={modsecurity}
                          onCheckedChange={setModsecurity}
                          label={t('xwhmSecurity.waf.enableModsecurityWafEngine')}
                          description={gated && (wafResp?.policy?.modsecurity
                            ? t('xwhmSecurity.waf.savedOnNotRunning', { reason: gated })
                            : gated)}
                          disabled={Boolean(gated) && !modsecurity}
                        />
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                          <Field label={t('xwhmSecurity.waf.requestsSecondPerIp')}>
                            {({ id }) => (
                              <Input
                                id={id}
                                type="number"
                                value={reqPerSec}
                                onChange={(e) => setReqPerSec(e.target.value)}
                                placeholder={t('xwhmSecurity.waf.unlimited')}
                                technicalLtr
                              />
                            )}
                          </Field>
                          <Field label={t('xwhmSecurity.waf.burstQueue')}>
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
                          <Field label={t('xwhmSecurity.waf.maxRequestBodyMib')}>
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
                          <Field label={t('xwhmSecurity.waf.deniedHttpStatus')}>
                            {({ id }) => (
                              <Select
                                id={id}
                                value={deniedResponse}
                                onValueChange={(v) => setDeniedResponse(v as '403' | '444')}
                                options={[
                                  { value: '403', label: t('xwhmSecurity.common.403Forbidden') },
                                  { value: '444', label: t('xwhmSecurity.waf.444DropConnection') },
                                ]}
                              />
                            )}
                          </Field>
                        </div>
                      </div>

                      <div className="ds-form">
                        <ListTextareaField
                          label={t('xwhmSecurity.waf.deniedIpAddressesCidrsOne')}
                          value={denyIpsText}
                          onChange={setDenyIpsText}
                          rows={3}
                        />
                        <ListTextareaField
                          label={t('xwhmSecurity.waf.deniedPathPatternsOnePer')}
                          value={denyPathsText}
                          onChange={setDenyPathsText}
                          rows={3}
                        />
                        <ListTextareaField
                          label={t('xwhmSecurity.waf.deniedUseragentPatternsOnePer')}
                          value={denyUaText}
                          onChange={setDenyUaText}
                          rows={3}
                        />
                      </div>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveWaf()}>
                      {t('xwhmSecurity.common.reviewApply')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'rules',
            label: t('xwhmSecurity.waf.customModsecurityRulesCount', {
              count: formatNum(rulesResp?.policy?.staged.length ?? 0),
            }),
            content: (
              <DataTable
                rows={rulesResp?.policy?.staged ?? []}
                columns={ruleColumns}
                getRowId={(row) => String(row.id)}
                getRowLabel={(row) => `${row.id} ${row.note}`}
                searchPlaceholder={t('xwhmSecurity.waf.searchRules')}
                searchMatcher={(row, q) =>
                  String(row.id).includes(q) || row.note.toLowerCase().includes(q)
                }
                toolbarExtra={
                  <div className="flex flex-wrap items-center gap-2">
                    <Select
                      value={ruleEngine}
                      onValueChange={(v) => setRuleEngine(v as RuleEngine)}
                      ariaLabel={t('xwhmSecurity.waf.ruleEngineMode')}
                      options={[
                        { value: 'DetectionOnly', label: t('xwhmSecurity.waf.detectOnly') },
                        { value: 'On', label: t('xwhmSecurity.waf.blockRequests') },
                      ]}
                    />
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<Plus className="size-3.5" aria-hidden="true" />}
                      onClick={() => setAddRuleOpen(true)}
                    >
                      {t('xwhmSecurity.waf.stageRule')}
                    </Button>
                    <Button
                      variant="primary"
                      size="sm"
                      leadingIcon={<Rocket className="size-3.5" aria-hidden="true" />}
                      loading={saving}
                      onClick={() => void handleDeployRules()}
                    >
                      {t('xwhmSecurity.waf.deployRules')}
                    </Button>
                  </div>
                }
                emptyTitle={t('xwhmSecurity.waf.noCustomModsecurityRulesStaged')}
                emptyDescription={t('xwhmSecurity.waf.stageCustomSecruleDirectivesValidate')}
              />
            ),
          },
          {
            value: 'vendors',
            label: t('xwhmSecurity.waf.ruleVendors'),
            content: <WafVendors />,
          },
        ]}
      />

      <Drawer
        open={addRuleOpen}
        onOpenChange={setAddRuleOpen}
        title={t('xwhmSecurity.waf.stageCustomModsecurityRule')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setAddRuleOpen(false)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleAddRule()}>
              {t('xwhmSecurity.waf.stageRuleButton')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={t('xwhmSecurity.waf.ruleId199999')}>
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
          <Field label={t('xwhmSecurity.waf.descriptionNote')}>
            {({ id }) => (
              <Input
                id={id}
                value={newRuleNote}
                onChange={(e) => setNewRuleNote(e.target.value)}
                placeholder={t('xwhmSecurity.waf.blockXssQueryPattern')}
              />
            )}
          </Field>
          <Field label={t('xwhmSecurity.waf.secruleDirective')}>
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
