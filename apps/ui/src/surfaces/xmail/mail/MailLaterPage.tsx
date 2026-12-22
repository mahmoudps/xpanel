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
import { useMemo, useRef, useState } from 'react'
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
import { useLiveResource } from '../../../lib/live-resource.ts'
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
  MailUsageFolder,
  WorkspacePageProps,
} from './types.ts'
import { stateLabel } from '../../../lib/state-labels.ts'

export function MailLaterPage({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { mailbox: authMailbox, me } = useAuth()
  const { pushToast } = useToast()
  const navigate = useNavigate()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const [activeTab, setActiveTab] = useState<string>('search')
  const {
    data: meta,
    loading: metaLoading,
    error: metaFailure,
    reload: loadUtilities,
  } = useLiveResource(
    async () => {
      const [ctx, idx, usage] = await Promise.allSettled([
        fetchWebmailContext(locale),
        fetchSearchIndexStatus(),
        fetchMailboxUsage(),
      ])
      if (ctx.status === 'rejected' && idx.status === 'rejected' && usage.status === 'rejected') throw ctx.reason
      return { ctx, idx, usage }
    },
    { topics: ['state', 'job', 'mail.received', 'mail.flags', 'mail.changed'], deps: [locale] },
  )
  const failureText = (err: unknown) => (err instanceof Error && err.message) || t('states.errorDefaultBody')
  const contextData = meta?.ctx.status === 'fulfilled' ? meta.ctx.value : null
  const contextError = meta?.ctx.status === 'rejected' ? failureText(meta.ctx.reason) : null
  const dateFormat = contextData?.preferences?.dateFormat
  const timeZone = dateFormat === 'utc' ? 'UTC' : dateFormat ?? me?.personalPreferences?.timeZone
  const searchIndex = meta?.idx.status === 'fulfilled' ? meta.idx.value : null
  const searchIndexError = meta?.idx.status === 'rejected' ? failureText(meta.idx.reason) : null
  const usageView = meta?.usage.status === 'fulfilled' ? meta.usage.value : null
  const usageError = meta?.usage.status === 'rejected' ? failureText(meta.usage.reason) : null
  const metaError = metaFailure ? failureText(metaFailure) : null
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

  const readGeneration = useRef(0)
  const [selectedUid, setSelectedUid] = useState<number | null>(null)
  const [readingMessage, setReadingMessage] = useState<boolean>(false)
  const [messageDetail, setMessageDetail] = useState<MailMessageDetail | null>(null)
  const [bodyTruncated, setBodyTruncated] = useState<boolean>(false)
  const [attachments, setAttachments] = useState<readonly AttachmentManifestItem[] | null>(null)
  const [attachmentsError, setAttachmentsError] = useState<string | null>(null)

  const activeMailbox = contextData?.mailbox || authMailbox || ''

  const folderOptions = useMemo(() => {
    const names = new Set<string>(STANDARD_MAIL_FOLDERS)
    for (const f of contextData?.folderCounts ?? []) names.add(f.folder)
    for (const f of usageView?.folders ?? []) names.add(f.folder)
    return [...names].map(folder => ({
      value: folder,
      label: mailFolderLabel(folder, locale),
    }))
  }, [contextData?.folderCounts, locale, usageView?.folders])

  const clearResults = () => {
    readGeneration.current++
    setSearchContext(null)
    setSearchResults([])
    setSelectedUid(null)
    setReadingMessage(false)
    setMessageDetail(null)
    setAttachments(null)
    setAttachmentsError(null)
    setSearchError(null)
  }

  const runSearch = async (cursor?: string | null) => {
    if (searching || loadingMore) return
    const q = searchQuery.trim()
    if (!q) {
      setSearchError(t('common.required'))
      return
    }
    if (cursor) setLoadingMore(true)
    else {
      setSearching(true)
      clearResults()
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
    const token = ++readGeneration.current
    setSelectedUid(uid)
    setReadingMessage(true)
    setMessageDetail(null)
    setAttachments(null)
    setAttachmentsError(null)
    setSearchError(null)
    try {
      const res = await readSearchMessage({
        uid,
        folder: searchContext.folder,
        uidValidity: searchContext.uidValidity,
      })
      if (token !== readGeneration.current) return
      setMessageDetail(res.message)
      setBodyTruncated(res.bodyTruncated)
      if (res.message.attachments && res.message.attachments.length > 0) {
        try {
          const manifest = await fetchAttachmentManifest(uid, searchContext.folder, searchContext.uidValidity)
          if (token === readGeneration.current) setAttachments(manifest.attachments)
        } catch (err) {
          if (token === readGeneration.current) setAttachmentsError(failureText(err))
        }
      }
    } catch (err) {
      if (token === readGeneration.current) setSearchError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      if (token === readGeneration.current) setReadingMessage(false)
    }
  }

  const handleRebuildIndex = async () => {
    if (rebuilding) return
    setRebuilding(true)
    try {
      await rebuildSearchIndex()
      await loadUtilities()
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
        badge: contextData
          ? {
              tone: contextData.vacationEnabled ? 'warn' : 'neutral',
              label: contextData.vacationEnabled ? t('common.active') : t('common.disabled'),
            }
          : undefined,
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
        statusPill={activeMailbox ? <StatusBadge tone="neutral" label={activeMailbox} /> : undefined}
        primaryAction={{
          label: mailText(locale, 'refresh'),
          icon: <RotateCw className="size-4" />,
          disabled: metaLoading,
          onClick: () => void loadUtilities(),
        }}
      />

      {metaError && <ErrorState message={metaError} onRetry={() => void loadUtilities()} />}
      {contextError && (
        <ErrorState tone="warn" title={t('states.partialDataTitle')} message={contextError} onRetry={() => void loadUtilities()} />
      )}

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
                      className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-[minmax(0,1fr)_minmax(0,13rem)_auto] gap-4 items-end"
                    >
                      <Field label={mailText(locale, 'searchQueryLabel')} required>
                        {({ id, describedBy }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            type="search"
                            dir="auto"
                            value={searchQuery}
                            disabled={searching || loadingMore}
                            onChange={event => {
                              clearResults()
                              setSearchQuery(event.target.value)
                            }}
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
                            disabled={searching || loadingMore}
                            onValueChange={folder => {
                              clearResults()
                              setSearchFolder(folder)
                            }}
                            options={folderOptions}
                          />
                        )}
                      </Field>
                      <div className="flex flex-wrap items-center gap-2 sm:col-span-2 lg:col-span-1">
                        <Button
                          type="submit"
                          variant="primary"
                          loading={searching}
                          disabled={searching || loadingMore || !searchQuery.trim()}
                          leadingIcon={<Search className="size-4" />}
                        >
                          {mailText(locale, 'searchRun')}
                        </Button>
                        {searchContext && (
                          <Button
                            variant="secondary"
                            disabled={loadingMore}
                            onClick={() => {
                              setSearchQuery('')
                              clearResults()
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
                    <Card className={searchResults.length ? 'lg:col-span-5' : 'lg:col-span-12'} flush>
                      <div className="p-4 border-b border-line flex items-center justify-between gap-2">
                        <h2 className="text-[16px] leading-[24px] font-semibold text-text">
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
                        <ul className="p-0 list-none divide-y divide-line max-h-[48dvh] lg:max-h-[65dvh] overflow-y-auto">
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
                                <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                                  <span className="min-w-0 grow basis-24 font-semibold text-[14px] text-text truncate">
                                    <Bdi>{item.fromName || item.from}</Bdi>
                                  </span>
                                  <span className="min-w-0 text-[12px] text-muted tabular-nums">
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

                    {searchResults.length > 0 && <Card className="lg:col-span-7">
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
                            <h2 dir="auto" className="text-[20px] leading-[26px] font-semibold text-text">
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

                          <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[13px] leading-(--ds-lh-13) [&>div]:space-y-2">
                            <div>
                              <dt className="text-muted">{mailText(locale, 'from')}</dt>
                              <dd className="font-mono text-text-2 break-all">
                                <Bdi>{messageDetail.from}</Bdi>
                              </dd>
                            </div>
                            <div>
                              <dt className="text-muted">{mailText(locale, 'received')}</dt>
                              <dd className="text-text-2 tabular-nums">
                                <span data-ds-ts="true">
                                  <Bdi>{formatMailTimestamp(messageDetail.receivedAt, locale, timeZone)}</Bdi>
                                </span>
                              </dd>
                            </div>
                          </dl>

                          {bodyTruncated && (
                            <p className="text-[12px] text-warn" role="note">
                              {mailText(locale, 'searchBodyTruncated')}
                            </p>
                          )}

                          <div
                            dir="auto"
                            className="whitespace-pre-wrap break-words text-[14px] leading-[22px] text-text border-t border-line pt-4"
                          >
                            {messageDetail.body}
                          </div>

                          {attachmentsError && (
                            <ErrorState tone="warn" title={t('states.partialDataTitle')} message={attachmentsError} />
                          )}
                          {attachments && attachments.length > 0 && (
                            <div className="border-t border-line pt-4 space-y-2">
                              <h3 className="text-[14px] font-semibold text-text">
                                {mailText(locale, 'attachmentsHeading')}
                              </h3>
                              <ul className="p-0 list-none flex flex-wrap gap-2">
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
                    </Card>}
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
                {usageError && (
                  <ErrorState tone="warn" title={t('states.partialDataTitle')} message={usageError} onRetry={() => void loadUtilities()} />
                )}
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
                    {searchIndexError ? (
                      <ErrorState tone="warn" title={t('states.partialDataTitle')} message={searchIndexError} onRetry={() => void loadUtilities()} />
                    ) : (
                      <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[13px] leading-[20px]">
                        <div className="space-y-1">
                          <dt className="text-muted">{mailText(locale, 'searchIndexStatusLabel')}</dt>
                          <dd>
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
                          <dd className="text-text-2">
                            {searchIndex?.job ? (
                              <span className="inline-flex items-center gap-2">
                                <span>{stateLabel(locale, searchIndex.job.status)}</span>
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
                    )}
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
                    <p className="mb-4 text-[14px] leading-[22px] text-text-2">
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
