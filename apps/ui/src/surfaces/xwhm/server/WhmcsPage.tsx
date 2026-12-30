import { Download, KeyRound, RefreshCw, Save, ShoppingBag } from 'lucide-react'
import { useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CodeBlock,
  Columns,
  ConfirmDialog,
  DataTable,
  DateCell,
  Dialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Skeleton,
  StatStrip,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut, readIfAllowed } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import {
  extractErrorInfo,
  formatCount,
  formatTimestamp,
  parseCommaOrLineList,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { stateLabel } from '../../../lib/state-labels.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface WhmcsPlan {
  readonly id: string
  readonly name: string
  readonly accounts?: number
}

interface WhmcsResponse {
  readonly state: string
  readonly settings: {
    readonly enabled: boolean
    readonly whmcsUrl: string
    readonly allowedAddresses: readonly string[]
    readonly planMap: Record<string, string>
  }
  readonly apiIdentifier: string
  readonly token: { readonly hint: string; readonly createdAt: string } | null
  readonly updatedAt: string | null
  readonly revision: string
  readonly plans: readonly WhmcsPlan[]
  readonly secret?: string
}

interface WhmcsActivityRow {
  readonly at: string
  readonly action: string
  readonly username: string
  readonly result: string
  readonly reason: string | null
  readonly ip: string | null
}

export default function WhmcsPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()

  const { data: loaded, loading, error: loadError, reload: loadAll } = useLiveResource(async (signal) => {
    const [whmcsRes, actRes] = await Promise.all([
      apiGet<WhmcsResponse>('/api/server/panel/whmcs', { signal }),
      readIfAllowed(apiGet<{ entries: readonly WhmcsActivityRow[] }>('/api/server/panel/whmcs/activity', { signal }), { entries: [] }),
    ])
    return { whmcs: whmcsRes, activity: actRes.entries }
  })
  const data = loaded?.whmcs ?? null
  const activity = loaded?.activity ?? []
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedSettings = useMemo(
    () =>
      data
        ? {
            enabled: data.settings.enabled,
            whmcsUrl: data.settings.whmcsUrl,
            allowedIpsText: data.settings.allowedAddresses.join('\n'),
            planMapText: JSON.stringify(data.settings.planMap, null, 2),
            revision: data.revision,
          }
        : null,
    [data],
  )
  const settingsForm = useLiveForm(savedSettings, {
    enabled: false,
    whmcsUrl: '',
    allowedIpsText: '',
    planMapText: '{}',
    revision: '',
  })
  const { enabled, whmcsUrl, allowedIpsText, planMapText } = settingsForm.values
  const setEnabled = (value: boolean) => settingsForm.set('enabled', value)
  const setWhmcsUrl = (value: string) => settingsForm.set('whmcsUrl', value)
  const setAllowedIpsText = (value: string) => settingsForm.set('allowedIpsText', value)
  const setPlanMapText = (value: string) => settingsForm.set('planMapText', value)

  const [tab, setTab] = useState('configuration')
  const [saving, setSaving] = useState(false)
  const [rotateConfirmOpen, setRotateConfirmOpen] = useState(false)
  const [revealedToken, setRevealedToken] = useState<string | null>(null)

  const handleSave = async () => {
    if (!data) return
    let parsedPlanMap: Record<string, string>
    try {
      const obj = JSON.parse(planMapText || '{}') as unknown
      if (!obj || typeof obj !== 'object' || Array.isArray(obj)) throw new Error('invalid')
      parsedPlanMap = obj as Record<string, string>
    } catch {
      pushToast({
        tone: 'bad',
        title: translate(locale, 'xwhmServer.whmcs.planMapMustValidJson'),
      })
      return
    }

    setSaving(true)
    try {
      await apiPut<WhmcsResponse>('/api/server/panel/whmcs', {
        enabled,
        whmcsUrl: whmcsUrl.trim(),
        allowedAddresses: parseCommaOrLineList(allowedIpsText),
        planMap: parsedPlanMap,
        expectedRevision: settingsForm.values.revision,
      })
      settingsForm.markSaved()
      await loadAll()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.whmcs.whmcsProvisioningSettingsSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.whmcs.failedSaveWhmcsSettings'),
        description: parsed.message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRotateToken = async () => {
    if (!data) return
    const res = await apiPost<WhmcsResponse>('/api/server/panel/whmcs/token', {
      expectedRevision: data.revision,
    })
    await loadAll()
    if (res.secret) {
      setRevealedToken(res.secret)
    }
    pushToast({
      tone: 'ok',
      title: translate(locale, 'xwhmServer.whmcs.provisioningTokenRotated'),
    })
  }

  // The first token replaces nothing; a new one cuts WHMCS off until it is entered there.
  const requestToken = async () => {
    if (data?.token) {
      setRotateConfirmOpen(true)
      return
    }
    try {
      await handleRotateToken()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: translate(locale, 'xwhmServer.whmcs.couldNotIssueToken'), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    }
  }

  const activityColumns = useMemo<DataTableColumn<WhmcsActivityRow>[]>(
    () => [
      {
        id: 'action',
        header: translate(locale, 'xwhmServer.whmcs.action'),
        mobileRole: 'primary',
        cell: (row) => (
          <div>
            <div className="font-medium">{row.action}</div>
            <div className="font-mono text-[12px] text-text-2"><Bdi>{row.username}</Bdi></div>
          </div>
        ),
      },
      {
        id: 'result',
        header: translate(locale, 'xwhmServer.common.result'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.result === 'ok' || row.result === 'succeeded' ? 'ok' : 'bad'}
            label={stateLabel(locale, row.result)}
          />
        ),
      },
      {
        id: 'ip',
        header: translate(locale, 'xwhmServer.whmcs.sourceIp'),
        mobileRole: 'secondary',
        cell: (row) => <span className="font-mono text-[13px]"><Bdi>{row.ip ?? '—'}</Bdi></span>,
      },
      {
        id: 'at',
        header: translate(locale, 'xwhmServer.common.time'),
        sortValue: (row) => row.at,
        cell: (row) => <DateCell>{formatTimestamp(row.at, locale)}</DateCell>,
      },
    ],
    [locale],
  )

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={tab === 'configuration' ? {
          label: translate(locale, 'xwhmServer.whmcs.saveWhmcsSettings'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSave(),
          disabled: loading || saving || !data,
        } : undefined}
        secondaryActions={[
          {
            id: 'rotate-token',
            label: translate(locale, 'xwhmServer.whmcs.issueRotateApiToken'),
            icon: <KeyRound className="size-4" />,
            onSelect: () => void requestToken(),
            disabled: loading || !data,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadAll(),
          },
        ]}
      />

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={loadAll}
        />
      ) : (
        <div className="space-y-6">
          <StatStrip
            items={[
              {
                id: 'status',
                label: translate(locale, 'xwhmServer.whmcs.provisioningStatus'),
                value: enabled ? translate(locale, 'xwhmServer.whmcs.enabled') : translate(locale, 'xwhmServer.common.disabled'),
                badge: {
                  tone: enabled ? 'ok' : 'neutral',
                  label: enabled ? translate(locale, 'common.active') : translate(locale, 'xwhmServer.whmcs.off'),
                },
              },
              {
                id: 'endpoint',
                label: translate(locale, 'xwhmServer.whmcs.provisioningEndpoint'),
                value: <Bdi className="block wrap-anywhere font-mono text-sm">/api/integrations/whmcs</Bdi>,
              },
              {
                id: 'token-hint',
                label: translate(locale, 'xwhmServer.whmcs.activeToken'),
                value: data?.token?.hint ? <Bdi className="font-mono text-sm">{data.token.hint}</Bdi> : translate(locale, 'xwhmServer.whmcs.notIssued'),
                helper: data?.token?.createdAt ? formatTimestamp(data.token.createdAt, locale) : undefined,
              },
              {
                id: 'plans-count',
                label: translate(locale, 'xwhmServer.whmcs.hostingPlansAvailable'),
                value: formatCount(data?.plans.length ?? 0, locale),
              },
            ]}
          />

          <Tabs
            value={tab}
            onValueChange={setTab}
            items={[
              {
                value: 'configuration',
                label: translate(locale, 'xwhmServer.whmcs.provisioningConfiguration'),
                content: (
                  <Columns split="8:4">
                    <Card>
                      <CardHeader
                        title={translate(locale, 'xwhmServer.whmcs.billingProvisioningIntegration')}
                        actions={<ShoppingBag className="size-4 text-text-2" />}
                      />
                      <CardBody className="grid grid-cols-1 items-start gap-4 sm:grid-cols-2">
                        <LiveFormNotice form={settingsForm} className="sm:col-span-2" />
                        <Switch
                          checked={enabled}
                          onCheckedChange={setEnabled}
                          label={translate(locale, 'xwhmServer.whmcs.enableWhmcsProvisioningApi')}
                        />

                        <Field label={translate(locale, 'xwhmServer.whmcs.whmcsPortalUrl')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              type="url"
                              technicalLtr
                              value={whmcsUrl}
                              onChange={(e) => setWhmcsUrl(e.target.value)}
                              placeholder="https://billing.example.com"
                            />
                          )}
                        </Field>

                        <Field
                          label={translate(locale, 'xwhmServer.whmcs.allowedBillingServerIpCidr')}
                          hint={translate(locale, 'xwhmServer.whmcs.allowedAddressesHint')}
                        >
                          {({ id, describedBy }) => (
                            <textarea
                              id={id}
                              aria-describedby={describedBy}
                              rows={6}
                              dir="ltr"
                              value={allowedIpsText}
                              onChange={(e) => setAllowedIpsText(e.target.value)}
                              className="ds-input font-mono"
                            />
                          )}
                        </Field>

                        <Field
                          label={translate(locale, 'xwhmServer.whmcs.whmcsPackageXpanelPlanMapping')}
                          hint={translate(locale, 'xwhmServer.whmcs.planMapHint')}
                        >
                          {({ id, describedBy }) => (
                            <textarea
                              id={id}
                              aria-describedby={describedBy}
                              rows={6}
                              dir="ltr"
                              value={planMapText}
                              onChange={(e) => setPlanMapText(e.target.value)}
                              className="ds-input font-mono text-[12px]"
                            />
                          )}
                        </Field>
                      </CardBody>
                      <CardFooter>
                        <Button
                          variant="primary"
                          leadingIcon={<Save className="size-4" />}
                          loading={saving}
                          onClick={() => void handleSave()}
                        >
                          {translate(locale, 'xwhmServer.whmcs.saveWhmcsSettings')}
                        </Button>
                      </CardFooter>
                    </Card>

                    <Card>
                      <CardHeader title={translate(locale, 'xwhmServer.whmcs.credentials')} />
                      <CardBody className="space-y-4 text-[14px]">
                        <div className="grid min-w-0 gap-2 wrap-anywhere">
                          <span className="text-text-2">{translate(locale, 'xwhmServer.whmcs.apiIdentifier')}</span>
                          <span className="font-mono"><Bdi>{data?.apiIdentifier ?? '—'}</Bdi></span>
                        </div>
                        <div className="grid min-w-0 gap-2 wrap-anywhere">
                          <span className="text-text-2">{translate(locale, 'xwhmServer.whmcs.provisioningPath')}</span>
                          <span className="font-mono text-[13px]"><Bdi>/api/integrations/whmcs</Bdi></span>
                        </div>
                        <div className="grid min-w-0 gap-2 wrap-anywhere">
                          <span className="text-text-2">{translate(locale, 'xwhmServer.whmcs.tokenHint')}</span>
                          <span className="font-mono"><Bdi>{data?.token?.hint ?? '—'}</Bdi></span>
                        </div>
                      </CardBody>
                      <CardFooter className="flex flex-wrap items-center gap-2">
                        <Button
                          variant="secondary"
                          leadingIcon={<KeyRound className="size-4" />}
                          onClick={() => void requestToken()}
                        >
                          {translate(locale, 'xwhmServer.whmcs.rotateToken')}
                        </Button>
                      </CardFooter>
                    </Card>
                  </Columns>
                ),
              },
              {
                value: 'installation',
                label: translate(locale, 'xwhmServer.whmcs.installation'),
                content: (
                  <Card>
                    <CardHeader
                      title={translate(locale, 'xwhmServer.whmcs.moduleInstallation')}
                      actions={
                        <a href="/api/server/panel/whmcs/module" download="xpanel-whmcs-module.tar.gz" className="ds-btn ds-btn--primary">
                          <Download className="size-4" />
                          {translate(locale, 'xwhmServer.whmcs.downloadModule')}
                        </a>
                      }
                    />
                    <CardBody>
                      <ol className="list-decimal space-y-6 ps-6 text-[14px] leading-[22px]">
                        <li className="space-y-2">
                          <p>{translate(locale, 'xwhmServer.whmcs.stepUnpack')}</p>
                          <CodeBlock title={translate(locale, 'xwhmServer.whmcs.unpackCommand')} code="tar -xzf xpanel-whmcs-module.tar.gz -C /path/to/whmcs" />
                        </li>
                        <li>{translate(locale, 'xwhmServer.whmcs.stepAllow')}</li>
                        <li className="space-y-2">
                          <p>{translate(locale, 'xwhmServer.whmcs.stepServer')}</p>
                          <CodeBlock title={translate(locale, 'xwhmServer.whmcs.panelHostname')} code={window.location.hostname} />
                        </li>
                        <li>{translate(locale, 'xwhmServer.whmcs.stepProduct')}</li>
                        <li className="space-y-2">
                          <p>{translate(locale, 'xwhmServer.whmcs.stepMove')}</p>
                          <CodeBlock
                            title={translate(locale, 'xwhmServer.whmcs.lookCommand')}
                            code="php modules/servers/xpanel/move-services.php --from=OLD_SERVER_ID --to=XPANEL_SERVER_ID --map=OLD_PRODUCT_ID:NEW_PRODUCT_ID"
                          />
                        </li>
                      </ol>
                    </CardBody>
                  </Card>
                ),
              },
              {
                value: 'activity',
                label: translate(locale, 'xwhmServer.whmcs.provisioningActivityLog'),
                content: (
                  <DataTable
                    rows={[...activity]}
                    columns={activityColumns}
                    getRowId={(r) => `${r.at}:${r.action}:${r.username}:${r.result}`}
                    getRowLabel={(r) => `${r.action} ${r.username}`}
                    searchable
                    emptyTitle={translate(locale, 'xwhmServer.whmcs.noWhmcsProvisioningCallsLogged')}
                    emptyDescription={translate(locale, 'xwhmServer.whmcs.callsAppearHere')}
                  />
                ),
              },
            ]}
          />
        </div>
      )}

      <ConfirmDialog
        reversible={false}
        open={rotateConfirmOpen}
        onOpenChange={setRotateConfirmOpen}
        title={translate(locale, 'xwhmServer.whmcs.rotateWhmcsProvisioningToken')}
        description={translate(locale, 'xwhmServer.whmcs.whmcsCannotReachServerUntil')}
        targetLabel={data?.token?.hint ?? ''}
        confirmLabel={translate(locale, 'xwhmServer.whmcs.generateToken')}
        destructive
        onConfirm={handleRotateToken}
      />

      <Dialog
        open={revealedToken !== null}
        onOpenChange={(open) => {
          if (!open) setRevealedToken(null)
        }}
        title={translate(locale, 'xwhmServer.whmcs.whmcsProvisioningTokenIssued')}
        footer={
          <Button variant="primary" onClick={() => setRevealedToken(null)}>
            {t('common.close')}
          </Button>
        }
      >
        <div className="space-y-3 text-[14px]">
          <p className="text-text-2">
            {translate(locale, 'xwhmServer.whmcs.copyTokenWhmcsXpanelServer')}
          </p>
          <CodeBlock title={translate(locale, 'xwhmServer.whmcs.token')} wrap code={revealedToken ?? ''} />
        </div>
      </Dialog>
    </div>
  )
}
