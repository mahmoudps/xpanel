import { useCallback, useMemo, useState } from 'react'
import { Copy, KeyRound, Plus, RefreshCw, Save, Shuffle, Trash2 } from 'lucide-react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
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
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { PanelAddress, type PanelBindingView } from './PanelAddress.tsx'
import { FactGrid, joinLineList, ListTextareaField, parseLineList, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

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
  const { locale, text, formatTs, formatNum } = useSecurityText()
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
        title: text('Panel IP allowlists saved', 'تم حفظ قوائم السماح للوحة'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Allowlist refused', 'تم رفض قائمة السماح'),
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
        title: text('Could not generate path', 'تعذر توليد المسار'),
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
        title: text('Access gate & entrance updated', 'تم تحديث بوابة الدخول والمدخل السري'),
      })
      setBasicPassword('')
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Gate update refused', 'تم رفض تحديث البوابة'),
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
        note: tempNote.trim() || text('Support session', 'جلسة دعم'),
        lifetimeMinutes: Number(tempMinutes),
      })
      setIssuedUrl(res.url)
      setTempNote('')
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Could not issue link', 'تعذر إصدار الرابط'),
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
        pushToast({ tone: 'ok', title: text('Temporary link revoked', 'تم إبطال الرابط المؤقت') })
        await loadData()
      } catch (err) {
        pushToast({
          tone: 'bad',
          title: text('Revoke failed', 'فشل الإبطال'),
          description: describeApiError(err, locale).message,
        })
      } finally {
        setSaving(false)
      }
    },
    [locale, text, pushToast, loadData],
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
        header: text('Note / issuer', 'الوصف / المُصدر'),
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
        header: text('Expires at', 'ينتهي في'),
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
        header: text('State', 'الحالة'),
        mobileRole: 'metric',
        cell: (row) => (
          <StatusBadge
            tone={row.revokedAt ? 'bad' : row.usedAt ? 'info' : 'ok'}
            label={
              row.revokedAt
                ? text('Revoked', 'مُبطل')
                : row.usedAt
                  ? text('Used', 'مُستخدم')
                  : text('Active', 'نشط')
            }
          />
        ),
      },
      {
        id: 'actions',
        header: text('Actions', 'الإجراءات'),
        align: 'end',
        mobileRole: 'actions',
        cell: (row) =>
          !row.revokedAt ? (
            <div className="flex justify-end">
              <Button
                variant="ghost"
                size="sm"
                disabled={saving}
                aria-label={text('Revoke link', 'إبطال الرابط')}
                onClick={() => void handleRevokeTemp(row.id)}
              >
                <Trash2 className="size-4 text-bad" aria-hidden="true" />
              </Button>
            </div>
          ) : null,
      },
    ],
    [text, formatTs, saving, handleRevokeTemp],
  )

  return (
    <SecurityPageShell
      {...props}
      statusPill={
        summary ? (
          <StatusBadge
            tone={summary.state === 'read' ? 'ok' : 'bad'}
            label={
              summary.entrancePath
                ? text('Secret entrance active', 'المدخل السري نشط')
                : text('{count} allowlist rules', '{count} قاعدة سماح', {
                    count: formatNum(summary.listeners.xpanel + summary.listeners.xwhm + summary.listeners.xmail),
                  })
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
        disabled: saving,
        onClick: () => void (tab === 'gate' ? handleSaveGate() : handleSaveAllowlists()),
      }}
      secondaryActions={[
        {
          id: 'temp-login',
          label: text('Create temporary login link', 'إنشاء رابط دخول مؤقت'),
          icon: <KeyRound className="size-4" aria-hidden="true" />,
          onSelect: () => {
            setIssuedUrl(null)
            setTempOpen(true)
          },
        },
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
        onValueChange={(next) => setTab(next as 'allowlist' | 'gate' | 'temporary' | 'address')}
        items={[
          {
            value: 'allowlist',
            label: text('IP allowlists', 'قوائم السماح لعناوين IP'),
            content: (
              <div className="space-y-6">
                {summary && secAccess && (
                  <FactGrid
                    columns={4}
                    items={[
                      {
                        id: 'client-ip',
                        label: text('Your current IP', 'عنوان IP الحالي الخاص بك'),
                        value: secAccess.client.address ?? '—',
                        technical: true,
                      },
                      {
                        id: 'enforcement',
                        label: text('Listener enforcement', 'إنفاذ المنفذ'),
                        value:
                          secAccess.enforcement === 'api_listener'
                            ? text('Active on API ingress', 'نشط على منفذ الدخول')
                            : text('Not connected', 'غير متصل'),
                      },
                      {
                        id: 'counts',
                        label: text('Allowlist rules (xWHM / xPanel / xMail)', 'قواعد السماح'),
                        value: `${formatNum(summary.listeners.xwhm)} / ${formatNum(summary.listeners.xpanel)} / ${formatNum(summary.listeners.xmail)}`,
                        technical: true,
                      },
                      {
                        id: 'entrance',
                        label: text('Secret entrance', 'المدخل السري'),
                        value: summary.entrancePath ? `/${summary.entrancePath}` : text('None (standard /login)', 'لا يوجد (/login الافتراضي)'),
                        technical: Boolean(summary.entrancePath),
                      },
                    ]}
                  />
                )}

                <Card>
                  <CardHeader
                    title={text('Per-listener IP allowlists', 'قوائم السماح لكل لوحة')}
                    subtitle={text(
                      'Leave a list empty to keep that panel open. Adding entries blocks unlisted IPs while protecting your current session from lockout.',
                      'اترك القائمة فارغة لإبقاء اللوحة مفتوحة. إضافة عناوين يحظر ما عداها مع حماية جلستك الحالية من الإغلاق.',
                    )}
                  />
                  <CardBody>
                    <LiveFormNotice form={allowlistForm} className="mb-4" />
                    <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
                      <ListTextareaField
                        label={text('xWHM (:2087) allowlist', 'قائمة سماح xWHM (:2087)')}
                        value={allowXwhm}
                        onChange={setAllowXwhm}
                        placeholder="203.0.113.0/24 # Office"
                        rows={5}
                      />
                      <ListTextareaField
                        label={text('xPanel (:2083) allowlist', 'قائمة سماح xPanel (:2083)')}
                        value={allowXpanel}
                        onChange={setAllowXpanel}
                        placeholder="198.51.100.10 # VPN"
                        rows={5}
                      />
                      <ListTextareaField
                        label={text('xMail (:2096) allowlist', 'قائمة سماح xMail (:2096)')}
                        value={allowXmail}
                        onChange={setAllowXmail}
                        placeholder="192.0.2.0/24"
                        rows={5}
                      />
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveAllowlists()}>
                      {text('Save IP allowlists', 'حفظ قوائم السماح')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'gate',
            label: text('Secret entrance & Basic Auth gate', 'المدخل السري وبوابة المصادقة الأساسية'),
            content: (
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                <Card>
                  <CardHeader
                    title={text('Secret security entrance', 'المدخل الأمني السري')}
                    subtitle={text(
                      'Require a custom secret path segment (min 8 chars with a digit) before showing the sign-in screen.',
                      'يتطلب مسارًا سريًا مخصصًا (8 أحرف على الأقل مع رقم) قبل عرض شاشة تسجيل الدخول.',
                    )}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <LiveFormNotice form={gateForm} />
                      <Switch
                        checked={entranceEnabled}
                        onCheckedChange={setEntranceEnabled}
                        label={text('Require secret entrance path', 'تفعيل مسار المدخل السري')}
                      />
                      <div className="flex flex-wrap items-end gap-2">
                        <Field
                          label={text('Entrance path segment', 'مقطع مسار المدخل')}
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
                          {text('Generate', 'توليد')}
                        </Button>
                      </div>
                      <div className="flex flex-wrap gap-2">
                        {(['xwhm', 'xpanel', 'xmail'] as const).map((l) => (
                          <Button
                            key={l}
                            variant={entranceListeners.includes(l) ? 'primary' : 'secondary'}
                            size="sm"
                            disabled={!entranceEnabled}
                            onClick={() => toggleListener(entranceListeners, setEntranceListeners, l)}
                          >
                            {l}
                          </Button>
                        ))}
                      </div>
                      <Field label={text('Unauthenticated gate response', 'استجابة الرفض عند عدم التصريح')}>
                        {({ id }) => (
                          <Select
                            id={id}
                            value={responseKind}
                            onValueChange={(v) => setResponseKind(v as typeof responseKind)}
                            options={[
                              { value: 'not-found', label: text('404 Not Found', '404 Not Found (غير موجود)') },
                              { value: 'forbidden', label: text('403 Forbidden', '403 Forbidden (وصول ممنوع)') },
                              { value: 'blank', label: text('Blank page', 'صفحة فارغة') },
                              { value: 'redirect', label: text('Redirect to HTTPS URL', 'إعادة توجيه إلى HTTPS') },
                            ]}
                          />
                        )}
                      </Field>
                      {responseKind === 'redirect' && (
                        <Field label={text('Redirect HTTPS URL', 'رابط إعادة التوجيه HTTPS')}>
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
                    title={text('Basic Auth gate & listener control', 'بوابة Basic Auth والتحكم بالمنافذ')}
                    subtitle={text(
                      'Add an extra HTTP Basic Authentication prompt or pause xPanel/xMail listeners.',
                      'إضافة طبقة مصادقة HTTP Basic Auth أو إيقاف منفذي xPanel وxMail مؤقتًا.',
                    )}
                  />
                  <CardBody>
                    <div className="ds-form">
                      <Switch
                        checked={basicAuthEnabled}
                        onCheckedChange={setBasicAuthEnabled}
                        label={text('Enable HTTP Basic Auth gate', 'تفعيل بوابة HTTP Basic Auth')}
                      />
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                        <Field label={text('Basic Auth username', 'اسم مستخدم Basic Auth')}>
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
                          label={text('Basic Auth password', 'كلمة مرور Basic Auth')}
                          hint={text('Leave blank to keep existing password.', 'اتركه فارغًا للإبقاء على كلمة المرور الحالية.')}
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
                          label={text('Pause xPanel (:2083) public sign-in', 'إيقاف تسجيل الدخول في xPanel (:2083)')}
                        />
                        <Switch
                          checked={stopXmail}
                          onCheckedChange={setStopXmail}
                          label={text('Pause xMail (:2096) public sign-in', 'إيقاف تسجيل الدخول في xMail (:2096)')}
                        />
                      </div>
                    </div>
                  </CardBody>
                  <CardFooter>
                    <Button variant="primary" loading={saving} onClick={() => void handleSaveGate()}>
                      {text('Save gate settings', 'حفظ إعدادات البوابة')}
                    </Button>
                  </CardFooter>
                </Card>
              </div>
            ),
          },
          {
            value: 'address',
            label: text('Address and ports', 'العنوان والمنافذ'),
            content: <PanelAddress host={panelGate?.host ?? null} onChanged={loadData} />,
          },
          {
            value: 'temporary',
            label: text('Temporary login links ({count})', 'روابط الدخول المؤقتة ({count})', {
              count: formatNum(panelGate?.temporaryLogins.length ?? 0),
            }),
            content: (
              <DataTable
                rows={panelGate?.temporaryLogins ?? []}
                columns={tempColumns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.note || row.id}
                searchPlaceholder={text('Search temporary links...', 'ابحث في الروابط المؤقتة...')}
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
                    {text('Issue temporary link', 'إصدار رابط مؤقت')}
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
        title={text('Issue temporary root sign-in link', 'إصدار رابط دخول مؤقت للوحة')}
        description={text(
          'Single-use time-limited access link audited on every action.',
          'رابط وصول مؤقت لمرة واحدة يتم تدقيق جميع إجراءاته.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setTempOpen(false)}>
              {text('Close', 'إغلاق')}
            </Button>
            {!issuedUrl && (
              <Button variant="primary" loading={saving} onClick={() => void handleCreateTemporaryLogin()}>
                {text('Issue link', 'إصدار الرابط')}
              </Button>
            )}
          </>
        }
      >
        {issuedUrl ? (
          <div className="space-y-3">
            <p className="text-[13px] text-text-2">
              {text('Copy this link now; it is shown only once.', 'انسخ هذا الرابط الآن؛ يُعرض لمرة واحدة فقط.')}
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
                  pushToast({ tone: 'ok', title: text('Link copied', 'تم نسخ الرابط') })
                }}
              >
                {text('Copy', 'نسخ')}
              </Button>
            </div>
          </div>
        ) : (
          <div className="ds-form">
            <Field label={text('Session note', 'وصف الجلسة')}>
              {({ id }) => (
                <Input
                  id={id}
                  value={tempNote}
                  onChange={(e) => setTempNote(e.target.value)}
                  placeholder={text('Vendor diagnostics', 'تشخيص الدعم الفني')}
                />
              )}
            </Field>
            <Field label={text('Lifetime (minutes, 5-1440)', 'مدة الصلاحية (بالدقائق، 5-1440)')}>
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
    </SecurityPageShell>
  )
}
