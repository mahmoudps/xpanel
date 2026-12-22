import { ArrowRight, FolderOpen, Mail, RefreshCw, ShieldCheck } from 'lucide-react'
import { useMemo } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { Columns } from '../../../components/Columns.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import { formatBytes, formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import {
  formatApiError,
  formatMegabytesLabel,
  KeyValueRow,
  SettingsLoadError,
  SettingsLoadingCard,
  TechnicalValue,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'
import { STANDARD_MAIL_FOLDERS } from '../mail/standard-folders.ts'
import type { MailFolderCount, WebmailContextPayload } from '../mail/types.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

const FOLDER_TILES = 6

/** The system folders first: the server sends the folders in the mail server's own order. */
function systemFirst(folders: readonly MailFolderCount[]): readonly MailFolderCount[] {
  const names: readonly string[] = STANDARD_MAIL_FOLDERS
  const rank = ({ folder }: MailFolderCount) => names.includes(folder) ? names.indexOf(folder) : names.length
  return [...folders].sort((a, b) => rank(a) - rank(b))
}

function CheckValue({ value, yes, no }: { readonly value: boolean | null; readonly yes: string; readonly no: string }) {
  return value === null ? '—' : <StatusBadge tone={value ? 'ok' : 'warn'} label={value ? yes : no} />
}

interface RecentMessage {
  readonly uid: number
  readonly from: string
  readonly fromName?: string
  readonly subject: string
  readonly receivedAt: string
  readonly unread: boolean
}

interface InboxListResponse {
  readonly messages: readonly RecentMessage[]
}

export function OverviewPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs } = useXmailPageMeta(props)

  const { data, loading, error, reload: loadOverview } = useLiveResource(
    async (signal) => {
      const ctx = await apiGet<WebmailContextPayload>(`/api/webmail/context?lang=${locale}`, { signal })
      let recent: readonly RecentMessage[] | null = null
      if (!ctx.mailListFailed) {
        try {
          const inbox = await apiGet<InboxListResponse>('/api/webmail/inbox?folder=INBOX&limit=5', { signal })
          recent = inbox.messages
        } catch {
          recent = null
        }
      }
      return { context: ctx, recentMessages: recent }
    },
    { topics: ['state', 'job', 'mail.received', 'mail.flags', 'mail.changed'], deps: [locale] },
  )
  const context = data?.context ?? null
  const recentMessages = data?.recentMessages ?? null
  const loadError = error ? formatApiError(error, locale) : null

  const stats = useMemo<StatItem[]>(() => {
    if (!context) return []
    const usedText = context.quotaUsedBytes != null
      ? formatBytes(context.quotaUsedBytes, locale)
      : context.quotaUsedMb != null
        ? formatMegabytesLabel(context.quotaUsedMb, locale)
        : '—'
    const limitText = formatMegabytesLabel(context.quotaLimitMb, locale)
    const quotaPct =
      typeof context.quotaLimitMb === 'number' && context.quotaLimitMb > 0 && context.quotaUsedMb !== null
        ? Math.min(100, (context.quotaUsedMb / context.quotaLimitMb) * 100)
        : null

    const totalUnread = context.folderCounts && !context.mailListFailed
      ? context.folderCounts.reduce((sum, item) => sum + item.unread, 0)
      : null

    const totalRules = context.sieveRules ? context.sieveRules.length : null
    const activeRules = context.sieveRules ? context.sieveRules.filter(r => r.enabled).length : null

    return [
      {
        id: 'quota',
        label: translate(locale, 'xmailSettings.overview.mailboxStorage'),
        value: usedText,
        helper: translate(locale, 'xmailSettings.overview.limitLimittext', { limitText }),
        badge: quotaPct !== null
          ? {
              tone: quotaPct >= 90 ? 'bad' : quotaPct >= 75 ? 'warn' : 'ok',
              label: formatPercent(quotaPct, locale),
            }
          : undefined,
      },
      {
        id: 'unread',
        label: translate(locale, 'xmailSettings.overview.unreadMessages'),
        value: totalUnread !== null ? formatNumber(totalUnread, locale) : '—',
        helper: context.folderCounts && !context.mailListFailed
          ? translate(locale, 'xmailSettings.overview.acrossFoldercountscountFolders', { folderCountsCount: formatNumber(context.folderCounts.length, locale) })
          : translate(locale, 'xmailSettings.overview.folderCountsUnavailable'),
      },
      {
        id: 'filters',
        label: translate(locale, 'xmailSettings.overview.activeSieveRules'),
        value: activeRules !== null && totalRules !== null
          ? `${formatNumber(activeRules, locale)} / ${formatNumber(totalRules, locale)}`
          : '—',
        helper: translate(locale, 'xmailSettings.overview.incomingMailRules'),
      },
      {
        id: 'autoresponder',
        label: translate(locale, 'xmailSettings.overview.autoresponder'),
        value: context.vacationEnabled === null
          ? t('common.unknown')
          : context.vacationEnabled
            ? t('common.enabled')
            : t('common.disabled'),
        badge: context.vacationEnabled === null
          ? { tone: 'neutral', label: t('common.unknown') }
          : { tone: context.vacationEnabled ? 'info' : 'neutral', label: context.vacationEnabled ? t('common.active') : t('common.disabled') },
      },
    ]
  }, [context, locale, t])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={
          context?.mailbox ? (
            <StatusBadge tone="neutral" label={context.mailbox} />
          ) : undefined
        }
        primaryAction={{
          label: t('common.refresh'),
          icon: <RefreshCw className="size-4" />,
          disabled: loading,
          onClick: () => {
            void loadOverview()
          },
        }}
      />

      {loading ? (
        <SettingsLoadingCard rows={5} />
      ) : loadError ? (
        <SettingsLoadError error={loadError} onRetry={() => { void loadOverview() }} />
      ) : context ? (
        <div className="space-y-6">
          <StatStrip items={stats} />

          <Columns>
            <Card>
              <CardHeader
                title={translate(locale, 'xmailSettings.overview.authenticationLimits')}
                actions={<ShieldCheck className="size-5 text-accent" aria-hidden="true" />}
              />
              <CardBody>
                <KeyValueRow
                  label={translate(locale, 'xmailSettings.overview.mailboxAddress')}
                  value={<TechnicalValue value={context.mailbox} />}
                />
                <KeyValueRow
                  label={translate(locale, 'xmailSettings.overview.dkimSigning')}
                  value={<CheckValue value={context.identityDkim} yes={translate(locale, 'xmailSettings.overview.signed')} no={translate(locale, 'xmailSettings.overview.notSigned')} />}
                />
                <KeyValueRow
                  label={translate(locale, 'xmailSettings.overview.spfDmarcDns')}
                  value={<CheckValue value={context.identitySpf} yes={translate(locale, 'xmailSettings.overview.published')} no={translate(locale, 'xmailSettings.overview.notPublished')} />}
                />
                <KeyValueRow
                  label={translate(locale, 'xmailSettings.overview.maximumMessageSize')}
                  value={context.identitySizeBytes === null ? '—' : <Bdi>{formatBytes(context.identitySizeBytes, locale)}</Bdi>}
                />
              </CardBody>
            </Card>

            <Card>
              <CardHeader
                title={translate(locale, 'xmailSettings.overview.foldersRecentInbox')}
                subtitle={context.folderCounts && context.folderCounts.length > FOLDER_TILES && (
                  <Link to="/mail/folders" className="text-accent underline underline-offset-2">
                    {t('table.pageSummary', {
                      from: formatNumber(1, locale),
                      to: formatNumber(FOLDER_TILES, locale),
                      total: formatNumber(context.folderCounts.length, locale),
                    })}
                  </Link>
                )}
                actions={
                  <Link to="/mail/inbox" className="ds-btn ds-btn--secondary ds-btn--sm">
                    <span>{translate(locale, 'xmailSettings.overview.openInbox')}</span>
                    <ArrowRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />
                  </Link>
                }
              />
              <CardBody>
                <div className="space-y-4">
                  {context.folderCounts && context.folderCounts.length > 0 ? (
                    <div className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,8rem),1fr))] gap-3">
                      {systemFirst(context.folderCounts).slice(0, FOLDER_TILES).map(folder => (
                        <div key={folder.folder} className="rounded-control border border-line bg-subtle p-3">
                          <div className="flex items-center gap-1.5 text-[12px] leading-[18px] text-muted">
                            <FolderOpen className="size-3.5 shrink-0" aria-hidden="true" />
                            <Bdi className="wrap-anywhere font-medium text-text">{mailFolderLabel(folder.folder, locale)}</Bdi>
                          </div>
                          <div className="mt-1 text-[14px] leading-[22px] font-semibold text-text tabular-nums">
                            {formatNumber(folder.total, locale)}
                            {folder.unread > 0 && (
                              <span className="ms-1.5 text-[12px] text-accent">
                                ({formatNumber(folder.unread, locale)})
                              </span>
                            )}
                          </div>
                        </div>
                      ))}
                    </div>
                  ) : (
                    <p className="text-[13px] leading-[20px] text-muted">
                      {translate(locale, 'xmailSettings.overview.folderCountsCurrentlyUnavailableSession')}
                    </p>
                  )}

                  <div className="pt-3 border-t border-line space-y-2">
                    <div className="text-[13px] leading-[20px] font-semibold text-text-2">
                      {translate(locale, 'xmailSettings.overview.recentInboxMessages')}
                    </div>
                    {recentMessages === null ? (
                      <p className="text-[13px] leading-[20px] text-muted">
                        {translate(locale, 'xmailSettings.overview.recentMessageListUnavailableSession')}
                      </p>
                    ) : recentMessages.length === 0 ? (
                      <p className="text-[13px] leading-[20px] text-muted">
                        {translate(locale, 'xmailSettings.overview.noMessagesInbox')}
                      </p>
                    ) : (
                      <ul className="p-0 list-none divide-y divide-line">
                        {recentMessages.map(msg => (
                          <li key={msg.uid} className="py-3 grid grid-cols-[minmax(0,1fr)_auto] items-start gap-3 wrap-anywhere">
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-2">
                                <Mail className="size-3.5 text-muted shrink-0" aria-hidden="true" />
                                <span className={`text-[13px] leading-[20px] wrap-anywhere ${msg.unread ? 'font-semibold text-text' : 'text-text-2'}`}>
                                  {msg.subject || translate(locale, 'xmailSettings.overview.noSubject')}
                                </span>
                              </div>
                              <div className="text-[12px] leading-[18px] text-muted wrap-anywhere">
                                {msg.fromName ? <><bdi>{msg.fromName}</bdi> <Bdi>{`<${msg.from}>`}</Bdi></> : <Bdi>{msg.from}</Bdi>}
                              </div>
                            </div>
                            <Bdi className="text-[12px] leading-[18px] text-muted tabular-nums">
                              {formatDateTime(msg.receivedAt, locale)}
                            </Bdi>
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                </div>
              </CardBody>
            </Card>
          </Columns>
        </div>
      ) : null}
    </div>
  )
}
