import {
  Clock,
  Database,
  Download,
  ExternalLink,
  Paperclip,
  Reply,
  RotateCw,
  Search,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useNavigate } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  DataTable,
  type DataTableColumn,
  EmptyState,
  ErrorState,
  Field,
  Input,
  PageHeader,
  Select,
  Skeleton,
  StatStrip,
  type StatItem,
  StatusBadge,
  Tabs,
  useToast,
} from '../../../components/index.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useI18n } from '../../../lib/i18n.tsx'
import {
  formatMailBytes,
  formatMailCount,
  formatMailTimestamp,
  mailFolderLabel,
  mailText,
  STANDARD_MAIL_FOLDERS,
} from './i18n-mail.ts'
import {
  fetchAttachmentManifest,
  fetchMailboxUsage,
  fetchSearchIndexStatus,
  fetchWebmailContext,
  isUncertainApiError,
  readSearchMessage,
  rebuildSearchIndex,
  searchMailbox,
} from './mail-api.ts'
import type {
  AttachmentManifestItem,
  MailMessageDetail,
  MailMessageSummary,
  MailSearchIndexView,
  MailUsageFolder,
  MailUsageView,
  WebmailContextPayload,
  WorkspacePageProps,
} from './types.ts'

export function MailLaterPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { mailbox: authMailbox, me } = useAuth()
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const timeZone = me?.personalPreferences?.timeZone ?? null

  const [activeTab, setActiveTab] = useState<string>('search')
  const [contextData, setContextData] = useState<WebmailContextPayload | null>(null)
  const [searchIndex, setSearchIndex] = useState<MailSearchIndexView | null>(null)
  const [usageView, setUsageView] = useState<MailUsageView | null>(null)
  const [metaLoading, setMetaLoading] = useState<boolean>(true)
  const [metaError, setMetaError] = useState<string | null>(null)
  const [rebuilding, setRebuilding] = useState<boolean>(false)

  // Search state
  const [searchQuery, setSearchQuery] = useState<string>('')
  const [searchFolder, setSearchFolder] = useState<string>('INBOX')
  const [searching, setSearching] = useState<boolean>(false)
  const [loadingMore, setLoadingMore] = useState<boolean>(false)
  const [searchError, setSearchError] = useState<string | null>(null)
  const [searchResults, setSearchResults] = useState<readonly MailMessageSummary[]>([])
  const [searchContext, setSearchContext] = useState<{
    folder: string
    uidValidity: number
    query: string
    totalMatches: number
    nextCursor: string | null
  } | null>(null)

  const [selectedUid, setSelectedUid] = useState<number | null>(null)
  const [readingMessage, setReadingMessage] = useState<boolean>(false)
  const [messageDetail, setMessageDetail] = useState<MailMessageDetail | null>(null)
  const [bodyTruncated, setBodyTruncated] = useState<boolean>(false)
  const [attachments, setAttachments] = useState<readonly AttachmentManifestItem[] | null>(null)

  const activeMailbox = contextData?.mailbox || authMailbox || ''

  const loadUtilities = useCallback(async () => {
    setMetaLoading(true)
    setMetaError(null)
    try {
      const [ctx, idx, usage] = await Promise.all([
        fetchWebmailContext(locale).catch(() => null),
        fetchSearchIndexStatus().catch(() => null),
        fetchMailboxUsage().catch(() => null),
      ])
      if (ctx) setContextData(ctx)
      if (idx) setSearchIndex(idx)
      if (usage) setUsageView(usage)
      if (!ctx && !idx && !usage) {
        setMetaError(t('states.errorDefaultBody'))
      }
    } catch (err) {
      setMetaError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setMetaLoading(false)
    }
  }, [locale, t])

  useEffect(() => {
    void loadUtilities()
  }, [loadUtilities])

  const folderOptions = useMemo(() => {
    const names = new Set<string>(STANDARD_MAIL_FOLDERS)
    for (const f of contextData?.folderCounts ?? []) names.add(f.folder)
    for (const f of usageView?.folders ?? []) names.add(f.folder)
    return [...names].map(folder => ({
      value: folder,
      label: mailFolderLabel(folder, locale),
    }))
  }, [contextData?.folderCounts, locale, usageView?.folders])

  const runSearch = async (cursor?: string | null) => {
    const q = searchQuery.trim()
    if (!q) {
      setSearchError(t('common.required'))
      return
    }
    if (cursor) setLoadingMore(true)
    else {
      setSearching(true)
      setSelectedUid(null)
      setMessageDetail(null)
      setAttachments(null)
    }
    setSearchError(null)

    try {
      const res = await searchMailbox({
        query: q,
        folder: searchFolder,
        limit: 20,
        cursor,
      })
      setSearchResults(prev => (cursor ? [...prev, ...res.messages] : res.messages))
      setSearchContext({
        folder: res.context.folder,
        uidValidity: res.context.uidValidity,
        query: res.context.query,
        totalMatches: res.page.totalMatches,
        nextCursor: res.page.nextCursor,
      })
    } catch (err) {
      setSearchError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setSearching(false)
      setLoadingMore(false)
    }
  }

  const openResultMessage = async (uid: number) => {
    if (!searchContext) return
    setSelectedUid(uid)
    setReadingMessage(true)
    setMessageDetail(null)
    setAttachments(null)
    setSearchError(null)
    try {
      const res = await readSearchMessage({
        uid,
        folder: searchContext.folder,
        uidValidity: searchContext.uidValidity,
      })
      setMessageDetail(res.message)
      setBodyTruncated(res.bodyTruncated)
      if (res.message.attachments && res.message.attachments.length > 0) {
        const manifest = await fetchAttachmentManifest(
          uid,
          searchContext.folder,
          searchContext.uidValidity,
        ).catch(() => null)
        if (manifest) setAttachments(manifest.attachments)
      }
    } catch (err) {
      setSearchError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setReadingMessage(false)
    }
  }

  const handleRebuildIndex = async () => {
    if (rebuilding) return
    setRebuilding(true)
    try {
      await rebuildSearchIndex()
      const idx = await fetchSearchIndexStatus().catch(() => null)
      if (idx) setSearchIndex(idx)
      pushToast({ title: mailText(locale, 'searchIndexQueued'), tone: 'ok' })
    } catch (err) {
      pushToast({
        title: t('states.errorDefaultTitle'),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setRebuilding(false)
    }
  }

  const storageColumns = useMemo<DataTableColumn<MailUsageFolder>[]>(() => [
    {
      id: 'folder',
      header: mailText(locale, 'storageFolderCol'),
      sortValue: row => row.name,
      mobileRole: 'primary',
      cell: (row) => (
        <span className="font-medium text-text">
          {mailFolderLabel(row.folder, locale)}
        </span>
      ),
    },
    {
      id: 'messages',
      header: mailText(locale, 'storageMessagesCol'),
      sortValue: row => row.messages ?? -1,
      numeric: true,
      mobileRole: 'metric',
      cell: (row) => (
        <Bdi>{row.messages !== null ? formatMailCount(row.messages, locale) : t('common.unavailable')}</Bdi>
      ),
    },
    {
      id: 'unread',
      header: mailText(locale, 'storageUnreadCol'),
      sortValue: row => row.unseen ?? -1,
      numeric: true,
      cell: (row) => (
        <Bdi>{row.unseen !== null ? formatMailCount(row.unseen, locale) : t('common.unavailable')}</Bdi>
      ),
    },
    {
      id: 'size',
      header: mailText(locale, 'storageSizeCol'),
      sortValue: row => (row.size.state === 'measured' ? row.size.bytes : -1),
      numeric: true,
      cell: (row) =>
        row.size.state === 'measured' ? (
          <Bdi>{formatMailBytes(row.size.bytes, locale)}</Bdi>
        ) : (
          <span className="text-muted">{t('common.unavailable')}</span>
        ),
    },
    {
      id: 'method',
      header: mailText(locale, 'storageMethodCol'),
      mobileRole: 'secondary',
      cell: (row) => (
        <StatusBadge
          tone={row.size.state === 'measured' ? 'ok' : 'neutral'}
          label={row.size.state === 'measured' ? mailText(locale, 'storageMeasuredStatus') : t('common.unavailable')}
        />
      ),
    },
  ], [locale, t])

  const stats = useMemo<StatItem[]>(() => {
    const quotaText =
      usageView?.quota.state === 'read'
        ? usageView.quota.limitBytes !== null
          ? mailText(locale, 'quotaUsedOf', {
              used: formatMailBytes(usageView.quota.usedBytes, locale),
              limit: formatMailBytes(usageView.quota.limitBytes, locale),
            })
          : formatMailBytes(usageView.quota.usedBytes, locale)
        : contextData?.quotaUsedBytes !== null && contextData?.quotaUsedBytes !== undefined
          ? formatMailBytes(contextData.quotaUsedBytes, locale)
          : t('common.unavailable')

    return [
      {
        id: 'quota',
        label: mailText(locale, 'quota'),
        value: <Bdi>{quotaText}</Bdi>,
      },
      {
        id: 'folders',
        label: mailText(locale, 'folderTotalCount'),
        value: (
          <Bdi>
            {usageView
              ? formatMailCount(usageView.folders.length, locale)
              : contextData?.folderCounts
                ? formatMailCount(contextData.folderCounts.length, locale)
                : '—'}
          </Bdi>
        ),
      },
      {
        id: 'autoresponder',
        label: mailText(locale, 'autoresponderLabel'),
        value:
          contextData?.vacationEnabled === true
            ? t('common.enabled')
            : contextData?.vacationEnabled === false
              ? t('common.disabled')
              : t('common.unavailable'),
        badge: {
          tone: contextData?.vacationEnabled ? 'warn' : 'neutral',
          label: contextData?.vacationEnabled ? t('common.active') : t('common.disabled'),
        },
      },
      {
        id: 'filters',
        label: mailText(locale, 'sieveRulesLabel'),
        value: (
          <Bdi>
            {contextData?.sieveRules
              ? formatMailCount(contextData.sieveRules.length, locale)
              : '—'}
          </Bdi>
        ),
      },
    ]
  }, [contextData, locale, t, usageView])

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={activeMailbox ? <StatusBadge tone="ok" label={activeMailbox} /> : undefined}
        primaryAction={{
          label: mailText(locale, 'refresh'),
          icon: <RotateCw className="size-4" />,
          disabled: metaLoading,
          onClick: () => void loadUtilities(),
        }}
      />

      {metaError && <ErrorState message={metaError} onRetry={() => void loadUtilities()} />}

      <Tabs
        value={activeTab}
        onValueChange={setActiveTab}
        items={[
          {
            value: 'search',
            label: mailText(locale, 'tabSearch'),
            content: (
              <div className="space-y-6">
                <Card>
                  <CardHeader
                    title={mailText(locale, 'searchCardTitle')}
                    subtitle={mailText(locale, 'searchCardDesc')}
                  />
                  <CardBody>
                    <form
                      role="search"
                      onSubmit={(e) => {
                        e.preventDefault()
                        void runSearch()
                      }}
                      className="grid grid-cols-1 sm:grid-cols-[minmax(0,1fr)_200px_auto] gap-4 items-end"
                    >
                      <Field label={mailText(locale, 'searchQueryLabel')} required>
                        {({ id, describedBy }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            type="search"
                            dir="auto"
                            value={searchQuery}
                            onChange={(e) => setSearchQuery(e.target.value)}
                            placeholder={mailText(locale, 'searchPlaceholder')}
                            maxLength={256}
                          />
                        )}
                      </Field>
                      <Field label={mailText(locale, 'searchFolderLabel')}>
                        {({ id, describedBy }) => (
                          <Select
                            id={id}
                            ariaDescribedBy={describedBy}
                            value={searchFolder}
                            onValueChange={setSearchFolder}
                            options={folderOptions}
                          />
                        )}
                      </Field>
                      <div className="flex items-center gap-2">
                        <Button
                          type="submit"
                          variant="primary"
                          loading={searching}
                          disabled={searching || !searchQuery.trim()}
                          leadingIcon={<Search className="size-4" />}
                        >
                          {mailText(locale, 'searchRun')}
                        </Button>
                        {searchContext && (
                          <Button
                            variant="secondary"
                            onClick={() => {
                              setSearchQuery('')
                              setSearchResults([])
                              setSearchContext(null)
                              setSelectedUid(null)
                              setMessageDetail(null)
                              setAttachments(null)
                            }}
                          >
                            {mailText(locale, 'clearSearch')}
                          </Button>
                        )}
                      </div>
                    </form>
                  </CardBody>
                </Card>

                {searchError && <ErrorState message={searchError} />}

                {searchContext && (
                  <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
                    <Card className="lg:col-span-5" flush>
                      <div className="p-4 border-b border-line flex items-center justify-between gap-2">
                        <h2 className="m-0 text-[16px] leading-[24px] font-semibold text-text">
                          {mailText(locale, 'searchMatchCount', {
                            shown: formatMailCount(searchResults.length, locale),
                            total: formatMailCount(searchContext.totalMatches, locale),
                          })}
                        </h2>
                      </div>
                      {searchResults.length === 0 ? (
                        <EmptyState
                          title={mailText(locale, 'emptyFilterTitle')}
                          description={mailText(locale, 'searchNoMatches')}
                        />
                      ) : (
                        <ul className="m-0 p-0 list-none divide-y divide-line max-h-[480px] overflow-y-auto">
                          {searchResults.map(item => (
                            <li key={item.uid}>
                              <button
                                type="button"
                                onClick={() => void openResultMessage(item.uid)}
                                aria-current={selectedUid === item.uid ? 'true' : undefined}
                                className={`w-full text-start p-3 cursor-pointer space-y-1 transition-colors ${
                                  selectedUid === item.uid ? 'bg-accent-soft' : 'hover:bg-subtle'
                                }`}
                              >
                                <div className="flex items-center justify-between gap-2">
                                  <span className="font-semibold text-[14px] text-text truncate">
                                    <Bdi>{item.fromName || item.from}</Bdi>
                                  </span>
                                  <span className="text-[12px] text-muted tabular-nums shrink-0">
                                    <span data-ds-ts="true">
                                      <Bdi>{formatMailTimestamp(item.receivedAt, locale, timeZone)}</Bdi>
                                    </span>
                                  </span>
                                </div>
                                <div dir="auto" className="text-[13px] font-medium text-text-2 truncate">
                                  {item.subject || mailText(locale, 'noSubject')}
                                </div>
                                {item.preview && (
                                  <div dir="auto" className="text-[12px] text-muted truncate">
                                    {item.preview}
                                  </div>
                                )}
                              </button>
                            </li>
                          ))}
                        </ul>
                      )}
                      {searchContext.nextCursor && (
                        <div className="p-3 border-t border-line bg-subtle flex justify-end">
                          <Button
                            variant="secondary"
                            size="sm"
                            loading={loadingMore}
                            onClick={() => void runSearch(searchContext.nextCursor)}
                          >
                            {mailText(locale, 'searchMoreResults')}
                          </Button>
                        </div>
                      )}
                    </Card>

                    <Card className="lg:col-span-7">
                      {readingMessage ? (
                        <div className="space-y-3" aria-busy="true">
                          <Skeleton heightClass="h-6" widthClass="w-2/3" />
                          <Skeleton heightClass="h-40" />
                        </div>
                      ) : !messageDetail ? (
                        <EmptyState
                          title={mailText(locale, 'noSelectionTitle')}
                          description={mailText(locale, 'noSelectionBody')}
                        />
                      ) : (
                        <div className="space-y-4">
                          <div className="flex flex-wrap items-start justify-between gap-3 pb-3 border-b border-line">
                            <h2 dir="auto" className="m-0 text-[20px] leading-[26px] font-semibold text-text">
                              {messageDetail.subject || mailText(locale, 'noSubject')}
                            </h2>
                            <div className="flex flex-wrap gap-2">
                              <Button
                                variant="secondary"
                                size="sm"
                                leadingIcon={<Reply className="size-4 rtl:-scale-x-100" />}
                                onClick={() => {
                                  void navigate(
                                    `/mail/compose?mode=reply&uid=${messageDetail.uid}&folder=${encodeURIComponent(searchContext.folder)}`,
                                  )
                                }}
                              >
                                {mailText(locale, 'reply')}
                              </Button>
                              <Button
                                variant="ghost"
                                size="sm"
                                trailingIcon={<ExternalLink className="size-4" />}
                                onClick={() => {
                                  void navigate(
                                    `/mail/inbox?folder=${encodeURIComponent(searchContext.folder)}&uid=${messageDetail.uid}`,
                                  )
                                }}
                              >
                                {mailText(locale, 'folderOpenInbox')}
                              </Button>
                            </div>
                          </div>

                          <dl className="m-0 grid grid-cols-1 sm:grid-cols-2 gap-2 text-[13px] leading-[20px]">
                            <div>
                              <dt className="text-muted">{mailText(locale, 'from')}</dt>
                              <dd className="m-0 font-mono text-text-2 break-all">
                                <Bdi>{messageDetail.from}</Bdi>
                              </dd>
                            </div>
                            <div>
                              <dt className="text-muted">{mailText(locale, 'received')}</dt>
                              <dd className="m-0 text-text-2 tabular-nums">
                                <span data-ds-ts="true">
                                  <Bdi>{formatMailTimestamp(messageDetail.receivedAt, locale, timeZone)}</Bdi>
                                </span>
                              </dd>
                            </div>
                          </dl>

                          {bodyTruncated && (
                            <p className="m-0 text-[12px] text-warn" role="note">
                              {mailText(locale, 'searchBodyTruncated')}
                            </p>
                          )}

                          <div
                            dir="auto"
                            className="whitespace-pre-wrap break-words text-[14px] leading-[22px] text-text border-t border-line pt-4"
                          >
                            {messageDetail.body}
                          </div>

                          {attachments && attachments.length > 0 && (
                            <div className="border-t border-line pt-4 space-y-2">
                              <h3 className="m-0 text-[14px] font-semibold text-text">
                                {mailText(locale, 'attachmentsHeading')}
                              </h3>
                              <ul className="m-0 p-0 list-none flex flex-wrap gap-2">
                                {attachments.map(att => (
                                  <li key={att.downloadPath}>
                                    <a
                                      href={att.downloadPath}
                                      download={att.filename}
                                      className="ds-btn ds-btn--secondary ds-btn--sm no-underline"
                                    >
                                      <Paperclip className="size-3.5" aria-hidden="true" />
                                      <Bdi>{att.filename}</Bdi>
                                      <Download className="size-3.5" aria-hidden="true" />
                                    </a>
                                  </li>
                                ))}
                              </ul>
                            </div>
                          )}
                        </div>
                      )}
                    </Card>
                  </div>
                )}
              </div>
            ),
          },
          {
            value: 'index-storage',
            label: mailText(locale, 'tabIndexStorage'),
            content: (
              <div className="space-y-6">
                {usageView && (
                  <DataTable
                    rows={usageView.folders}
                    columns={storageColumns}
                    getRowId={row => row.folder}
                    getRowLabel={row => row.name}
                    searchable
                  />
                )}

                <Card>
                  <CardHeader
                    title={mailText(locale, 'searchIndexCardTitle')}
                    actions={
                      <Button
                        variant="primary"
                        size="sm"
                        loading={rebuilding}
                        disabled={
                          rebuilding ||
                          searchIndex?.fts !== 'configured' ||
                          searchIndex?.jobsAvailable !== true
                        }
                        leadingIcon={<Database className="size-4" />}
                        onClick={() => void handleRebuildIndex()}
                      >
                        {mailText(locale, 'searchIndexRebuild')}
                      </Button>
                    }
                  />
                  <CardBody>
                    <dl className="m-0 grid grid-cols-1 sm:grid-cols-2 gap-4 text-[13px] leading-[20px]">
                      <div className="space-y-1">
                        <dt className="text-muted">{mailText(locale, 'searchIndexStatusLabel')}</dt>
                        <dd className="m-0">
                          <StatusBadge
                            tone={searchIndex?.fts === 'configured' ? 'ok' : 'neutral'}
                            label={
                              searchIndex?.fts === 'configured'
                                ? mailText(locale, 'searchIndexConfigured')
                                : searchIndex?.fts === 'not_configured'
                                  ? mailText(locale, 'searchIndexNotConfigured')
                                  : t('common.unavailable')
                            }
                          />
                        </dd>
                      </div>
                      <div className="space-y-1">
                        <dt className="text-muted">{mailText(locale, 'searchIndexJobLabel')}</dt>
                        <dd className="m-0 text-text-2">
                          {searchIndex?.job ? (
                            <span className="inline-flex items-center gap-2">
                              <span>{searchIndex.job.status}</span>
                              {searchIndex.job.finishedAt && (
                                <span data-ds-ts="true">
                                  <Bdi>{formatMailTimestamp(searchIndex.job.finishedAt, locale, timeZone)}</Bdi>
                                </span>
                              )}
                            </span>
                          ) : (
                            mailText(locale, 'searchIndexNever')
                          )}
                        </dd>
                      </div>
                    </dl>
                  </CardBody>
                </Card>
              </div>
            ),
          },
          {
            value: 'schedule',
            label: mailText(locale, 'tabScheduleQueue'),
            content: (
              <div className="space-y-6">
                <StatStrip items={stats} />
                <Card>
                  <CardHeader
                    title={mailText(locale, 'snoozeCardTitle')}
                    actions={
                      <StatusBadge
                        tone="neutral"
                        icon={<Clock className="size-3.5" aria-hidden="true" />}
                        label={mailText(locale, 'snoozeStatusLabel')}
                      />
                    }
                  />
                  <CardBody>
                    <p className="mt-0 mb-4 text-[14px] leading-[22px] text-text-2">
                      {mailText(locale, 'snoozeBody')}
                    </p>
                    <div className="flex flex-wrap gap-2">
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/inbox?folder=Drafts')}
                      >
                        {mailText(locale, 'openDrafts')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/settings/autoresponder')}
                      >
                        {mailText(locale, 'openAutoresponder')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/tools/disk-usage')}
                      >
                        {mailText(locale, 'openDiskUsage')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/settings/forwarders')}
                      >
                        {mailText(locale, 'openForwarders')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/settings/spam')}
                      >
                        {mailText(locale, 'openSpamSettings')}
                      </Button>
                    </div>
                  </CardBody>
                </Card>
              </div>
            ),
          },
        ]}
      />
    </div>
  )
}
