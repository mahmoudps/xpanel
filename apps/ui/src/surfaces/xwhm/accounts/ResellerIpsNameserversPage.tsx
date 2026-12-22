import { Pencil, RefreshCw, Save } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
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
  type RowAction,
} from '../../../components/index.ts'
import { apiGet, apiPatch } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import {
  buildBreadcrumbs,
  extractErrorMessage,
  type ResellerRecord,
  type ServerIpRecord,
  type WorkspacePageProps,
} from './shared.tsx'
import './messages.ts'

export default function ResellerIpsNameserversPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { principal } = useAuth()
  const { pushToast } = useToast()

  const isRoot = principal?.kind === 'root'

  const { data, loading, error: loadError, reload: load } = useLiveResource(async (signal) => {
    const [resRes, ipRes] = await Promise.all([
      apiGet<{ resellers: readonly ResellerRecord[] }>('/api/resellers', { signal }),
      apiGet<{ ips: readonly ServerIpRecord[] }>('/api/ips', { signal }),
    ])
    return { resellers: resRes.resellers ?? [], ipPool: ipRes.ips ?? [] }
  })
  const resellers: readonly ResellerRecord[] = data?.resellers ?? []
  const ipPool: readonly ServerIpRecord[] = data?.ipPool ?? []
  const error = useMemo(() => (loadError ? extractErrorMessage(loadError, locale) : null), [loadError, locale])

  const [editing, setEditing] = useState<ResellerRecord | null>(null)
  const [sharedIp, setSharedIp] = useState<string>('')
  const [delegatedIpsText, setDelegatedIpsText] = useState('')
  const [nameserversText, setNameserversText] = useState('')
  const [saving, setSaving] = useState(false)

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
        title: translate(locale, 'xwhmAccounts.resellerIpsNameservers.resellerIpsNameserversSaved'),
        description: editing.username,
        tone: 'ok',
      })
      await load()
    } catch (err) {
      const info = extractErrorMessage(err, locale)
      pushToast({
        title: translate(locale, 'xwhmAccounts.common.saveFailed'),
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
      { value: '__default__', label: translate(locale, 'xwhmAccounts.resellerIpsNameservers.serverDefault') },
      ...shared.map(ip => ({ value: ip.address, label: ip.address })),
    ]
  }, [ipPool, locale])

  const columns = useMemo<DataTableColumn<ResellerRecord>[]>(() => [
    {
      id: 'username',
      header: translate(locale, 'xwhmAccounts.common.reseller'),
      sortValue: r => r.username,
      mobileRole: 'primary',
      cell: r => <span className="font-mono font-semibold text-text"><Bdi>{r.username}</Bdi></span>,
    },
    {
      id: 'sharedIp',
      header: translate(locale, 'xwhmAccounts.resellerIpsNameservers.mainSharedIp'),
      mobileRole: 'secondary',
      cell: r => (
        <span className="font-mono text-[13px]">
          {r.sharedIp ? <Bdi>{r.sharedIp}</Bdi> : translate(locale, 'xwhmAccounts.resellerIpsNameservers.serverDefault')}
        </span>
      ),
    },
    {
      id: 'delegatedIps',
      header: translate(locale, 'xwhmAccounts.resellerIpsNameservers.delegatedIps'),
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
      header: translate(locale, 'xwhmAccounts.resellerIpsNameservers.nameservers'),
      mobileRole: 'metric',
      cell: r => r.nameservers.length > 0 ? (
        <div className="space-y-0.5 font-mono text-[12px]">
          {r.nameservers.map(ns => (
            <div key={ns}><Bdi>{ns}</Bdi></div>
          ))}
        </div>
      ) : t('common.none'),
    },
  ], [locale, t])

  const rowActions = useMemo<RowAction<ResellerRecord>[]>(() => [
    {
      id: 'edit',
      action: r => isRoot ? (
        <Button variant="secondary" size="sm" leadingIcon={<Pencil className="size-3.5" />} onClick={() => openEditor(r)}>
          {t('common.edit')}
        </Button>
      ) : (
        <StatusBadge tone="neutral" label={translate(locale, 'xwhmAccounts.common.readOnly')} />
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
          label: translate(locale, 'xwhmAccounts.resellerIpsNameservers.reviewApply'),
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
          rowActions={rowActions}
          getRowId={r => r.id}
          getRowLabel={r => r.username}
          searchable
          toolbarExtra={
            <Button variant="secondary" size="sm" leadingIcon={<RefreshCw className="size-4" />} onClick={() => void load()}>
              {t('common.refresh')}
            </Button>
          }
          emptyTitle={translate(locale, 'xwhmAccounts.resellerIpsNameservers.noResellersFound')}
          emptyDescription={translate(locale, 'xwhmAccounts.resellerIpsNameservers.resellerIpDelegationsCustomNameservers')}
        />
      )}

      <Drawer
        open={editing !== null}
        onOpenChange={(open) => { if (!open) setEditing(null) }}
        title={editing ? editing.username : ''}
        description={translate(locale, 'xwhmAccounts.resellerIpsNameservers.configureSharedIpDelegatedIp')}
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
            <Field label={translate(locale, 'xwhmAccounts.resellerIpsNameservers.sharedIpNewAccounts')}>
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
              label={translate(locale, 'xwhmAccounts.resellerIpsNameservers.delegatedIpAddressesOnePer')}
              hint={translate(locale, 'xwhmAccounts.resellerIpsNameservers.ipv4Ipv6AddressesResellerMay')}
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
              label={translate(locale, 'xwhmAccounts.resellerIpsNameservers.nameserversOnePerLine')}
              hint={translate(locale, 'xwhmAccounts.resellerIpsNameservers.usedNewZonesCreatedReseller')}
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
