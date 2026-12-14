import { ArrowRight, FolderOpen, Mail, RefreshCw, ShieldCheck } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'
import { Bdi } from '../../../components/Bdi.tsx'
import { Card, CardBody, CardHeader } from '../../../components/Card.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { StatStrip, type StatItem } from '../../../components/StatStrip.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime, formatNumber, formatPercent } from '../../../lib/formatters.ts'
import {
  bi,
  formatApiError,
  formatMegabytesLabel,
  KeyValueRow,
  SettingsLoadError,
  SettingsLoadingCard,
  TechnicalValue,
  useXmailPageMeta,
  type WorkspacePageProps,
} from './shared.tsx'

interface WebmailContextPayload {
  readonly mailbox: string
  readonly quotaUsedMb: number | null
  readonly quotaUsedBytes: number | null
  readonly quotaLimitMb: number | 'unlimited' | null
  readonly folderCounts: readonly { readonly folder: string; readonly total: number; readonly unread: number }[] | null
  readonly vacationEnabled: boolean | null
  readonly sieveRules: readonly {
    readonly id: string
    readonly name: string
    readonly condition: string
    readonly action: string
    readonly enabled: boolean
  }[] | null
  readonly identityDkim: string | null
  readonly identitySpf: string | null
  readonly identitySize: string | null
  readonly identitySizeBytes: number | null
  readonly mailListFailed?: boolean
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

  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [context, setContext] = useState<WebmailContextPayload | null>(null)
  const [recentMessages, setRecentMessages] = useState<readonly RecentMessage[] | null>(null)

  const loadOverview = useCallback(async () => {
    setLoading(true)
    setLoadError(null)
    try {
      const ctx = await apiGet<WebmailContextPayload>(`/api/webmail/context?lang=${locale}`)
      setContext(ctx)
      if (!ctx.mailListFailed) {
        try {
          const inbox = await apiGet<InboxListResponse>('/api/webmail/inbox?folder=INBOX&limit=5')
          setRecentMessages(inbox.messages)
        } catch {
          setRecentMessages(null)
        }
      } else {
        setRecentMessages(null)
      }
    } catch (err) {
      setLoadError(formatApiError(err, locale))
    } finally {
      setLoading(false)
    }
  }, [locale])

  useEffect(() => {
    void loadOverview()
  }, [loadOverview])

  const stats = useMemo<StatItem[]>(() => {
    if (!context) return []
    const usedText = context.quotaUsedBytes !== null
      ? formatBytes(context.quotaUsedBytes, locale)
      : context.quotaUsedMb !== null
        ? formatMegabytesLabel(context.quotaUsedMb, locale)
        : '—'
    const limitText = formatMegabytesLabel(context.quotaLimitMb, locale)
    const quotaPct =
      typeof context.quotaLimitMb === 'number' && context.quotaLimitMb > 0 && context.quotaUsedMb !== null
        ? Math.min(100, (context.quotaUsedMb / context.quotaLimitMb) * 100)
        : null

    const totalUnread = context.folderCounts
      ? context.folderCounts.reduce((sum, item) => sum + item.unread, 0)
      : null

    const totalRules = context.sieveRules ? context.sieveRules.length : null
    const activeRules = context.sieveRules ? context.sieveRules.filter(r => r.enabled).length : null

    return [
      {
        id: 'quota',
        label: bi(locale, 'Mailbox storage', 'مساحة صندوق البريد'),
        value: usedText,
        helper: bi(locale, `Limit: ${limitText}`, `الحد الأقصى: ${limitText}`),
        badge: quotaPct !== null
          ? {
              tone: quotaPct >= 90 ? 'bad' : quotaPct >= 75 ? 'warn' : 'ok',
              label: formatPercent(quotaPct, locale),
            }
          : undefined,
      },
      {
        id: 'unread',
        label: bi(locale, 'Unread messages', 'الرسائل غير المقروءة'),
        value: totalUnread !== null ? formatNumber(totalUnread, locale) : '—',
        helper: context.folderCounts
          ? bi(
              locale,
              `Across ${formatNumber(context.folderCounts.length, locale)} folders`,
              `في ${formatNumber(context.folderCounts.length, locale)} مجلدات`,
            )
          : bi(locale, 'Folder counts unavailable', 'عدادات المجلدات غير متاحة'),
      },
      {
        id: 'filters',
        label: bi(locale, 'Active Sieve rules', 'قواعد Sieve النشطة'),
        value: activeRules !== null && totalRules !== null
          ? `${formatNumber(activeRules, locale)} / ${formatNumber(totalRules, locale)}`
          : '—',
        helper: bi(locale, 'Incoming mail rules', 'قواعد البريد الوارد'),
      },
      {
        id: 'autoresponder',
        label: bi(locale, 'Autoresponder', 'الرد التلقائي'),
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
            <StatusBadge tone="ok" label={context.mailbox} />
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

          <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
            <Card>
              <CardHeader
                title={bi(locale, 'Authentication & limits', 'التحقق وحدود الإرسال')}
                actions={<ShieldCheck className="size-5 text-accent" aria-hidden="true" />}
              />
              <CardBody>
                <KeyValueRow
                  label={bi(locale, 'Mailbox address', 'عنوان صندوق البريد')}
                  value={<TechnicalValue value={context.mailbox} />}
                />
                <KeyValueRow
                  label={bi(locale, 'DKIM signing', 'توقيع DKIM')}
                  value={<TechnicalValue value={context.identityDkim} />}
                />
                <KeyValueRow
                  label={bi(locale, 'SPF & DMARC DNS', 'سجلات SPF وDMARC')}
                  value={<TechnicalValue value={context.identitySpf} />}
                />
                <KeyValueRow
                  label={bi(locale, 'Maximum message size', 'الحد الأقصى لحجم الرسالة')}
                  value={<TechnicalValue value={context.identitySize} />}
                />
              </CardBody>
            </Card>

            <Card>
              <CardHeader
                title={bi(locale, 'Folders & recent inbox', 'المجلدات وآخر الرسائل')}
                actions={
                  <Link to="/mail/inbox" className="ds-btn ds-btn--secondary ds-btn--sm">
                    <span>{bi(locale, 'Open inbox', 'فتح الوارد')}</span>
                    <ArrowRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />
                  </Link>
                }
              />
              <CardBody>
                <div className="space-y-4">
                  {context.folderCounts && context.folderCounts.length > 0 ? (
                    <div className="grid grid-cols-2 sm:grid-cols-3 gap-3">
                      {context.folderCounts.slice(0, 6).map(folder => (
                        <div key={folder.folder} className="rounded-control border border-line bg-subtle p-3">
                          <div className="flex items-center gap-1.5 text-[12px] leading-[18px] text-muted">
                            <FolderOpen className="size-3.5 shrink-0" aria-hidden="true" />
                            <Bdi className="truncate font-medium text-text">{folder.folder}</Bdi>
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
                    <p className="m-0 text-[13px] leading-[20px] text-muted">
                      {bi(locale, 'Folder counts are currently unavailable for this session.', 'عدادات المجلدات غير متاحة لهذه الجلسة حاليًا.')}
                    </p>
                  )}

                  <div className="pt-3 border-t border-line space-y-2">
                    <div className="text-[13px] leading-[20px] font-semibold text-text-2">
                      {bi(locale, 'Recent inbox messages', 'أحدث رسائل البريد الوارد')}
                    </div>
                    {recentMessages === null ? (
                      <p className="m-0 text-[13px] leading-[20px] text-muted">
                        {bi(locale, 'Recent message list is unavailable in this session.', 'قائمة الرسائل الحديثة غير متاحة في هذه الجلسة.')}
                      </p>
                    ) : recentMessages.length === 0 ? (
                      <p className="m-0 text-[13px] leading-[20px] text-muted">
                        {bi(locale, 'No messages in Inbox.', 'لا توجد رسائل في البريد الوارد.')}
                      </p>
                    ) : (
                      <ul className="m-0 p-0 list-none divide-y divide-line">
                        {recentMessages.map(msg => (
                          <li key={msg.uid} className="py-2 flex items-start justify-between gap-3">
                            <div className="min-w-0 flex-1">
                              <div className="flex items-center gap-2">
                                <Mail className="size-3.5 text-muted shrink-0" aria-hidden="true" />
                                <span className={`text-[13px] leading-[20px] truncate ${msg.unread ? 'font-semibold text-text' : 'text-text-2'}`}>
                                  {msg.subject || bi(locale, '(No subject)', '(بدون موضوع)')}
                                </span>
                              </div>
                              <div className="text-[12px] leading-[18px] text-muted truncate">
                                <Bdi>{msg.fromName ? `${msg.fromName} <${msg.from}>` : msg.from}</Bdi>
                              </div>
                            </div>
                            <Bdi className="shrink-0 text-[12px] leading-[18px] text-muted tabular-nums">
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
          </div>
        </div>
      ) : null}
    </div>
  )
}
