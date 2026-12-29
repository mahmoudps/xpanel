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
  Columns,
  DataTable,
  type DataTableColumn,
  EmptyState,
  ErrorState,
  Field,
  Form,
  Input,
  IsolatedText,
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
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import {
  formatMailBytes,
  formatMailCount,
  formatMailTimestamp,
  ROW_EDGE,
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
import { STANDARD_MAIL_FOLDERS } from './standard-folders.ts'
import './messages.ts'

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
  const messagePane = useRef<HTMLElement>(null)
  const [selectedUid, setSelectedUid] = useState<number | null>(null)
  const [readingMessage, setReadingMessage] = useState<boolean>(false)
  const [messageDetail, setMessageDetail] = useState<MailMessageDetail | null>(null)
  const [bodyTruncated, setBodyTruncated] = useState<boolean>(false)
  const [attachments, setAttachments] = useState<readonly AttachmentManifestItem[] | null>(null)
  const [attachmentsError, setAttachmentsError] = useState<string | null>(null)

  const activeMailbox = contextData?.mailbox || authMailbox || ''
  const paneLabel = readingMessage ? t('common.loading')
    : messageDetail ? messageDetail.subject || translate(locale, 'xmailMail.noSubject')
      : translate(locale, 'xmailMail.noSelectionTitle')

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
    // On a phone the message opens under the list; beside it nothing has to move.
    requestAnimationFrame(() => {
      messagePane.current?.focus({ preventScroll: true })
      messagePane.current?.scrollIntoView({ block: 'nearest' })
    })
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
      pushToast({ title: translate(locale, 'xmailMail.searchIndexQueued'), tone: 'ok' })
    } catch (err) {
      pushToast({
        title: t('states.actionFailed', { action: t('xmailMail.searchIndexRebuild') }),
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
      header: translate(locale, 'xmailMail.storageFolderCol'),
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
      header: translate(locale, 'xmailMail.storageMessagesCol'),
      sortValue: row => row.messages ?? -1,
      numeric: true,
      mobileRole: 'metric',
      cell: (row) => (
        <Bdi>{row.messages !== null ? formatMailCount(row.messages, locale) : t('common.unavailable')}</Bdi>
      ),
    },
    {
      id: 'unread',
      header: translate(locale, 'xmailMail.storageUnreadCol'),
      sortValue: row => row.unseen ?? -1,
      numeric: true,
      cell: (row) => (
        <Bdi>{row.unseen !== null ? formatMailCount(row.unseen, locale) : t('common.unavailable')}</Bdi>
      ),
    },
    {
      id: 'size',
      header: translate(locale, 'xmailMail.storageSizeCol'),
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
      header: translate(locale, 'xmailMail.storageMethodCol'),
      mobileRole: 'secondary',
      cell: (row) => (
        <StatusBadge
          tone={row.size.state === 'measured' ? 'ok' : 'neutral'}
          label={row.size.state === 'measured' ? translate(locale, 'xmailMail.storageMeasuredStatus') : t('common.unavailable')}
        />
      ),
    },
  ], [locale, t])

  const stats = useMemo<StatItem[]>(() => {
    const quota = usageView?.quota.state === 'read' ? usageView.quota : null
    const usedBytes = quota?.usedBytes ?? contextData?.quotaUsedBytes ?? null
    const used = usedBytes === null ? null : formatMailBytes(usedBytes, locale)
    const limit = used === null || quota?.limitBytes == null ? null : formatMailBytes(quota.limitBytes, locale)

    return [
      {
        id: 'quota',
        label: translate(locale, 'xmailMail.quota'),
        value: used === null ? t('common.unavailable') : <Bdi>{used}</Bdi>,
        helper: used !== null && limit !== null
          ? <IsolatedText text={translate(locale, 'xmailMail.quotaUsedOf', { used, limit })} tokens={[used, limit]} />
          : undefined,
      },
      {
        id: 'folders',
        label: translate(locale, 'xmailMail.folderTotalCount'),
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
        label: translate(locale, 'xmailMail.autoresponderLabel'),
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
        label: translate(locale, 'xmailMail.sieveRulesLabel'),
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
          label: translate(locale, 'xmailMail.refresh'),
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
            label: translate(locale, 'xmailMail.tabSearch'),
            content: (
              <div className="space-y-6">
                <Card>
                  <CardHeader
                    title={translate(locale, 'xmailMail.searchCardTitle')}
                    subtitle={translate(locale, 'xmailMail.searchCardDesc')}
                  />
                  <CardBody>
                    <Form
                      role="search"
                      onSubmit={(e) => {
                        e.preventDefault()
                        void runSearch()
                      }}
                      className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-[minmax(0,1fr)_minmax(0,13rem)_auto] gap-4 items-end"
                    >
                      <Field label={translate(locale, 'xmailMail.searchQueryLabel')} required>
                        {({ id, describedBy }) => (
                          <Input
                            id={id}
                            aria-describedby={describedBy}
                            type="search"
                            dir={searchQuery ? 'auto' : undefined}
                            value={searchQuery}
                            disabled={searching || loadingMore}
                            onChange={event => {
                              clearResults()
                              setSearchQuery(event.target.value)
                            }}
                            placeholder={translate(locale, 'xmailMail.searchPlaceholder')}
                            maxLength={256}
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xmailMail.searchFolderLabel')}>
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
                          {translate(locale, 'xmailMail.searchRun')}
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
                            {translate(locale, 'xmailMail.clearSearch')}
                          </Button>
                        )}
                      </div>
                    </Form>
                  </CardBody>
                </Card>

                {searchError && <ErrorState failedAction={translate(locale, 'xmailMail.searchRun')} message={searchError} />}

                {searchContext && (
                  <Columns split="5:7">
                    <Card flush>
                      <div className="p-4 border-b border-line flex items-center justify-between gap-2">
                        <h2 className="text-[16px] leading-[24px] font-semibold text-text">
                          {translate(locale, 'xmailMail.searchMatchCount', {
                            shown: formatMailCount(searchResults.length, locale),
                            total: formatMailCount(searchContext.totalMatches, locale),
                          })}
                        </h2>
                      </div>
                      {searchResults.length === 0 ? (
                        <EmptyState
                          title={translate(locale, 'xmailMail.emptyFilterTitle')}
                          description={translate(locale, 'xmailMail.searchNoMatches')}
                        />
                      ) : (
                        <ul className="p-0 list-none divide-y divide-line @min-[50rem]/page:max-h-[65dvh] @min-[50rem]/page:overflow-y-auto">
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
                                <div dir="auto" className={`text-[13px] font-medium text-text-2 truncate ${ROW_EDGE}`}>
                                  {item.subject || translate(locale, 'xmailMail.noSubject')}
                                </div>
                                {item.preview && (
                                  <div dir="auto" className={`text-[12px] text-muted truncate ${ROW_EDGE}`}>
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
                            {translate(locale, 'xmailMail.searchMoreResults')}
                          </Button>
                        </div>
                      )}
                    </Card>

                    {searchResults.length > 0 && (
                      <article
                        ref={messagePane}
                        tabIndex={-1}
                        aria-label={paneLabel}
                        className={`rounded-card ${selectedUid === null ? '' : 'min-h-dvh @min-[50rem]/page:min-h-0'}`}
                      >
                        <Card>
                          {readingMessage ? (
                            <div className="space-y-3" aria-busy="true">
                              <Skeleton heightClass="h-6" widthClass="w-2/3" />
                              <Skeleton heightClass="h-40" />
                            </div>
                          ) : !messageDetail ? (
                            <EmptyState
                              title={translate(locale, 'xmailMail.noSelectionTitle')}
                              description={translate(locale, 'xmailMail.noSelectionBody')}
                            />
                          ) : (
                            <div className="space-y-4">
                              <div className="flex flex-wrap items-start justify-between gap-3 pb-3 border-b border-line">
                                <h2 dir="auto" className={`text-[20px] leading-[26px] font-semibold text-text ${ROW_EDGE}`}>
                                  {messageDetail.subject || translate(locale, 'xmailMail.noSubject')}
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
                                    {translate(locale, 'xmailMail.reply')}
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
                                    {translate(locale, 'xmailMail.folderOpenInbox')}
                                  </Button>
                                </div>
                              </div>

                              <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[13px] leading-(--ds-lh-13) wrap-anywhere [&>div]:space-y-2">
                                <div>
                                  <dt className="text-muted">{translate(locale, 'xmailMail.from')}</dt>
                                  <dd className="font-mono text-text-2">
                                    <Bdi>{messageDetail.from}</Bdi>
                                  </dd>
                                </div>
                                <div>
                                  <dt className="text-muted">{translate(locale, 'xmailMail.received')}</dt>
                                  <dd className="text-text-2 tabular-nums">
                                    <span data-ds-ts="true">
                                      <Bdi>{formatMailTimestamp(messageDetail.receivedAt, locale, timeZone)}</Bdi>
                                    </span>
                                  </dd>
                                </div>
                              </dl>

                              {bodyTruncated && (
                                <p className="text-[12px] text-warn" role="note">
                                  {translate(locale, 'xmailMail.searchBodyTruncated')}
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
                                    {translate(locale, 'xmailMail.attachmentsHeading')}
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
                                          <bdi dir="auto" className="min-w-0 wrap-anywhere text-start">{att.filename}</bdi>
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
                      </article>
                    )}
                  </Columns>
                )}
              </div>
            ),
          },
          {
            value: 'index-storage',
            label: translate(locale, 'xmailMail.tabIndexStorage'),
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
                    getRowLabel={row => mailFolderLabel(row.name, locale)}
                    searchable
                  />
                )}

                <Card>
                  <CardHeader
                    title={translate(locale, 'xmailMail.searchIndexCardTitle')}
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
                        {translate(locale, 'xmailMail.searchIndexRebuild')}
                      </Button>
                    }
                  />
                  <CardBody>
                    {searchIndexError ? (
                      <ErrorState tone="warn" title={t('states.partialDataTitle')} message={searchIndexError} onRetry={() => void loadUtilities()} />
                    ) : (
                      <dl className="grid grid-cols-1 sm:grid-cols-2 gap-4 text-[13px] leading-[20px]">
                        <div className="space-y-1">
                          <dt className="text-muted">{translate(locale, 'xmailMail.searchIndexStatusLabel')}</dt>
                          <dd>
                            <StatusBadge
                              tone={searchIndex?.fts === 'configured' ? 'ok' : 'neutral'}
                              label={
                                searchIndex?.fts === 'configured'
                                  ? translate(locale, 'xmailMail.searchIndexConfigured')
                                  : searchIndex?.fts === 'not_configured'
                                    ? translate(locale, 'xmailMail.searchIndexNotConfigured')
                                    : t('common.unavailable')
                              }
                            />
                          </dd>
                        </div>
                        <div className="space-y-1">
                          <dt className="text-muted">{translate(locale, 'xmailMail.searchIndexJobLabel')}</dt>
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
                              translate(locale, 'xmailMail.searchIndexNever')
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
            label: translate(locale, 'xmailMail.tabScheduleQueue'),
            content: (
              <div className="space-y-6">
                <StatStrip items={stats} />
                <Card>
                  <CardHeader
                    title={translate(locale, 'xmailMail.snoozeCardTitle')}
                    actions={
                      <StatusBadge
                        tone="neutral"
                        icon={<Clock className="size-3.5" aria-hidden="true" />}
                        label={translate(locale, 'xmailMail.snoozeStatusLabel')}
                      />
                    }
                  />
                  <CardBody>
                    <p className="mb-4 text-[14px] leading-[22px] text-text-2">
                      {translate(locale, 'xmailMail.snoozeBody')}
                    </p>
                    <div className="flex flex-wrap gap-2">
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/inbox?folder=Drafts')}
                      >
                        {translate(locale, 'xmailMail.openDrafts')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/settings/autoresponder')}
                      >
                        {translate(locale, 'xmailMail.openAutoresponder')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/tools/disk-usage')}
                      >
                        {translate(locale, 'xmailMail.openDiskUsage')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/settings/forwarders')}
                      >
                        {translate(locale, 'xmailMail.openForwarders')}
                      </Button>
                      <Button
                        variant="secondary"
                        size="sm"
                        onClick={() => void navigate('/mail/settings/spam')}
                      >
                        {translate(locale, 'xmailMail.openSpamSettings')}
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
