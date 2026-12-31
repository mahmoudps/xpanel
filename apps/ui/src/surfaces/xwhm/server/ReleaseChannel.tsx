import { ArrowUpCircle, Download, RefreshCw } from 'lucide-react'
import { useState } from 'react'
import { Bdi, Button, Card, CardBody, CardHeader, DataTable, StatusBadge, useToast } from '../../../components/index.ts'
import { apiPost } from '../../../lib/api-client.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { reasonLabel } from '../../../lib/state-labels.ts'
import { extractErrorInfo, formatTimestamp } from './shared.tsx'
import './messages.ts'

/** What the signed release index says about releases newer than the running one. */
export interface ReleaseChannelView {
  readonly state: 'read' | 'not_checked' | 'unavailable'
  /** Why the last check took nothing; the releases below are then those of the last index that was accepted. */
  readonly reason: string | null
  readonly checkedAt: string | null
  readonly nextCheckAt: string | null
  readonly releases: readonly { readonly version: string; readonly date: string; readonly security: boolean; readonly staged: boolean }[]
}

export interface NewerRelease {
  readonly version: string
  readonly date: string | null
  readonly security: boolean
  readonly staged: boolean
}

/** Published releases and those someone put on the server by hand, newest first. */
export function newerReleases(channel: ReleaseChannelView | undefined, staged: readonly string[]): readonly NewerRelease[] {
  const published = channel?.releases ?? []
  const byHand = staged.filter(version => !published.some(release => release.version === version))
    .map(version => ({ version, date: null, security: false, staged: true }))
  return [...published, ...byHand].sort((a, b) => b.version.localeCompare(a.version, 'en', { numeric: true }))
}

export interface ReleaseListProps {
  readonly channel: ReleaseChannelView | undefined
  readonly releases: readonly NewerRelease[]
  readonly canStart: boolean
  readonly fetching: boolean
  readonly onFetch: (version: string) => void
  readonly onStart: (version: string) => void
  readonly onChecked: () => Promise<unknown>
}

export function ReleaseList({ channel, releases, canStart, fetching, onFetch, onStart, onChecked }: ReleaseListProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [checking, setChecking] = useState(false)
  const check = async () => {
    setChecking(true)
    try {
      const found = await apiPost<ReleaseChannelView>('/api/server/upgrade/check')
      const newest = found.releases[0]
      pushToast(found.reason
        ? { tone: 'warn', title: t('xwhmServer.upgrade.checkTookNothing'), description: reasonLabel(locale, found.reason) }
        : { tone: 'ok', title: newest ? translate(locale, 'xwhmServer.upgrade.newestIs', { version: newest.version }) : t('xwhmServer.upgrade.noNewerRelease') })
      await onChecked()
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({ tone: parsed.unknownOutcome ? 'warn' : 'bad', title: t('xwhmServer.upgrade.checkFailed'), description: parsed.message })
    } finally {
      setChecking(false)
    }
  }
  const time = (at: string) => <Bdi className="whitespace-nowrap">{formatTimestamp(at, locale)}</Bdi>
  return (
    <Card>
      <CardHeader
        title={t('xwhmServer.upgrade.newerReleases')}
        subtitle={
          <>
            {channel?.checkedAt ? <>{t('xwhmServer.upgrade.lastCheck')} {time(channel.checkedAt)}</> : t('xwhmServer.upgrade.notCheckedYet')}
            {channel?.nextCheckAt && <> · {t('xwhmServer.upgrade.nextCheck')} {time(channel.nextCheckAt)}</>}
          </>
        }
        actions={
          <Button size="sm" variant="secondary" leadingIcon={<RefreshCw className="size-4" />} loading={checking} onClick={() => void check()}>
            {t('xwhmServer.upgrade.checkNow')}
          </Button>
        }
      />
      <CardBody className="space-y-4">
        {channel?.reason && <StatusBadge tone="warn" label={reasonLabel(locale, channel.reason) ?? channel.reason} />}
        <DataTable
          rows={releases}
          searchable={false}
          scrollRegionLabel={t('xwhmServer.upgrade.newerReleases')}
          getRowId={row => row.version}
          getRowLabel={row => row.version}
          columns={[
            {
              id: 'version', header: t('xwhmServer.upgrade.version'), mobileRole: 'primary',
              cell: row => (
                <span className="flex flex-wrap items-center gap-2">
                  <Bdi className="font-mono font-medium">{row.version}</Bdi>
                  {row.security && <StatusBadge tone="warn" label={t('xwhmServer.upgrade.securityFix')} />}
                </span>
              ),
            },
            { id: 'date', header: t('xwhmServer.upgrade.published'), mobileRole: 'secondary', phone: 'under', cell: row => (row.date ? <Bdi className="whitespace-nowrap">{row.date}</Bdi> : '—') },
            {
              id: 'staged', header: t('common.status'), mobileRole: 'metric', phone: 'under',
              cell: row => <StatusBadge tone={row.staged ? 'ok' : 'neutral'} label={t(row.staged ? 'xwhmServer.upgrade.onThisServer' : 'xwhmServer.upgrade.notFetched')} />,
            },
          ]}
          rowActions={[{
            id: 'take',
            action: row => row.staged
              ? <Button size="sm" variant="primary" leadingIcon={<ArrowUpCircle className="size-4" />} disabled={!canStart} onClick={() => onStart(row.version)}>{t('xwhmServer.upgrade.startUpgrade')}</Button>
              : <Button size="sm" variant="secondary" leadingIcon={<Download className="size-4" />} disabled={fetching} onClick={() => onFetch(row.version)}>{t('xwhmServer.upgrade.fetch')}</Button>,
          }]}
          emptyTitle={t(channel?.state === 'read' ? 'xwhmServer.upgrade.noNewerRelease' : 'xwhmServer.upgrade.releasesNotRead')}
          emptyDescription={t(channel?.state === 'read' ? 'xwhmServer.upgrade.runsNewest' : 'xwhmServer.upgrade.readsEveryNight')}
        />
      </CardBody>
    </Card>
  )
}
