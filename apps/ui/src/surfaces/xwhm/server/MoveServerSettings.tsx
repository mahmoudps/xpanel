import { useState } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, DataTable, StatusBadge, useToast, type DataTableColumn } from '../../../components/index.ts'
import { apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { reasonLabel } from '../../../lib/state-labels.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import type { Endpoint } from './move-server.ts'
import { extractErrorInfo, formatCount } from './shared.tsx'
import './messages.ts'

type SourceLimit = number | 'unlimited'

interface CpanelSourcePackage {
  readonly name: string
  readonly diskQuotaMb?: SourceLimit
  readonly bandwidthMbMonth?: SourceLimit
  readonly caps: Readonly<Record<string, SourceLimit>>
  readonly existsHere: boolean
}

type SettingValue = string | number | boolean | readonly string[] | Readonly<Record<string, string>> | null

export interface CpanelSettingItem {
  readonly id: string
  readonly group: 'server' | 'php' | 'tweak' | 'feature-list'
  readonly source: readonly string[]
  readonly sourceValue: SettingValue
  readonly here: SettingValue
  readonly value: SettingValue
  readonly state: 'change' | 'same' | 'blocked' | 'not-mapped'
  readonly reason: string | null
  readonly notMapped?: readonly string[]
}

interface CpanelSettingsReview {
  readonly digest: string
  readonly items: readonly CpanelSettingItem[]
}

/** The settings of the web server that change something here, for the reader who wants nothing else. */
export const webServerSettings = (items: readonly CpanelSettingItem[]) =>
  items.filter(item => item.group === 'php' && item.state === 'change')

function settingLabel(item: CpanelSettingItem, locale: LocaleCode): string {
  switch (item.id) {
    case 'nameservers': return translate(locale, 'xwhmServer.sourceSettings.nameservers')
    case 'adminEmail': return translate(locale, 'xwhmServer.sourceSettings.serverContactEmail')
    case 'defaultTtl': return translate(locale, 'xwhmServer.sourceSettings.defaultDnsTtl')
    case 'defaultPhpVersion': return translate(locale, 'xwhmServer.sourceSettings.defaultPhpVersion')
    case 'sql.autotuneLimits': return translate(locale, 'xwhmServer.sourceSettings.setOpenFilesLimitMax')
    case 'sql.innodbBufferPoolByRam': return translate(locale, 'xwhmServer.sourceSettings.sizeInnodbBufferPoolServer')
    case 'sql.defaultCollation': return translate(locale, 'xwhmServer.panelSettings.tweaks.defaultCollation.label')
    case 'sql.defaultMode': return translate(locale, 'xwhmServer.panelSettings.tweaks.defaultMode.label')
    default: return item.group === 'feature-list'
      ? translate(locale, 'xwhmServer.sourceSettings.featureListSource', { source: item.source[0] ?? '' })
      : item.source.join(', ')
  }
}

function settingValueText(item: CpanelSettingItem, value: SettingValue, locale: LocaleCode): string {
  if (value === null) return item.group === 'feature-list' ? translate(locale, 'xwhmServer.sourceSettings.notHereYet') : '—'
  if (typeof value === 'boolean') return value ? translate(locale, 'xwhmServer.sourceSettings.on') : translate(locale, 'xwhmServer.sourceSettings.off')
  if (Array.isArray(value)) {
    return item.group === 'feature-list'
      ? translate(locale, 'xwhmServer.sourceSettings.valuecountFeaturesOff', { valueCount: formatCount(value.length, locale) })
      : value.join(', ')
  }
  if (typeof value === 'object') return Object.entries(value).map(([k, v]) => `${k}=${v}`).join(', ')
  return String(value)
}

function settingStateBadge(item: CpanelSettingItem, locale: LocaleCode) {
  switch (item.state) {
    case 'change': return <StatusBadge tone="info" label={translate(locale, 'xwhmServer.sourceSettings.changesHere')} />
    case 'same': return <StatusBadge tone="ok" label={translate(locale, 'xwhmServer.sourceSettings.alreadySame')} />
    case 'blocked': return <StatusBadge tone="warn" label={translate(locale, 'xwhmServer.sourceSettings.cannotTaken')} />
    default: return <StatusBadge tone="neutral" label={translate(locale, 'xwhmServer.sourceSettings.notMapped')} />
  }
}

interface Props {
  readonly endpoint: Endpoint
  readonly enabled: boolean
  /** A plan was made or a setting changed here. */
  readonly onChanged: () => void
}

/** What a cPanel server holds beside its accounts: its packages, which become plans here, and its settings, each chosen by itself. */
export function MoveServerSettings({ endpoint, enabled, onChanged }: Props) {
  const { t, locale } = useI18n()
  const { pushToast } = useToast()
  const [packages, setPackages] = useState<readonly CpanelSourcePackage[] | null>(null)
  const [settings, setSettings] = useState<CpanelSettingsReview | null>(null)
  const [busy, setBusy] = useState<'packages' | 'settings' | null>(null)
  const idle = enabled && !busy

  const act = async (what: 'packages' | 'settings', action: string, run: () => Promise<void>) => {
    if (!idle) return
    setBusy(what)
    try {
      await run()
    } catch (err) {
      const info = extractErrorInfo(err, locale)
      pushToast({ title: t('states.actionFailed', { action: t(action) }), description: info.message, tone: info.unknownOutcome ? 'warn' : 'bad' })
    } finally {
      setBusy(null)
    }
  }

  const readPackages = () => act('packages', 'xwhmServer.sourceSettings.listSourcePackages', async () => {
    const res = await apiPost<{ packages: readonly CpanelSourcePackage[] }>('/api/transfers/cpanel-imports/ssh/packages', endpoint)
    setPackages(res.packages)
  })

  // Limits are read again from the source, so a plan always carries the package's own values.
  const makePlans = (names: readonly string[]) => act('packages', 'xwhmServer.sourceSettings.makePlansSelectedPackages', async () => {
    const res = await apiPost<{ created: readonly string[]; existing: readonly string[] }>(
      '/api/transfers/cpanel-imports/ssh/packages/import',
      { ...endpoint, names },
    )
    pushToast({
      title: t('xwhmServer.sourceSettings.createdcountPlansMade', { createdCount: formatCount(res.created.length, locale) }),
      description: res.existing.length > 0
        ? t('xwhmServer.sourceSettings.alreadyHereExisting', { existing: res.existing.join(t('common.listSeparator')) })
        : undefined,
      tone: 'ok',
    })
    const created = new Set(res.created)
    setPackages(prev => prev?.map(p => (created.has(p.name) ? { ...p, existsHere: true } : p)) ?? null)
    onChanged()
  })

  const readSettings = () => act('settings', 'xwhmServer.sourceSettings.reviewSourceServerSettings', async () => {
    setSettings(await apiPost<CpanelSettingsReview>('/api/transfers/cpanel-imports/ssh/settings', endpoint))
  })

  // The source is read again and the review must still match, so nothing changes on stale values.
  const takeSettings = (rows: readonly CpanelSettingItem[]) => {
    const items = rows.filter(r => r.state === 'change').map(r => r.id)
    if (!settings) return
    if (items.length === 0) {
      pushToast({ title: t('xwhmServer.sourceSettings.noneSelectedSettingsChangesAnything'), tone: 'warn' })
      return
    }
    void act('settings', 'xwhmServer.sourceSettings.takeSelectedSettings', async () => {
      const res = await apiPost<{ applied: readonly string[] }>(
        '/api/transfers/cpanel-imports/ssh/settings/apply',
        { ...endpoint, digest: settings.digest, items },
      )
      const left = rows.filter(row => !res.applied.includes(row.id))
      pushToast({
        title: t('xwhmServer.sourceSettings.appliedcountSettingsTaken', { appliedCount: formatCount(res.applied.length, locale) }),
        description: left.length > 0
          ? t('xwhmServer.sourceSettings.selectedSettingsLeft', { settings: left.map(row => settingLabel(row, locale)).join(t('common.listSeparator')) })
          : undefined,
        tone: left.length > 0 ? 'warn' : 'ok',
      })
      setSettings(await apiPost<CpanelSettingsReview>('/api/transfers/cpanel-imports/ssh/settings', endpoint))
      onChanged()
    })
  }

  const limitText = (value: SourceLimit | undefined, unit: string) =>
    value === undefined ? '—' : value === 'unlimited' ? t('xwhmServer.sourceSettings.unlimited') : `${formatCount(value, locale)}${unit}`

  const packageColumns: DataTableColumn<CpanelSourcePackage>[] = [
    {
      id: 'name',
      header: t('xwhmServer.sourceSettings.package'),
      cell: p => (
        <div className="space-y-1">
          <div className="font-mono font-medium"><Bdi>{p.name}</Bdi></div>
          {p.existsHere && <StatusBadge tone="neutral" label={t('xwhmServer.sourceSettings.planHereHasName')} />}
        </div>
      ),
      sortValue: p => p.name,
      mobileRole: 'primary',
    },
    {
      id: 'disk',
      header: t('xwhmServer.common.disk'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.diskQuotaMb, ' MB')}</Bdi></span>,
      mobileRole: 'metric',
    },
    {
      id: 'bandwidth',
      header: t('xwhmServer.sourceSettings.monthlyBandwidth'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.bandwidthMbMonth, ' MB')}</Bdi></span>,
      mobileRole: 'secondary',
    },
    {
      id: 'databases',
      header: t('xwhmServer.common.databases'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.caps.databases, '')}</Bdi></span>,
    },
    {
      id: 'mailboxes',
      header: t('xwhmServer.common.mailboxes'),
      align: 'end',
      cell: p => <span className="tabular-nums"><Bdi>{limitText(p.caps.mailboxes, '')}</Bdi></span>,
    },
  ]

  const settingColumns: DataTableColumn<CpanelSettingItem>[] = [
    {
      id: 'setting',
      header: t('xwhmServer.sourceSettings.setting'),
      cell: item => (
        <div className="space-y-1">
          <div className="font-medium">{settingLabel(item, locale)}</div>
          <div className="text-xs text-muted font-mono"><Bdi>{item.source.join(', ')}</Bdi></div>
        </div>
      ),
      sortValue: item => settingLabel(item, locale),
      mobileRole: 'primary',
    },
    {
      id: 'here',
      header: t('xwhmServer.sourceSettings.hereNow'),
      cell: item => <Bdi>{settingValueText(item, item.here, locale)}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'value',
      header: t('xwhmServer.sourceSettings.source'),
      cell: item => (
        <div className="space-y-1">
          <Bdi>{settingValueText(item, item.value, locale)}</Bdi>
          {(item.notMapped?.length ?? 0) > 0 && (
            <div className="text-xs text-muted">
              {t('xwhmServer.sourceSettings.offSourceNoEquivalentHere')}
              <Bdi>{item.notMapped?.join(', ')}</Bdi>
            </div>
          )}
        </div>
      ),
      mobileRole: 'metric',
    },
    {
      id: 'state',
      header: t('common.status'),
      cell: item => (
        <div className="space-y-1">
          {settingStateBadge(item, locale)}
          {item.reason && <div className="text-xs text-muted">{reasonLabel(locale, item.reason)}</div>}
        </div>
      ),
      sortValue: item => item.state,
    },
  ]

  const unmappedSettingColumns: DataTableColumn<CpanelSettingItem>[] = [
    {
      id: 'setting',
      header: t('xwhmServer.sourceSettings.cpanelSetting'),
      cell: item => <span className="font-mono"><Bdi>{item.source.join(', ')}</Bdi></span>,
      sortValue: item => item.source.join(','),
      mobileRole: 'primary',
    },
    {
      id: 'value',
      header: t('xwhmServer.sourceSettings.valueSource'),
      cell: item => <Bdi>{settingValueText(item, item.sourceValue, locale)}</Bdi>,
      mobileRole: 'secondary',
    },
    {
      id: 'reason',
      header: t('xwhmServer.sourceSettings.whyNotTaken'),
      cell: item => item.reason ?? '',
      mobileRole: 'metric',
    },
  ]

  const mapped = settings?.items.filter(i => i.state !== 'not-mapped') ?? []
  const web = webServerSettings(mapped)
  return (
    <>
      <Card aria-busy={busy === 'packages'}>
        <CardHeader
          title={t('xwhmServer.sourceSettings.packages')}
          subtitle={t('xwhmServer.sourceSettings.packagesIntro')}
          className="only:border-b-0 only:pb-0"
          actions={(
            <Button loading={busy === 'packages'} disabled={!idle} onClick={() => void readPackages()}>
              {t('xwhmServer.sourceSettings.listSourcePackages')}
            </Button>
          )}
        />
        {packages && (
          <CardBody>
            <DataTable
              rows={packages}
              columns={packageColumns}
              getRowId={p => p.name}
              getRowLabel={p => p.name}
              selectable
              searchable={packages.length > 10}
              bulkActions={[{
                id: 'make-plans',
                label: t('xwhmServer.sourceSettings.makePlansSelectedPackages'),
                onAction: rows => void makePlans(rows.map(p => p.name)),
              }]}
              emptyTitle={t('xwhmServer.sourceSettings.sourceHasNoPackages')}
              emptyDescription={t('xwhmServer.sourceSettings.packageWhoseNamePlanHere')}
            />
          </CardBody>
        )}
      </Card>
      <Card aria-busy={busy === 'settings'}>
        <CardHeader
          title={t('xwhmServer.sourceSettings.settings')}
          subtitle={t('xwhmServer.sourceSettings.settingsIntro')}
          className="only:border-b-0 only:pb-0"
          actions={(
            <Button loading={busy === 'settings'} disabled={!idle} onClick={() => void readSettings()}>
              {t('xwhmServer.sourceSettings.reviewSourceServerSettings')}
            </Button>
          )}
        />
        {settings && (
          <CardBody className="grid gap-6">
            <DataTable
              rows={mapped}
              columns={settingColumns}
              getRowId={i => i.id}
              getRowLabel={i => settingLabel(i, locale)}
              selectable
              toolbarExtra={web.length > 0 && (
                <Button disabled={!idle} onClick={() => takeSettings(web)}>
                  {t('xwhmServer.sourceSettings.takeWebServer', { count: web.length })}
                </Button>
              )}
              bulkActions={[{
                id: 'take-settings',
                label: t('xwhmServer.sourceSettings.takeSelectedSettings'),
                onAction: takeSettings,
              }]}
              emptyTitle={t('xwhmServer.sourceSettings.noSourceSettingHasEquivalent')}
              emptyDescription={t('xwhmServer.sourceSettings.packagesBecomePlansThroughPackage')}
            />
            <DataTable
              rows={settings.items.filter(i => i.state === 'not-mapped')}
              columns={unmappedSettingColumns}
              getRowId={i => i.id}
              getRowLabel={i => i.source.join(', ')}
              searchable
              scrollRegionLabel={t('xwhmServer.sourceSettings.sourceSettingsNotTaken')}
              emptyTitle={t('xwhmServer.sourceSettings.everySourceSettingHasEquivalent')}
            />
          </CardBody>
        )}
      </Card>
    </>
  )
}
