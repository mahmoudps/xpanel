import { useMemo, useState } from 'react'
import { KeyRound, RefreshCw, ShieldCheck } from 'lucide-react'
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
  type StatusTone,
} from '../../../components/index.ts'
import { apiGet, apiPost, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { reasonLabel, stateLabel } from '../../../lib/state-labels.ts'
import { describeApiError, useSecurityText } from './i18n.ts'
import { HostNoticeCard, SecurityPageShell } from './shared.tsx'
import type { WorkspacePageProps } from './types.ts'

interface ServiceCertificate {
  readonly subject: string
  readonly issuer: string
  readonly names: readonly string[]
  readonly notBefore: string
  readonly notAfter: string
  readonly daysLeft: number
  readonly fingerprint256: string
  readonly chainLength: number
  readonly coversHostname: boolean | null
}

interface CertificateEndpoint {
  readonly id: 'panel' | 'postfix' | 'dovecot' | 'pure-ftpd'
  readonly ports: readonly number[]
  readonly configPath: string | null
  readonly state: 'observed' | 'not-rendered' | 'missing' | 'unavailable'
  readonly reason: string | null
  readonly certPath: string | null
  readonly keyPath: string | null
  readonly keyPresent: boolean | null
  readonly certificate: ServiceCertificate | null
  readonly warnings: readonly string[]
}

interface CertificatesServiceDetail {
  readonly kind: 'certificates'
  readonly observedAt: string
  readonly hostname: string | null
  readonly endpoints: readonly CertificateEndpoint[]
}

interface WebdiskTlsView {
  readonly state: 'default' | 'saved' | 'invalid'
  readonly revision: string
  readonly policy: { readonly protocols: readonly string[]; readonly ciphers: string }
  readonly observation: {
    readonly application: 'applied' | 'drift' | 'no_listener'
    readonly listeners: number
    readonly matching: number
  }
}

interface CertificateWorkspaceResp {
  readonly revision: number
  readonly accounts: readonly { readonly id: string; readonly username: string }[]
  readonly domains: readonly { readonly id: string; readonly accountId: string; readonly name: string }[]
  readonly capabilities: { readonly install: boolean }
}

export function ServiceCertificatesPage(props: WorkspacePageProps) {
  const { locale, text, formatTs, formatNum } = useSecurityText()
  const { pushToast } = useToast()

  const [tab, setTab] = useState<'endpoints' | 'tls'>('endpoints')
  const [saving, setSaving] = useState(false)

  const { data, loading, error, reload: loadData } = useLiveResource(async (signal) => {
    const [detailRes, tlsRes, wsRes] = await Promise.allSettled([
      apiGet<CertificatesServiceDetail>('/api/server/services/certificates', { signal }),
      apiGet<WebdiskTlsView>('/api/server/sec/webdisk-tls', { signal }),
      apiGet<CertificateWorkspaceResp>('/api/certificate-workspace', { signal }),
    ])
    if (tlsRes.status === 'rejected' && detailRes.status === 'rejected') throw tlsRes.reason
    return {
      certsDetail: detailRes.status === 'fulfilled' ? detailRes.value : null,
      webdiskTls: tlsRes.status === 'fulfilled' ? tlsRes.value : null,
      workspace: wsRes.status === 'fulfilled' ? wsRes.value : null,
    }
  })
  const certsDetail = data?.certsDetail ?? null
  const webdiskTls = data?.webdiskTls ?? null
  const workspace = data?.workspace ?? null

  const savedTls = useMemo(
    () =>
      webdiskTls
        ? {
            tls12: webdiskTls.policy.protocols.includes('TLSv1.2'),
            tls13: webdiskTls.policy.protocols.includes('TLSv1.3'),
            ciphers: webdiskTls.policy.ciphers,
            revision: webdiskTls.revision,
          }
        : null,
    [webdiskTls],
  )
  const tlsForm = useLiveForm(savedTls, {
    tls12: true,
    tls13: true,
    ciphers: 'ECDHE+AESGCM:ECDHE+CHACHA20',
    revision: '',
  })
  const { tls12, tls13, ciphers } = tlsForm.values
  const setTls12 = (value: boolean) => tlsForm.set('tls12', value)
  const setTls13 = (value: boolean) => tlsForm.set('tls13', value)
  const setCiphers = (value: string) => tlsForm.set('ciphers', value)

  // Install certificate drawer
  // The revision the install drawer was opened on, so a concurrent change is refused (409)
  const [installOpen, setInstallOpenState] = useState(false)
  const [installRevision, setInstallRevision] = useState<number | null>(null)
  const setInstallOpen = (open: boolean) => {
    if (open) setInstallRevision(workspace?.revision ?? null)
    setInstallOpenState(open)
  }
  const [chosenDomain, setSelectedDomain] = useState('')
  const selectedDomain = chosenDomain || (workspace?.domains[0]?.name ?? '')
  const [fullchainPem, setFullchainPem] = useState('')
  const [privateKeyPem, setPrivateKeyPem] = useState('')

  const tlsStatus = (view: WebdiskTlsView): { readonly tone: StatusTone; readonly label: string } => {
    if (view.state === 'invalid') {
      return { tone: 'warn', label: text('The saved policy is not valid; the default is in use', 'السياسة المحفوظة غير صالحة والافتراضية هي المستخدمة') }
    }
    if (view.observation.application === 'applied') {
      return { tone: 'ok', label: text('Applied on the host', 'مطبّقة على الخادم') }
    }
    return view.observation.application === 'no_listener'
      ? { tone: 'neutral', label: text('No Web Disk or calendar listener', 'لا يوجد منفذ للقرص الشبكي أو التقويم') }
      : { tone: 'warn', label: text('The host differs from this policy', 'حالة الخادم تختلف عن هذه السياسة') }
  }

  const handleSaveTls = async () => {
    if (!webdiskTls) return
    const protocols: string[] = []
    if (tls12) protocols.push('TLSv1.2')
    if (tls13) protocols.push('TLSv1.3')
    if (!protocols.length) {
      pushToast({ tone: 'bad', title: text('Select at least one TLS protocol', 'اختر بروتوكول TLS واحدًا على الأقل') })
      return
    }
    setSaving(true)
    try {
      await apiPut<WebdiskTlsView>('/api/server/sec/webdisk-tls', {
        expectedRevision: tlsForm.values.revision,
        policy: { protocols, ciphers: ciphers.trim() },
      })
      tlsForm.markSaved()
      pushToast({ tone: 'ok', title: text('Web Disk TLS policy applied', 'طُبّقت سياسة TLS للقرص الشبكي') })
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

  const handleInstall = async () => {
    if (!workspace) return
    const domainObj = workspace.domains.find((d) => d.name === selectedDomain)
    const accountObj = domainObj ? workspace.accounts.find((a) => a.id === domainObj.accountId) : null
    if (!domainObj || !accountObj) {
      pushToast({ tone: 'bad', title: text('Select a domain first', 'اختر نطاقًا أولًا') })
      return
    }
    setSaving(true)
    try {
      await apiPost('/api/certificate-workspace/install', {
        username: accountObj.username,
        domain: domainObj.name,
        expectedRevision: installRevision ?? workspace.revision,
        fullchainPem: fullchainPem.trim(),
        privateKeyPem: privateKeyPem.trim(),
      })
      pushToast({
        tone: 'ok',
        title: text('Certificate installed', 'تم تثبيت الشهادة'),
        description: domainObj.name,
      })
      setInstallOpen(false)
      setFullchainPem('')
      setPrivateKeyPem('')
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('Certificate installation failed', 'فشل تثبيت الشهادة'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleRunAutoSsl = async () => {
    setSaving(true)
    try {
      await apiPost('/api/server/ssl/autossl/run', {})
      pushToast({
        tone: 'ok',
        title: text('AutoSSL check triggered', 'تم تشغيل فحص AutoSSL'),
      })
      await loadData()
    } catch (err) {
      pushToast({
        tone: 'bad',
        title: text('AutoSSL failed', 'فشل تشغيل AutoSSL'),
        description: describeApiError(err, locale).message,
      })
    } finally {
      setSaving(false)
    }
  }

  const columns = useMemo<DataTableColumn<CertificateEndpoint>[]>(
    () => [
      {
        id: 'endpoint',
        header: text('Service endpoint', 'نقطة الخدمة'),
        sortValue: (row) => row.id,
        mobileRole: 'primary',
        cell: (row) => (
          <div className="flex flex-col gap-0.5">
            <span className="font-mono font-semibold text-text">
              <Bdi>{row.id}</Bdi>
            </span>
            {row.ports.length > 0 && (
              <span className="text-[12px] text-muted font-mono tabular-nums">
                <Bdi>{row.ports.map((p) => `:${p}`).join(', ')}</Bdi>
              </span>
            )}
          </div>
        ),
      },
      {
        id: 'names',
        header: text('Covered names', 'الأسماء المشمولة'),
        mobileRole: 'secondary',
        cell: (row) =>
          row.certificate ? (
            <span className="font-mono text-[13px] text-text-2">
              <Bdi>{row.certificate.names.join(', ')}</Bdi>
            </span>
          ) : (
            <span className="text-[13px] text-muted">{reasonLabel(locale, row.reason) ?? '—'}</span>
          ),
      },
      {
        id: 'expires',
        header: text('Valid until', 'صالحة حتى'),
        sortValue: (row) => row.certificate?.daysLeft ?? -999,
        cell: (row) =>
          row.certificate ? (
            <div className="flex flex-col gap-0.5">
              <span className="text-[13px] text-text" data-ds-ts="true">
                <Bdi>{formatTs(row.certificate.notAfter)}</Bdi>
              </span>
              <span className="text-[12px] text-muted tabular-nums">
                {text('{days} days remaining', '{days} يوم متبقٍ', { days: formatNum(row.certificate.daysLeft) })}
              </span>
            </div>
          ) : (
            <span className="text-muted">—</span>
          ),
      },
      {
        id: 'state',
        header: text('Status', 'الحالة'),
        sortValue: (row) => row.state,
        mobileRole: 'metric',
        cell: (row) => {
          const hasWarn = row.warnings.length > 0
          const tone: StatusTone =
            row.state === 'observed'
              ? hasWarn
                ? 'warn'
                : 'ok'
              : row.state === 'not-rendered'
                ? 'neutral'
                : 'bad'
          const label =
            row.state === 'observed'
              ? hasWarn
                ? stateLabel(locale, row.warnings[0]!)
                : text('Valid', 'صالحة')
              : stateLabel(locale, row.state)
          return <StatusBadge tone={tone} label={label} />
        },
      },
    ],
    [locale, text, formatTs, formatNum],
  )

  return (
    <SecurityPageShell
      {...props}
      loading={loading}
      error={error}
      onRetry={() => void loadData()}
      primaryAction={{
        label: text('Install certificate', 'تثبيت شهادة'),
        icon: <KeyRound className="size-4" aria-hidden="true" />,
        disabled: !workspace?.capabilities.install || (workspace?.domains.length ?? 0) === 0,
        onClick: () => setInstallOpen(true),
      }}
      secondaryActions={[
        {
          id: 'autossl',
          label: text('Run AutoSSL', 'تشغيل AutoSSL'),
          icon: <ShieldCheck className="size-4" aria-hidden="true" />,
          onSelect: () => void handleRunAutoSsl(),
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
        onValueChange={(next) => setTab(next as 'endpoints' | 'tls')}
        items={[
          {
            value: 'endpoints',
            label: text('Service TLS endpoints', 'نقاط TLS للخدمات'),
            content: certsDetail ? (
              <DataTable
                rows={certsDetail.endpoints}
                columns={columns}
                getRowId={(row) => row.id}
                getRowLabel={(row) => row.id}
                searchPlaceholder={text('Search endpoints...', 'ابحث في نقاط الخدمة...')}
                searchMatcher={(row, q) =>
                  row.id.toLowerCase().includes(q) ||
                  (row.certificate?.names.some((n) => n.toLowerCase().includes(q)) ?? false)
                }
              />
            ) : (
              <HostNoticeCard
                title={text('Service certificate observation unavailable', 'ملاحظة شهادات الخدمات غير متاحة')}
                message={text(
                  'Connect the host agent to inspect live certificates on panel, mail, and FTP listeners.',
                  'قم بتوصيل وكيل المضيف لفحص الشهادات الحية على منافذ اللوحة والبريد وFTP.',
                )}
                onRefresh={() => void loadData()}
              />
            ),
          },
          {
            value: 'tls',
            label: text('TLS protocol & cipher policy', 'سياسة بروتوكولات وتشفير TLS'),
            content: (
              <Card>
                <CardHeader
                  title={text('Web Disk and calendar TLS policy', 'سياسة TLS للقرص الشبكي والتقويم')}
                  subtitle={text(
                    'TLS versions and OpenSSL ciphers of ports 2078 and 2080. The panel ports have their own policy.',
                    'إصدارات TLS وتشفيرات OpenSSL للمنفذين 2078 و2080. لمنافذ اللوحة سياسة مستقلة.',
                  )}
                  actions={webdiskTls && <StatusBadge {...tlsStatus(webdiskTls)} />}
                />
                <CardBody>
                  <div className="ds-form max-w-xl">
                    <LiveFormNotice form={tlsForm} />
                    <Switch checked={tls12} onCheckedChange={setTls12} label="TLSv1.2" />
                    <Switch checked={tls13} onCheckedChange={setTls13} label="TLSv1.3" />
                    <Field label={text('OpenSSL cipher list', 'قائمة تشفير OpenSSL')}>
                      {({ id }) => (
                        <Input
                          id={id}
                          value={ciphers}
                          onChange={(e) => setCiphers(e.target.value)}
                          technicalLtr
                        />
                      )}
                    </Field>
                  </div>
                </CardBody>
                <CardFooter>
                  <Button variant="primary" loading={saving} onClick={() => void handleSaveTls()}>
                    {text('Save policy', 'حفظ السياسة')}
                  </Button>
                </CardFooter>
              </Card>
            ),
          },
        ]}
      />

      <Drawer
        open={installOpen}
        onOpenChange={setInstallOpen}
        title={text('Install certificate', 'تثبيت شهادة')}
        description={text(
          'Upload a PEM fullchain certificate and matching private key for a managed domain.',
          'رفع سلسلة الشهادة الكاملة PEM والمفتاح الخاص المطابق لنطاق مُدار.',
        )}
        footer={
          <>
            <Button variant="secondary" onClick={() => setInstallOpen(false)} disabled={saving}>
              {text('Cancel', 'إلغاء')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleInstall()}>
              {text('Install certificate', 'تثبيت الشهادة')}
            </Button>
          </>
        }
      >
        <div className="ds-form">
          <Field label={text('Target domain', 'النطاق المستهدف')}>
            {({ id }) => (
              <Select
                id={id}
                value={selectedDomain}
                onValueChange={setSelectedDomain}
                options={(workspace?.domains ?? []).map((d) => ({ value: d.name, label: d.name }))}
              />
            )}
          </Field>
          <Field label={text('Fullchain PEM (certificate + chain)', 'سلسلة الشهادة PEM')}>
            {({ id }) => (
              <textarea
                id={id}
                rows={6}
                value={fullchainPem}
                onChange={(e) => setFullchainPem(e.target.value)}
                placeholder="-----BEGIN CERTIFICATE-----"
                dir="ltr"
                className="ds-input font-mono py-2"
              />
            )}
          </Field>
          <Field label={text('Private key PEM', 'المفتاح الخاص PEM')}>
            {({ id }) => (
              <textarea
                id={id}
                rows={6}
                value={privateKeyPem}
                onChange={(e) => setPrivateKeyPem(e.target.value)}
                placeholder={text('Paste PEM private key (PKCS#8 / RSA)', 'ألصق المفتاح الخاص بصيغة PEM (PKCS#8 / RSA)')}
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
