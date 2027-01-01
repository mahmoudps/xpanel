import { useCallback, useMemo, useState } from 'react'
import { Copy, KeyRound, Plus, RefreshCw, Save, Shuffle, Trash2 } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  CodeBlock,
  Columns,
  DataTable,
  Dialog,
  Field,
  Input,
  LiveFormNotice,
  Select,
  StatusBadge,
  Switch,
  Tabs,
  useToast,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { PanelAddress, type PanelBindingView } from './PanelAddress.tsx'
import { FactGrid, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'
import './messages.ts'

type SecListener = 'xpanel' | 'xwhm' | 'xmail'

interface AccessSummaryPayload {
  readonly state: 'read' | 'invalid'
  readonly entrancePath: string | null
  readonly entranceListeners: readonly SecListener[]
  readonly listeners: Record<SecListener, number>
}

interface SecAccessEntry {
  readonly cidr: string
  readonly note: string
}

interface SecPanelAccessResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly policy: { readonly listeners: Record<SecListener, readonly SecAccessEntry[]> } | null
  readonly client: {
    readonly listener: SecListener | null
    readonly address: string | null
    readonly admitted: Record<SecListener, boolean>
  }
  readonly enforcement: 'api_listener' | 'not_connected'
}

interface PanelGateView {
  readonly entrance: { readonly path: string; readonly listeners: readonly SecListener[] } | null
  readonly response: { readonly kind: 'not-found' | 'forbidden' | 'blank' | 'redirect'; readonly url: string | null }
  readonly basicAuth: { readonly username: string; readonly listeners: readonly SecListener[] } | null
  readonly stopped: readonly SecListener[]
}

interface TemporaryLoginRow {
  readonly id: string
  readonly note: string
  readonly issuer: string
  readonly createdAt: string
  readonly expiresAt: string
  readonly usedAt: string | null
  readonly revokedAt: string | null
  readonly state?: string
}

interface PanelAccessResponse {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly gate: PanelGateView | null
  readonly revision: string
  readonly temporaryLogins: readonly TemporaryLoginRow[]
  readonly host: PanelBindingView | null
}

function parseAllowlistLines(raw: string): SecAccessEntry[] {
  return parseLineList(raw).map((line) => {
    const idx = line.indexOf('#')
    if (idx >= 0) {
      return {
        cidr: line.slice(0, idx).trim(),
        note: line.slice(idx + 1).trim().slice(0, 64),
      }
    }
    return { cidr: line, note: '' }
  })
}

function formatAllowlistLines(entries: readonly SecAccessEntry[] | undefined): string {
  return joinLineList(
    (entries ?? []).map((e) => (e.note ? `${e.cidr} # ${e.note}` : e.cidr)),
  )
}

export function PanelAccessPage(props: WorkspacePageProps) {
  const { locale, t, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'allowlist' | 'gate' | 'temporary' | 'address'>('allowlist')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, reload: loadData } = useLiveResource(async (signal) => {
    const [sumRes, secRes, gateRes] = await Promise.allSettled([
      apiGet<AccessSummaryPayload>('/api/server/security/access-summary', { signal }),
      apiGet<SecPanelAccessResponse>('/api/server/sec/panel-access', { signal }),
      apiGet<PanelAccessResponse>('/api/server/panel-access', { signal }),
    ])
    if (secRes.status === 'rejected' && gateRes.status === 'rejected') throw secRes.reason
    return {
      summary: sumRes.status === 'fulfilled' ? sumRes.value : null,
      secAccess: secRes.status === 'fulfilled' ? secRes.value : null,
      panelGate: gateRes.status === 'fulfilled' ? gateRes.value : null,
    }
  })
  const summary = data?.summary ?? null
  const secAccess = data?.secAccess ?? null
  const panelGate = data?.panelGate ?? null

  // Allowlist state per listener
  const savedAllowlists = useMemo(
    () =>
      secAccess
        ? {
            xwhm: secAccess.policy ? formatAllowlistLines(secAccess.policy.listeners.xwhm) : '',
            xpanel: secAccess.policy ? formatAllowlistLines(secAccess.policy.listeners.xpanel) : '',
            xmail: secAccess.policy ? formatAllowlistLines(secAccess.policy.listeners.xmail) : '',
            revision: secAccess.revision,
          }
        : null,
    [secAccess],
  )
  const allowlistForm = useLiveForm(savedAllowlists, { xwhm: '', xpanel: '', xmail: '', revision: '' })
  const { xwhm: allowXwhm, xpanel: allowXpanel, xmail: allowXmail } = allowlistForm.values
  const setAllowXwhm = (value: string) => allowlistForm.set('xwhm', value)
  const setAllowXpanel = (value: string) => allowlistForm.set('xpanel', value)
  const setAllowXmail = (value: string) => allowlistForm.set('xmail', value)

  // Gate state
  const savedGate = useMemo(() => {
    if (!panelGate) return null
    const g = panelGate.gate
    return {
      entranceEnabled: Boolean(g?.entrance),
      entrancePath: g?.entrance?.path ?? '',
      entranceListeners: g?.entrance?.listeners.length ? [...g.entrance.listeners] : (['xwhm'] as SecListener[]),
      responseKind: g?.response.kind ?? 'not-found',
      responseUrl: g?.response.url ?? '',
      basicAuthEnabled: Boolean(g?.basicAuth),
      basicUsername: g?.basicAuth?.username ?? 'gateadmin',
      basicListeners: g?.basicAuth?.listeners.length ? [...g.basicAuth.listeners] : (['xwhm'] as SecListener[]),
      stopXpanel: g?.stopped.includes('xpanel') ?? false,
      stopXmail: g?.stopped.includes('xmail') ?? false,
      revision: panelGate.revision,
    }
  }, [panelGate])
  const gateForm = useLiveForm(savedGate, {
    entranceEnabled: false,
    entrancePath: '',
    entranceListeners: ['xwhm'] as SecListener[],
    responseKind: 'not-found' as 'not-found' | 'forbidden' | 'blank' | 'redirect',
    responseUrl: '',
    basicAuthEnabled: false,
    basicUsername: 'gateadmin',
    basicListeners: ['xwhm'] as SecListener[],
    stopXpanel: false,
    stopXmail: false,
    revision: '',
  })
  const {
    entranceEnabled,
    entrancePath,
    entranceListeners,
    responseKind,
    responseUrl,
    basicAuthEnabled,
    basicUsername,
    basicListeners,
    stopXpanel,
    stopXmail,
  } = gateForm.values
  const setEntranceEnabled = (value: boolean) => gateForm.set('entranceEnabled', value)
  const setEntrancePath = (value: string) => gateForm.set('entrancePath', value)
  const setEntranceListeners = (value: SecListener[]) => gateForm.set('entranceListeners', value)
  const setResponseKind = (value: 'not-found' | 'forbidden' | 'blank' | 'redirect') =>
    gateForm.set('responseKind', value)
  const setResponseUrl = (value: string) => gateForm.set('responseUrl', value)
  const setBasicAuthEnabled = (value: boolean) => gateForm.set('basicAuthEnabled', value)
  const setBasicUsername = (value: string) => gateForm.set('basicUsername', value)
  const setBasicListeners = (value: SecListener[]) => gateForm.set('basicListeners', value)
  const setStopXpanel = (value: boolean) => gateForm.set('stopXpanel', value)
  const setStopXmail = (value: boolean) => gateForm.set('stopXmail', value)
  // Write-only: never seeded from the server, cleared after each successful gate save.
  const [basicPassword, setBasicPassword] = useState('')

  // Temporary login modal
  const [tempOpen, setTempOpen] = useState(false)
  const [keysOpen, setKeysOpen] = useState(false)
  const [tempNote, setTempNote] = useState('')
  const [tempMinutes, setTempMinutes] = useState('60')
  const [issuedUrl, setIssuedUrl] = useState<string | null>(null)

  const handleSaveAllowlists = async () => {
    if (!secAccess) return
    setSaving(true)
    try {
      await apiPut('/api/server/sec/panel-access', {
        expectedRevision: allowlistForm.values.revision,
        policy: {
          listeners: {
            xwhm: parseAllowlistLines(allowXwhm),
            xpanel: parseAllowlistLines(allowXpanel),
            xmail: parseAllowlistLines(allowXmail),
          },
        },
      })
      allowlistForm.markSaved()
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.panelAccess.panelIpAllowlistsSaved'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.panelAccess.allowlistRefused'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleGenerateEntrance = async () => {
    try {
      const res = await apiPost<{ path: string }>('/api/server/panel-access/entrance', {})
      setEntrancePath(res.path)
      setEntranceEnabled(true)
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.panelAccess.couldNotGeneratePath'),
        description: describeApiError(err, locale).message,
      })
    }
  }

  const handleSaveGate = async () => {
    if (!panelGate) return
    setSaving(true)
    try {
      const stopped: SecListener[] = []
      if (stopXpanel) stopped.push('xpanel')
      if (stopXmail) stopped.push('xmail')

      await apiPut('/api/server/panel-access/gate', {
        expectedRevision: gateForm.values.revision,
        entrance: entranceEnabled
          ? { path: entrancePath.trim(), listeners: entranceListeners }
          : null,
        response: {
          kind: responseKind,
          url: responseKind === 'redirect' ? responseUrl.trim() : null,
        },
        basicAuth: basicAuthEnabled
          ? {
              username: basicUsername.trim(),
              password: basicPassword || null,
              listeners: basicListeners,
            }
          : null,
        stopped,
      })
      gateForm.markSaved()
      pushToast({
        tone: 'ok',
        title: t('xwhmSecurity.panelAccess.accessGateEntranceUpdated'),
      })
      setBasicPassword('')
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.panelAccess.gateUpdateRefused'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleCreateTemporaryLogin = async () => {
    setSaving(true)
    try {
      const res = await apiPost<TemporaryLoginRow & { url: string }>('/api/server/panel-access/temporary-logins', {
        note: tempNote.trim() || t('xwhmSecurity.panelAccess.supportSession'),
        lifetimeMinutes: Number(tempMinutes),
      })
      setIssuedUrl(res.url)
      setTempNote('')
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: t('xwhmSecurity.panelAccess.couldNotIssueLink'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRevokeTemp = useCallback(
    async (id: string) => {
      setSaving(true)
      try {
        await apiDelete(`/api/server/panel-access/temporary-logins/${encodeURIComponent(id)}`)
        pushToast({ tone: 'ok', title: t('xwhmSecurity.panelAccess.temporaryLinkRevoked') })
        await loadData()
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: t('xwhmSecurity.panelAccess.revokeFailed'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, t, pushToast, loadData],
  )

  const toggleListener = (
    list: SecListener[],
    setList: (next: SecListener[]) => void,
    target: SecListener,
  ) => {
    setList(
      list.includes(target)
        ? list.length > 1
          ? list.filter((item) => item !== target)
          : list
        : [...list, target],
    )
  }

  const tempColumns = useMemo<DataTableColumn<TemporaryLoginRow>[]>(
    () => [
      {
        id: 'note',
        header: t('xwhmSecurity.panelAccess.noteIssuer'),
        sortValue: (row) => row.note,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-semibold text-text">{row.note || '—'}</span>
            <span className="text-[12px] text-muted">{row.issuer}</span>
          </div>
        ),
      },
      {
        id: 'expiresAt',
        header: t('xwhmSecurity.panelAccess.expires'),
        sortValue: (row) => row.expiresAt,
        mobileRole: 'secondary',
        cell: (row) => (
          <span className="text-[13px] text-text-2" data-ds-ts="true">
            <Bdi>{formatTs(row.expiresAt)}</Bdi>
          </span>
        ),
      },
      {
        id: 'status',
        header: t('xwhmSecurity.common.state'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.revokedAt ? 'bad' : row.usedAt ? 'info' : 'ok'}
            label={
              row.revokedAt
                ? t('xwhmSecurity.panelAccess.revoked')
                : row.usedAt
                  ? t('xwhmSecurity.panelAccess.used')
                  : t('common.active')
            }
          />
        ),
      },
    ],
    [t, formatTs],
  )

  const tempActions: readonly RowAction<TemporaryLoginRow>[] = [
    {
      id: 'revoke',
      action: (row) => !row.revokedAt && (
        <Button
          variant="ghost"
          size="sm"
          disabled={saving}
          aria-label={t('xwhmSecurity.panelAccess.revokeLink')}
          onClick={() => void handleRevokeTemp(row.id)}
        >
          <Trash2 className="size-4 text-bad" aria-hidden="true" />
        </Button>
      ),
    },
  ]

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        summary ? (
          <StatusBadge
            tone={summary.state === 'read' ? 'ok' : 'bad'}
            label={
              summary.entrancePath
                ? t('xwhmSecurity.panelAccess.secretEntranceActive')
                : t('xwhmSecurity.panelAccess.countAllowlistRules', {
                    count: formatNum(summary.listeners.xpanel + summary.listeners.xwhm + summary.listeners.xmail),
                  })
            }
          />
        ) : undefined
      }
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={(tab === 'allowlist' || tab === 'gate') ? {
        label: t('xwhmSecurity.common.saveChanges'),
        icon: <Save className="size-4" aria-hidden="true" />,
        disabled: saving,
        onClick: () => void (tab === 'gate' ? handleSaveGate() : handleSaveAllowlists()),
      } : undefined}
      secondaryActions={[
        {
          id: 'temp-login',
          label: t('xwhmSecurity.panelAccess.createTemporaryLoginLink'),
          icon: <KeyRound className="size-4" aria-hidden="true" />,
          onSelect: () => {
            setIssuedUrl(null)
            setTempOpen(true)
          },
        },
        {
          id: 'keys',
          label: t('xwhmSecurity.panelAccess.changeKeys'),
          icon: <Shuffle className="size-4" aria-hidden="true" />,
          onSelect: () => setKeysOpen(true),
        },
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
        onValueChange={(next) => setTab(next as 'allowlist' | 'gate' | 'temporary' | 'address')}
        items={[
          {
            value: 'allowlist',
            label: t('xwhmSecurity.panelAccess.ipAllowlists'),
            content: (
              <div className="space-y-6">
                {summary && secAccess && (
                  <FactGrid
                    items={[
                      {
                        id: 'client-ip',
                        label: t('xwhmSecurity.panelAccess.currentIp'),
                        value: secAccess.client.address ?? '—',
                        technical: true,
                      },
                      {
                        id: 'enforcement',
                        label: t('xwhmSecurity.panelAccess.listenerEnforcement'),
                        value:
                          secAccess.enforcement === 'api_listener'
                            ? t('xwhmSecurity.panelAccess.activeApiIngress')
                            : t('xwhmSecurity.panelAccess.notConnected'),
                      },
                      {
                        id: 'counts',
                        label: t('xwhmSecurity.panelAccess.allowlistRulesXwhmXpanelXmail'),
                        value: `${formatNum(summary.listeners.xwhm)} / ${formatNum(summary.listeners.xpanel)} / ${formatNum(summary.listeners.xmail)}`,
                        technical: true,
                      },
                      {
                        id: 'entrance',
                        label: t('xwhmSecurity.panelAccess.secretEntrance'),
                        value: summary.entrancePath ? `/${summary.entrancePath}` : t('xwhmSecurity.panelAccess.noneStandardLogin'),
                        technical: Boolean(summary.entrancePath),
                      },
                    ]}
                  />
                )}

                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.panelAccess.perlistenerIpAllowlists')}
                    subtitle={t('xwhmSecurity.panelAccess.leaveListEmptyKeepPanel')}
                  />
                  <CardBody>
                    <LiveFormNotice form={allowlistForm} className="mb-4" />
                    <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
                      <ListTextareaField
                        label={t('xwhmSecurity.panelAccess.xwhm2087Allowlist')}
                        value={allowXwhm}
                        onChange={setAllowXwhm}
                        placeholder="203.0.113.0/24 # Office"
                        rows={5}
                      />
                      <ListTextareaField
                        label={t('xwhmSecurity.panelAccess.xpanel2083Allowlist')}
                        value={allowXpanel}
                        onChange={setAllowXpanel}
                        placeholder="198.51.100.10 # VPN"
                        rows={5}
                      />
                      <ListTextareaField
                        label={t('xwhmSecurity.panelAccess.xmail2096Allowlist')}
                        value={allowXmail}
                        onChange={setAllowXmail}
                        placeholder="192.0.2.0/24"
                        rows={5}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveAllowlists()}>
                      {t('xwhmSecurity.panelAccess.saveIpAllowlists')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'gate',
            label: t('xwhmSecurity.panelAccess.secretEntranceBasicAuthGate'),
            content: (
              <Columns>
                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.panelAccess.secretSecurityEntrance')}
                    subtitle={t('xwhmSecurity.panelAccess.requireCustomSecretPathSegment')}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <LiveFormNotice form={gateForm} />
                      <Switch
                        checked={entranceEnabled}
                        onCheckedChange={setEntranceEnabled}
                        label={t('xwhmSecurity.panelAccess.requireSecretEntrancePath')}
                      />
                      <div className="flex flex-wrap items-end gap-2">
                        <Field
                          label={t('xwhmSecurity.panelAccess.entrancePathSegment')}
                          className="flex-1 min-w-[200px]"
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              value={entrancePath}
                              onChange={(e) => setEntrancePath(e.target.value)}
                              disabled={!entranceEnabled}
                              placeholder="gate-9f3k2m"
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Button
                          variant="secondary"
                          leadingIcon={<Shuffle className="size-4" aria-hidden="true" />}
                          onClick={() => void handleGenerateEntrance()}
                        >
                          {t('xwhmSecurity.panelAccess.generate')}
                        </Button>
                      </div>
                      <div className="flex flex-wrap gap-2">
                        {(['xwhm', 'xpanel', 'xmail'] as const).map((l) => (
                          <Button
                            key={l}
                            variant={entranceListeners.includes(l) ? 'primary' : 'secondary'}
                            size="sm"
                            aria-pressed={entranceListeners.includes(l)}
                            disabled={!entranceEnabled}
                            onClick={() => toggleListener(entranceListeners, setEntranceListeners, l)}
                          >
                            {l}
                          </Button>
                        ))}
                      </div>
                      <Field label={t('xwhmSecurity.panelAccess.unauthenticatedGateResponse')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={responseKind}
                            onValueChange={(v) => setResponseKind(v as typeof responseKind)}
                            options={[
                              { value: 'not-found', label: t('xwhmSecurity.panelAccess.404NotFound') },
                              { value: 'forbidden', label: t('xwhmSecurity.common.403Forbidden') },
                              { value: 'blank', label: t('xwhmSecurity.panelAccess.blankPage') },
                              { value: 'redirect', label: t('xwhmSecurity.panelAccess.redirectHttpsUrl') },
                            ]}
                          />
                        )}
                      </Field>
                      {responseKind === 'redirect' && (
                        <Field label={t('xwhmSecurity.panelAccess.redirectHttpsUrlLabel')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              value={responseUrl}
                              onChange={(e) => setResponseUrl(e.target.value)}
                              placeholder="https://example.com"
                              technicalLtr
                            />
                          )}
                        </Field>
                      )}
                    </div>
                  </CardBody>
                </Card>

                <Card>
                  <CardHeader
                    title={t('xwhmSecurity.panelAccess.basicAuthGateListenerControl')}
                    subtitle={t('xwhmSecurity.panelAccess.addExtraHttpBasicAuthentication')}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <Switch
                        checked={basicAuthEnabled}
                        onCheckedChange={setBasicAuthEnabled}
                        label={t('xwhmSecurity.panelAccess.enableHttpBasicAuthGate')}
                      />
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={t('xwhmSecurity.panelAccess.basicAuthUsername')}>
                          {({ id }) => (
                            <Input
                              id={id}
                              value={basicUsername}
                              onChange={(e) => setBasicUsername(e.target.value)}
                              disabled={!basicAuthEnabled}
                              technicalLtr
                            />
                          )}
                        </Field>
                        <Field
                          label={t('xwhmSecurity.panelAccess.basicAuthPassword')}
                          hint={t('xwhmSecurity.panelAccess.leaveBlankKeepExistingPassword')}
                        >
                          {({ id }) => (
                            <Input
                              id={id}
                              type="password"
                              value={basicPassword}
                              onChange={(e) => setBasicPassword(e.target.value)}
                              disabled={!basicAuthEnabled}
                              autoComplete="new-password"
                              onGenerate={setBasicPassword}
                            />
                          )}
                        </Field>
                      </div>
                      <div className="flex flex-wrap gap-2">
                        {(['xwhm', 'xpanel', 'xmail'] as const).map((l) => (
                          <Button
                            key={l}
                            variant={basicListeners.includes(l) ? 'primary' : 'secondary'}
                            size="sm"
                            aria-pressed={basicListeners.includes(l)}
                            disabled={!basicAuthEnabled}
                            onClick={() => toggleListener(basicListeners, setBasicListeners, l)}
                          >
                            {l}
                          </Button>
                        ))}
                      </div>
                      <div className="border-t border-line pt-4 space-y-2">
                        <Switch
                          checked={stopXpanel}
                          onCheckedChange={setStopXpanel}
                          label={t('xwhmSecurity.panelAccess.pauseXpanel2083PublicSignin')}
                        />
                        <Switch
                          checked={stopXmail}
                          onCheckedChange={setStopXmail}
                          label={t('xwhmSecurity.panelAccess.pauseXmail2096PublicSignin')}
                        />
                      </div>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveGate()}>
                      {t('xwhmSecurity.panelAccess.saveGateSettings')}
                    </Button>
                  </CardFooter>
                </Card>
              </Columns>
            ),
          },
          {
            value: 'address',
            label: t('xwhmSecurity.panelAccess.addressPorts'),
            content: <PanelAddress host={panelGate?.host ?? null} onChanged={loadData} />,
          },
          {
            value: 'temporary',
            label: t('xwhmSecurity.panelAccess.temporaryLoginLinksCount', {
              count: formatNum(panelGate?.temporaryLogins.length ?? 0),
            }),
            content: (
              <DataTable
                rows={panelGate?.temporaryLogins ?? []}
                columns={tempColumns}
                rowActions={tempActions}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.note || row.id}
                searchPlaceholder={t('xwhmSecurity.panelAccess.searchTemporaryLinks')}
                searchMatcher={(row, q) => row.note.toLowerCase().includes(q) || row.issuer.toLowerCase().includes(q)}
                toolbarExtra={
                  <Button
                    variant="primary"
                    size="sm"
                    leadingIcon={<Plus className="size-3.5" aria-hidden="true" />}
                    onClick={() => {
                      setIssuedUrl(null)
                      setTempOpen(true)
                    }}
                  >
                    {t('xwhmSecurity.panelAccess.issueTemporaryLink')}
                  </Button>
                }
              />
            ),
          },
        ]}
      />

      <Dialog
        open={tempOpen}
        onOpenChange={setTempOpen}
        title={t('xwhmSecurity.panelAccess.issueTemporaryRootSigninLink')}
        description={t('xwhmSecurity.panelAccess.singleuseTimelimitedAccessLinkAudited')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setTempOpen(false)}>
              {t('common.close')}
            </Button>
            {!issuedUrl && (
              <Button variant="primary" loading={saving} onClick={() => void handleCreateTemporaryLogin()}>
                {t('xwhmSecurity.panelAccess.issueLink')}
              </Button>
            )}
          </>
        }
      >
        {issuedUrl ? (
          <div className="space-y-3">
            <p className="text-[13px] text-text-2">
              {t('xwhmSecurity.panelAccess.copyLinkNowShownOnly')}
            </p>
            <div className="flex items-center gap-2 rounded-control border border-line bg-subtle p-3">
              <span className="font-mono text-[12px] text-text break-all flex-1">
                <Bdi>{issuedUrl}</Bdi>
              </span>
              <Button
                variant="secondary"
                size="sm"
                leadingIcon={<Copy className="size-3.5" aria-hidden="true" />}
                onClick={() => {
                  void navigator.clipboard?.writeText(issuedUrl)
                  pushToast({ tone: 'ok', title: t('xwhmSecurity.panelAccess.linkCopied') })
                }}
              >
                {t('xwhmSecurity.panelAccess.copy')}
              </Button>
            </div>
          </div>
        ) : (
          <div className="ds-form">
            <Field label={t('xwhmSecurity.panelAccess.sessionNote')}>
              {({ id }) => (
                <Input
                  id={id}
                  value={tempNote}
                  onChange={(e) => setTempNote(e.target.value)}
                  placeholder={t('xwhmSecurity.panelAccess.vendorDiagnostics')}
                />
              )}
            </Field>
            <Field label={t('xwhmSecurity.panelAccess.lifetimeMinutes51440')}>
              {({ id }) => (
                <Input
                  id={id}
                  type="number"
                  min={5}
                  max={1440}
                  value={tempMinutes}
                  onChange={(e) => setTempMinutes(e.target.value)}
                  technicalLtr
                />
              )}
            </Field>
          </div>
        )}
      </Dialog>
      <Dialog open={keysOpen} onOpenChange={setKeysOpen} title={t('xwhmSecurity.panelAccess.changeKeys')} description={t('xwhmSecurity.panelAccess.changeKeysWhen')}
        footer={<Button variant="secondary" onClick={() => setKeysOpen(false)}>{t('common.close')}</Button>}>
        <div className="ds-form">
          <p className="text-[14px] leading-(--ds-lh-14)">{t('xwhmSecurity.panelAccess.changeKeysEffect')}</p>
          <CodeBlock code="xpanel-ctl keys change --apply --yes" />
          <p className="text-[13px] leading-(--ds-lh-13) text-text-2">{t('xwhmSecurity.panelAccess.changeKeysBackups')}</p>
        </div>
      </Dialog>
    </SecurityPageShell>
  )
}
