import { Pencil, RefreshCw, Save } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  Bdi,
  Button,
  DataTable,
  Drawer,
  ErrorState,
  Field,
  LiveReadState,
  PageHeader,
  Select,
  StatusBadge,
  TableSkeleton,
  useToast,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet, apiPatch } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  bi,
  buildBreadcrumbs,
  extractErrorMessage,
  type ResellerRecord,
  type ServerIpRecord,
  type WorkspacePageProps,
} from './shared.tsx'

export default function ResellerIpsNameserversPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [resellers, setResellers] = useState<readonly ResellerRecord[]>([])
  const [ipPool, setIpPool] = useState<readonly ServerIpRecord[]>([])

  const [editing, setEditing] = useState<ResellerRecord | null>(null)
  const [sharedIp, setSharedIp] = useState<string>('')
  const [delegatedIpsText, setDelegatedIpsText] = useState('')
  const [nameserversText, setNameserversText] = useState('')
  const [saving, setSaving] = useState(false)

  const load = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const [resRes, ipRes] = await Promise.all([
        apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers'),
        apiGet<{ ips: readonly ServerIpRecord[] }>('/api/ips'),
      ])
      setResellers(resRes.resellers ?? [])
      setIpPool(ipRes.ips ?? [])
    } catch (err) {
      setError(extractErrorMessage(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void load()
  }, [load])

  const openEditor = useCallback((r: ResellerRecord) => {
    setEditing(r)
    setSharedIp(r.sharedIp ?? '')
    setDelegatedIpsText(r.delegatedIps.join('\n'))
    setNameserversText(r.nameservers.join('\n'))
  }, [])

  const handleSave = async () => {
    if (!editing || !isRoot || saving) return
    const delegatedIps = delegatedIpsText
      .split(/\r?\n/)
      .map(s => s.trim())
      .filter(Boolean)
    const nameservers = nameserversText
      .split(/\r?\n/)
      .map(s => s.trim())
      .filter(Boolean)

    setSaving(true)
    try {
      await apiPatch(`/api/resellers/${editing.id}`, {
        sharedIp: sharedIp || null,
        delegatedIps,
        nameservers,
      })
      setEditing(null)
      pushToast({
        title: bi(locale, 'Reseller IPs & nameservers saved', 'تم حفظ عناوين IP وخوادم الأسماء'),
        description: editing.username,
        tone: 'ok',
      })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: bi(locale, 'Save failed', 'تعذر الحفظ'),
        description: info.message,
        tone: info.unknownOutcome ? 'warn' : 'bad',
      })
    } finally {
      setSaving(false)
    }
  }

  const sharedIpOptions = useMemo(() => {
    const shared = ipPool.filter(ip => ip.version === 4 && ip.role === 'shared' && !ip.reserved)
    return [
      { value: '__default__', label: bi(locale, 'Server default', 'افتراضي الخادم') },
      ...shared.map(ip => ({ value: ip.address, label: ip.address })),
    ]
  }, [ipPool, locale])

  const columns = useMemo<DataTableColumn<ResellerRecord>[]>(() => [
    {
      id: 'username',
      header: bi(locale, 'Reseller', 'الموزع'),
      sortValue: r => r.username,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.username}</Bdi></span>,
    },
    {
      id: 'sharedIp',
      header: bi(locale, 'Main shared IP', 'عنوان IP المشترك'),
      mobileRole: 'secondary',
      cell: r => (
        <span className="font-mono text-[13px]">
          {r.sharedIp ? <Bdi>{r.sharedIp}</Bdi> : bi(locale, 'Server default', 'افتراضي الخادم')}
        </span>
      ),
    },
    {
      id: 'delegatedIps',
      header: bi(locale, 'Delegated IPs', 'عناوين IP المفوضة'),
      cell: r => r.delegatedIps.length > 0 ? (
        <div className="flex flex-wrap gap-1">
          {r.delegatedIps.map(ip => (
            <span key={ip} className="font-mono text-[12px] px-2 py-0.5 rounded-pill bg-subtle border border-line">
              <Bdi>{ip}</Bdi>
            </span>
          ))}
        </div>
      ) : t('common.none'),
    },
    {
      id: 'nameservers',
      header: bi(locale, 'Nameservers', 'خوادم الأسماء'),
      mobileRole: 'metric',
      cell: r => r.nameservers.length > 0 ? (
        <div className="space-y-0.5 font-mono text-[12px]">
          {r.nameservers.map(ns => (
            <div key={ns}><Bdi>{ns}</Bdi></div>
          ))}
        </div>
      ) : t('common.none'),
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: r => isRoot ? (
        <Button variant="secondary" size="sm" leadingIcon={<Pencil className="size-3.5" />} onClick={() => openEditor(r)}>
          {t('common.edit')}
        </Button>
      ) : (
        <StatusBadge tone="neutral" label={bi(locale, 'Read only', 'للقراءة فقط')} />
      ),
    },
  ], [locale, t, isRoot, openEditor])

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={buildBreadcrumbs(surface, sectionTitle, pageTitle, page.route)}
        statusPill={<LiveReadState state={page.disposition ?? 'verified'} />}
        primaryAction={isRoot && resellers.length > 0 ? {
          label: bi(locale, 'Review & apply', 'مراجعة وتطبيق'),
          icon: <Save className="size-4" />,
          onClick: () => {
            if (resellers[0]) openEditor(resellers[0])
          },
        } : undefined}
      />

      {error && <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => void load()} />}

      {loading ? (
        <TableSkeleton rows={5} columns={4} />
      ) : (
        <DataTable
          rows={resellers}
          columns={columns}
          getRowId={r => r.id}
          getRowLabel={r => r.username}
          searchable
          toolbarExtra={
            <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
              {t('common.refresh')}
            </Button>
          }
          emptyTitle={bi(locale, 'No resellers found', 'لا يوجد موزعون')}
          emptyDescription={bi(locale, 'Reseller IP delegations and custom nameservers will appear here.', 'سيظهر هنا تفويض عناوين IP وخوادم الأسماء للموزعين.')}
        />
      )}

      <Drawer
        open={editing !== null}
        onOpenChange={(open) => { if (!open) setEditing(null) }}
        title={editing ? editing.username : ''}
        description={bi(locale, 'Configure shared IP, delegated IP pool, and default nameservers.', 'اضبط عنوان IP المشترك وعناوين IP المفوضة وخوادم الأسماء الافتراضية.')}
        footer={
          <>
            <Button variant="secondary" onClick={() => setEditing(null)} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button variant="primary" loading={saving} onClick={() => void handleSave()}>
              {t('common.apply')}
            </Button>
          </>
        }
      >
        {editing && (
          <div className="ds-form">
            <Field label={bi(locale, 'Shared IP for new accounts', 'عنوان IP المشترك للحسابات الجديدة')}>
              {({ id }) => (
                <Select
                  id={id}
                  value={sharedIp || '__default__'}
                  onValueChange={v => setSharedIp(v === '__default__' ? '' : v)}
                  options={sharedIpOptions}
                />
              )}
            </Field>
            <Field
              label={bi(locale, 'Delegated IP addresses (one per line)', 'عناوين IP المفوضة (عنوان في كل سطر)')}
              hint={bi(locale, 'IPv4 or IPv6 addresses this reseller may assign to accounts.', 'عناوين IPv4 أو IPv6 التي يحق للموزع تعيينها للحسابات.')}
            >
              {({ id, describedBy }) => (
                <textarea
                  id={id}
                  aria-describedby={describedBy}
                  dir="ltr"
                  rows={4}
                  value={delegatedIpsText}
                  onChange={e => setDelegatedIpsText(e.target.value)}
                  className="ds-input font-mono text-[13px]"
                />
              )}
            </Field>
            <Field
              label={bi(locale, 'Nameservers (one per line)', 'خوادم الأسماء (خادم في كل سطر)')}
              hint={bi(locale, 'Used for new zones created by this reseller.', 'تُستخدم للمناطق الجديدة التي ينشئها هذا الموزع.')}
            >
              {({ id, describedBy }) => (
                <textarea
                  id={id}
                  aria-describedby={describedBy}
                  dir="ltr"
                  rows={4}
                  value={nameserversText}
                  onChange={e => setNameserversText(e.target.value)}
                  className="ds-input font-mono text-[13px]"
                />
              )}
            </Field>
          </div>
        )}
      </Drawer>
    </div>
  )
}
