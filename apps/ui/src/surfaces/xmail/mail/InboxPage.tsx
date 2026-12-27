import {
  Archive,
  ArrowLeft,
  ChevronRight,
  Download,
  FileText,
  Folder,
  FolderInput,
  Forward,
  Image as ImageIcon,
  Inbox,
  Paperclip,
  PenSquare,
  Reply,
  ReplyAll,
  RotateCcw,
  RotateCw,
  Search,
  Send,
  ShieldAlert,
  ShieldCheck,
  Star,
  Trash2,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react'
import { useLocation, useNavigate } from 'react-router'
import {
  ActionMenu,
  type ActionMenuItem,
  Bdi,
  Button,
  ConfirmDialog,
  EmptyState,
  ErrorState,
  Form,
  IsolatedText,
  PageHeader,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { ApiError } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { LiveRefreshController } from '../../../lib/live-refresh.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { mailFolderLabel } from '../../../lib/mail-folders.ts'
import { liveWsClient } from '../../../lib/ws-client.ts'
import { endedEarly, sendEach } from '../bulk.ts'
import {
  formatMailBytes,
  formatMailCount,
  formatMailTimestamp,
  ROW_EDGE,
} from './i18n-mail.ts'
import {
  deleteMessage,
  emptySpecialFolder,
  fetchAttachmentManifest,
  fetchFolderMessages,
  fetchImapFolders,
  fetchMessageDetail,
  fetchWebmailContext,
  isUncertainApiError,
  moveMessage,
  readSearchMessage,
  reportSpamOrHam,
  searchMailbox,
  sendMailMessage,
  updateMessageFlag,
} from './mail-api.ts'
import { newDisplayReports, ReceiptNotice } from './ReceiptNotice.tsx'
import type {
  AttachmentManifestItem,
  MailFolderCount,
  MailFolderView,
  MailMessageDetail,
  MailMessageSummary,
  WorkspacePageProps,
} from './types.ts'
import { STANDARD_MAIL_FOLDERS } from './standard-folders.ts'
import './messages.ts'

/** One message of a folder, safe against a mailbox whose numbers were given out anew. */
interface MessageTarget {
  readonly uid: number
  readonly uidValidity: number
}

type MailListFilter = 'all' | 'unread' | 'starred' | 'attachments' | 'reports'

const PAGE_LIMIT = 25
const MAIL_EVENT_TOPICS = ['mail.received', 'mail.flags', 'mail.changed'] as const
const MAILBOX_LIVE_TOPICS = ['state', 'job', ...MAIL_EVENT_TOPICS] as const

function resolveFolderFromLocation(search: string): string {
  const folder = new URLSearchParams(search).get('folder')?.trim()
  return !folder || folder.toUpperCase() === 'INBOX' ? 'INBOX' : folder
}

function folderIconFor(folder: string) {
  switch (folder.toLowerCase()) {
    case 'inbox':
      return <Inbox className="size-4 shrink-0" aria-hidden="true" />
    case 'sent':
      return <Send className="size-4 shrink-0" aria-hidden="true" />
    case 'drafts':
      return <FileText className="size-4 shrink-0" aria-hidden="true" />
    case 'junk':
    case 'spam':
      return <ShieldAlert className="size-4 shrink-0" aria-hidden="true" />
    case 'trash':
      return <Trash2 className="size-4 shrink-0" aria-hidden="true" />
    case 'archive':
      return <Archive className="size-4 shrink-0" aria-hidden="true" />
    default:
      return <Folder className="size-4 shrink-0" aria-hidden="true" />
  }
}

function appendPage(rows: readonly MailMessageSummary[], incoming: readonly MailMessageSummary[]) {
  const seen = new Set(rows.map(m => m.uid))
  return [...rows, ...incoming.filter(m => !seen.has(m.uid))]
}

function senderInitials(fromName?: string, fromAddr?: string): string {
  const source = (fromName || fromAddr || '?').trim()
  const parts = source.split(/\s+/).filter(Boolean)
  if (parts.length >= 2) {
    return `${parts[0]?.charAt(0) ?? ''}${parts[1]?.charAt(0) ?? ''}`.toUpperCase()
  }
  return source.slice(0, 2).toUpperCase() || '?'
}

function ListSkeleton() {
  return (
    <div className="p-4 space-y-3" aria-busy="true">
      {Array.from({ length: 3 }, (_, i) => (
        <div key={i} className="space-y-2 border-b border-line pb-3">
          <Skeleton heightClass="h-4" widthClass="w-3/5" />
          <Skeleton heightClass="h-3.5" widthClass="w-4/5" />
          <Skeleton heightClass="h-3" widthClass="w-2/3" />
        </div>
      ))}
    </div>
  )
}

export function InboxPage({ surface, page }: WorkspacePageProps) {
  const { locale, t, tPage } = useI18n()
  const { mailbox: authMailbox, me } = useAuth()
  const { pushToast } = useToast()
  const location = useLocation()
  const navigate = useNavigate()

  const pageTitle = tPage(surface, page.id, page.name)
  const activeFolder = resolveFolderFromLocation(location.search)
  const initialQuery = new URLSearchParams(location.search).get('q') ?? ''
  const initialUidParam = new URLSearchParams(location.search).get('uid')

  const { data: meta, reload: loadMeta } = useLiveResource(
    async () => {
      // Never throws: the message list opens once this resolves, and a failed part shows its own warning.
      const [ctx, folders] = await Promise.allSettled([fetchWebmailContext(locale), fetchImapFolders()])
      return { ctx, folders }
    },
    { topics: MAILBOX_LIVE_TOPICS, deps: [locale] },
  )
  const contextData = meta?.ctx.status === 'fulfilled' ? meta.ctx.value : null
  const imapFolders: readonly MailFolderView[] = meta?.folders.status === 'fulfilled' ? meta.folders.value.folders : []
  const metaFailure = [meta?.ctx, meta?.folders].find(r => r?.status === 'rejected')
  const metaError = metaFailure?.status === 'rejected'
    ? (metaFailure.reason instanceof Error && metaFailure.reason.message) || t('states.errorDefaultBody')
    : null

  const seenReports = useRef(new Set<string>())
  const [messages, setMessages] = useState<readonly MailMessageSummary[]>([])
  const [totalMessages, setTotalMessages] = useState<number | null>(null)
  const [hasMore, setHasMore] = useState<boolean>(false)
  const [nextOffset, setNextOffset] = useState<number | null>(null)
  // Only a folder's list names these: a search opened by a link offers both, and the server decides.
  const [canMove, setCanMove] = useState<boolean>(true)
  const [canFlag, setCanFlag] = useState<boolean>(true)

  const [listLoading, setListLoading] = useState<boolean>(true)
  const [loadingOlder, setLoadingOlder] = useState<boolean>(false)
  const [listError, setListError] = useState<{ message: string; hostGated: boolean; query?: string } | null>(null)

  const [filterMode, setFilterMode] = useState<MailListFilter>('all')
  const [searchInput, setSearchInput] = useState<string>(initialQuery)
  const [serverSearchState, setServerSearchState] = useState<{
    active: boolean
    query: string
    uidValidity: number
    totalMatches: number
    nextCursor: string | null
  } | null>(null)

  const [selectedUids, setSelectedUids] = useState<ReadonlySet<number>>(() => new Set())
  const [activeUid, setActiveUid] = useState<number | null>(null)
  const [activeMessage, setActiveMessage] = useState<MailMessageDetail | null>(null)
  const [readerLoading, setReaderLoading] = useState<boolean>(false)
  const [readerError, setReaderError] = useState<{ message: string; hostGated: boolean } | null>(null)

  const [attachments, setAttachments] = useState<readonly AttachmentManifestItem[] | null>(null)
  const [attachmentsLoading, setAttachmentsLoading] = useState<boolean>(false)
  const [attachmentsError, setAttachmentsError] = useState<string | null>(null)

  const [actionBusy, setActionBusy] = useState<boolean>(false)
  const [uncertainOutcome, setUncertainOutcome] = useState<boolean>(false)

  const [quickReplyText, setQuickReplyText] = useState<string>('')
  const [quickReplySending, setQuickReplySending] = useState<boolean>(false)

  const [confirmPermanentDelete, setConfirmPermanentDelete] = useState<
    | { kind: 'single'; uid: number; uidValidity: number; subject: string }
    | { kind: 'bulk'; targets: readonly MessageTarget[] }
    | { kind: 'empty'; folder: 'Trash' | 'Junk' }
    | null
  >(null)

  const listPane = useRef<HTMLElement>(null)
  const readerPane = useRef<HTMLElement>(null)
  const quickReplyField = useRef<HTMLTextAreaElement>(null)
  const searchField = useRef<HTMLInputElement>(null)
  const listGenerationRef = useRef(0)
  const readGenerationRef = useRef(0)
  const pageSize = contextData?.preferences?.messagesPerPage ?? PAGE_LIMIT
  const dateFormat = contextData?.preferences?.dateFormat
  const timeZone = dateFormat === 'utc' ? 'UTC' : dateFormat ?? me?.personalPreferences?.timeZone
  const activeMailbox = contextData?.mailbox || authMailbox || ''

  const openMessageByUid = useCallback(
    async (
      uid: number,
      folder: string,
      options?: { allowRemoteImages?: boolean; searchUidValidity?: number },
    ) => {
      const token = ++readGenerationRef.current
      setActiveUid(uid)
      setReaderLoading(true)
      setReaderError(null)
      setAttachments(null)
      setAttachmentsLoading(false)
      setAttachmentsError(null)
      if (!options?.allowRemoteImages) setQuickReplyText('')

      try {
        let detail: MailMessageDetail
        if (options?.searchUidValidity !== undefined && !options.allowRemoteImages) {
          const searchRes = await readSearchMessage({
            uid,
            folder,
            uidValidity: options.searchUidValidity,
          })
          detail = { ...searchRes.message, uidValidity: searchRes.context.uidValidity, uidValidityObserved: true }
        } else {
          const res = await fetchMessageDetail(uid, folder, options?.allowRemoteImages === true)
          detail = res.message
        }
        if (token !== readGenerationRef.current) return
        setActiveMessage(detail)
        setMessages(prev =>
          prev.map(item => item.uid === uid && item.uidValidity === detail.uidValidity
            ? { ...item, unread: detail.unread, flagged: detail.flagged, readReceipt: detail.readReceipt ?? null,
                attachments: detail.attachments ?? item.attachments }
            : item),
        )

        if (detail.attachments && detail.attachments.length > 0 && detail.uidValidityObserved && detail.uidValidity) {
          setAttachmentsLoading(true)
          fetchAttachmentManifest(uid, folder, detail.uidValidity)
            .then((manifest) => {
              if (token !== readGenerationRef.current) return
              setAttachments(manifest.attachments)
            })
            .catch(() => {
              if (token !== readGenerationRef.current) return
              setAttachmentsError(translate(locale, 'xmailMail.attachmentExpired'))
            })
            .finally(() => {
              if (token === readGenerationRef.current) setAttachmentsLoading(false)
            })
        }
      } catch (err) {
        if (token !== readGenerationRef.current) return
        const msg = err instanceof Error ? err.message : t('states.errorDefaultBody')
        setReaderError({ message: msg, hostGated: err instanceof ApiError && err.hostGated })
      } finally {
        if (token === readGenerationRef.current) setReaderLoading(false)
      }
    },
    [locale, t],
  )

  // A folder or server search owns both the visible rows and the reader. A late read
  // (or a manifest for its attachments) cannot fill a different folder.
  const resetReader = useCallback((keepSelection = false) => {
    readGenerationRef.current++
    setActiveUid(null)
    setActiveMessage(null)
    setReaderError(null)
    setReaderLoading(false)
    if (!keepSelection) setSelectedUids(new Set())
  }, [])

  const loadFolder = useCallback(
    async (folder: string, mode: 'open' | 'refresh' | 'background' = 'open', requestedUid?: number) => {
      const token = ++listGenerationRef.current
      const read = readGenerationRef.current
      const preserveSelection = mode !== 'open'
      setListLoading(!preserveSelection)
      setLoadingOlder(false)
      if (!preserveSelection) setListError(null)
      setServerSearchState(null)
      if (!preserveSelection) resetReader()

      try {
        const res = await fetchFolderMessages(folder, 0, pageSize)
        if (token !== listGenerationRef.current || (mode === 'background' && document.hidden)) return
        if (!Array.isArray(res.messages)) throw new Error(t('states.errorDefaultBody'))
        const messagesList = res.messages
        const reports = newDisplayReports(res, seenReports.current)
        if (reports > 0) {
          pushToast({
            title: translate(locale, 'xmailMail.newDisplayReport'),
            description: translate(locale, 'xmailMail.reportCount', { count: reports }),
            tone: 'info',
          })
        }
        // A passive first-page check must not replace older pages, a newer selection or a reply in progress.
        if (mode === 'background' && (messages.length > pageSize || quickReplyField.current?.value ||
          read !== readGenerationRef.current)) return
        setListError(null)
        if (preserveSelection) {
          // A UID can identify different mail after a mailbox generation change.
          const previous = new Map(messages.filter(m => m.uidValidityObserved).map(m => [m.uid, m.uidValidity]))
          setSelectedUids(prev => new Set(messagesList.filter(m => prev.has(m.uid) &&
            m.uidValidityObserved && m.uidValidity && previous.get(m.uid) === m.uidValidity).map(m => m.uid)))
        }
        setMessages(messagesList)
        setTotalMessages(res.total ?? null)
        setHasMore(res.hasMore === true)
        setNextOffset(res.nextOffset ?? null)
        setCanMove(res.capabilities?.move === true)
        setCanFlag(res.capabilities?.flag === true)

        // The detail endpoint marks mail read. Only a direct link or a user action can open it.
        if (requestedUid !== undefined) {
          void openMessageByUid(requestedUid, folder)
        } else if (preserveSelection && activeUid !== null && read === readGenerationRef.current) {
          const kept = messagesList.find(m => m.uid === activeUid && m.uidValidityObserved && m.uidValidity &&
            m.uidValidity === activeMessage?.uidValidity)
          if (kept) {
            setActiveMessage(prev => prev && { ...prev, flagged: kept.flagged === true, unread: kept.unread })
          } else {
            resetReader(true)
          }
        }
      } catch (err) {
        if (token !== listGenerationRef.current) return
        setListError({
          message: err instanceof Error ? err.message : t('states.errorDefaultBody'),
          hostGated: err instanceof ApiError && err.hostGated,
        })
      } finally {
        if (token === listGenerationRef.current) setListLoading(false)
      }
    },
    [activeMessage, activeUid, locale, messages, openMessageByUid, pageSize, pushToast, resetReader, t],
  )

  const runServerSearch = useCallback(
    async (queryText: string, folder: string, cursor?: string | null) => {
      const q = queryText.trim()
      if (!q) {
        void loadFolder(folder)
        return
      }
      const token = ++listGenerationRef.current
      if (!cursor) {
        setListLoading(true)
        setServerSearchState(null)
        resetReader()
      } else {
        setLoadingOlder(true)
      }
      setListError(null)

      try {
        const res = await searchMailbox({
          query: q,
          folder,
          limit: Math.min(pageSize, 50),
          cursor,
        })
        if (token !== listGenerationRef.current) return
        const withValidity = res.messages.map(m => ({
          ...m,
          uidValidity: res.context.uidValidity,
          uidValidityObserved: true,
        }))
        setMessages(prev => (cursor ? appendPage(prev, withValidity) : withValidity))
        setTotalMessages(res.page.totalMatches)
        setHasMore(res.page.nextCursor !== null)
        setNextOffset(null)
        setServerSearchState({
          active: true,
          query: res.context.query,
          uidValidity: res.context.uidValidity,
          totalMatches: res.page.totalMatches,
          nextCursor: res.page.nextCursor,
        })
        if (!cursor) {
          const first = withValidity[0]
          if (first) {
            void openMessageByUid(first.uid, folder, { searchUidValidity: res.context.uidValidity })
          } else {
            setActiveUid(null)
            setActiveMessage(null)
          }
        }
      } catch (err) {
        if (token !== listGenerationRef.current) return
        const msg = err instanceof Error ? err.message : t('states.errorDefaultBody')
        if (cursor) {
          pushToast({ title: t('states.errorDefaultTitle'), description: msg, tone: 'bad' })
        } else {
          setListError({ message: msg, hostGated: err instanceof ApiError && err.hostGated, query: q })
        }
      } finally {
        if (token === listGenerationRef.current) {
          setListLoading(false)
          setLoadingOlder(false)
        }
      }
    },
    [loadFolder, openMessageByUid, pageSize, pushToast, resetReader, t],
  )

  const metadataReady = meta !== null
  useEffect(() => {
    if (!metadataReady) return
    setFilterMode('all')
    setSearchInput(initialQuery)
    if (initialQuery.trim()) {
      void runServerSearch(initialQuery, activeFolder)
    } else {
      const requestedUid = initialUidParam && /^[1-9]\d*$/.test(initialUidParam) ? Number(initialUidParam) : undefined
      void loadFolder(activeFolder, 'open', requestedUid)
    }
    return () => {
      listGenerationRef.current++
      readGenerationRef.current++
    }
    // Reload on navigation, never on a row selection or a change to the input.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeFolder, initialQuery, initialUidParam, metadataReady])

  // The list keeps its own state machine (pages, server search, open message), so live changes
  // refetch it through the shared refresh controller instead of a resource.
  const refreshListRef = useRef<() => Promise<void> | void>(() => {})
  refreshListRef.current = () => {
    if (actionBusy || readerLoading || listLoading || loadingOlder || uncertainOutcome || serverSearchState?.active || listError?.query) return
    return loadFolder(activeFolder, 'background')
  }
  useEffect(
    () =>
      new LiveRefreshController({
        refresh: () => refreshListRef.current(),
        topics: MAIL_EVENT_TOPICS,
        source: liveWsClient,
        // Mail delivery can happen without a panel event, even on a connected socket.
        pollWhileConnected: activeFolder === 'INBOX',
      }).start(),
    [activeFolder],
  )

  const selectFolder = (folder: string) => {
    setSearchInput('')
    setFilterMode('all')
    if (folder === activeFolder && !initialQuery && !initialUidParam) void loadFolder(folder)
    navigate(`/mail/inbox?folder=${encodeURIComponent(folder)}`)
  }

  const handleLoadOlder = async () => {
    if (loadingOlder || !hasMore) return
    if (serverSearchState?.active && serverSearchState.nextCursor) {
      await runServerSearch(serverSearchState.query, activeFolder, serverSearchState.nextCursor)
      return
    }
    if (nextOffset === null) return
    const token = ++listGenerationRef.current
    setLoadingOlder(true)
    try {
      const res = await fetchFolderMessages(activeFolder, nextOffset, pageSize)
      if (token !== listGenerationRef.current) return
      if (!Array.isArray(res.messages)) throw new Error(t('states.errorDefaultBody'))
      setMessages(prev => appendPage(prev, res.messages))
      setTotalMessages(res.total ?? totalMessages)
      setHasMore(res.hasMore === true)
      setNextOffset(res.nextOffset ?? null)
    } catch (err) {
      if (token !== listGenerationRef.current) return
      pushToast({
        title: t('states.errorDefaultTitle'),
        description: err instanceof Error ? err.message : undefined,
        tone: 'bad',
      })
    } finally {
      if (token === listGenerationRef.current) setLoadingOlder(false)
    }
  }

  const folderEntries = useMemo(() => {
    const countMap = new Map<string, MailFolderCount>()
    for (const row of contextData?.folderCounts ?? []) {
      countMap.set(row.folder, row)
    }
    for (const row of imapFolders) {
      if (!countMap.has(row.folder) && row.messages !== null && row.unseen !== null) {
        countMap.set(row.folder, { folder: row.folder, total: row.messages, unread: row.unseen })
      }
    }

    const standardSet = new Set<string>(STANDARD_MAIL_FOLDERS)
    const systemList = STANDARD_MAIL_FOLDERS.map(name => ({
      folder: name,
      label: mailFolderLabel(name, locale),
      unread: countMap.get(name)?.unread ?? null,
      total: countMap.get(name)?.total ?? null,
    }))

    const customNames = new Set<string>()
    for (const row of imapFolders) {
      if (row.selectable && !standardSet.has(row.folder)) {
        customNames.add(row.folder)
      }
    }
    for (const row of contextData?.folderCounts ?? []) {
      if (!standardSet.has(row.folder)) {
        customNames.add(row.folder)
      }
    }
    if (!standardSet.has(activeFolder)) {
      customNames.add(activeFolder)
    }

    const customList = [...customNames]
      .sort((a, b) => a.localeCompare(b, locale))
      .map(name => ({
        folder: name,
        label: name,
        unread: countMap.get(name)?.unread ?? null,
        total: countMap.get(name)?.total ?? null,
      }))

    return { systemList, customList, allTargetFolders: [...systemList, ...customList] }
  }, [activeFolder, contextData?.folderCounts, imapFolders, locale])

  const visibleMessages = useMemo(() => {
    const localQuery = serverSearchState?.active ? '' : searchInput.trim().toLowerCase()
    return messages.filter((msg) => {
      if (filterMode === 'unread' && !msg.unread) return false
      if (filterMode === 'reports' && !msg.receiptCandidate && !msg.readReceipt) return false
      if (filterMode === 'starred' && msg.flagged !== true) return false
      if (filterMode === 'attachments' && !(msg.attachments && msg.attachments.length > 0)) return false
      if (localQuery) {
        const hay = `${msg.fromName ?? ''} ${msg.from} ${msg.subject} ${msg.preview ?? ''}`.toLowerCase()
        if (!hay.includes(localQuery)) return false
      }
      return true
    })
  }, [filterMode, messages, searchInput, serverSearchState?.active])

  const allVisibleSelected =
    visibleMessages.length > 0 && visibleMessages.every(m => selectedUids.has(m.uid))

  const toggleSelectAll = (checked: boolean) => {
    setSelectedUids((prev) => {
      const next = new Set(prev)
      for (const msg of visibleMessages) {
        if (checked) next.add(msg.uid)
        else next.delete(msg.uid)
      }
      return next
    })
  }

  const toggleSelectOne = (uid: number, checked: boolean) => {
    setSelectedUids((prev) => {
      const next = new Set(prev)
      if (checked) next.add(uid)
      else next.delete(uid)
      return next
    })
  }

  const handleToggleStar = async (msg: MailMessageSummary) => {
    if (actionBusy || uncertainOutcome || !canFlag) return
    if (msg.uidValidityObserved !== true || typeof msg.uidValidity !== 'number') {
      pushToast({ title: translate(locale, 'xmailMail.identityRequiredError'), tone: 'warn' })
      return
    }
    const nextFlagged = !(msg.flagged === true)
    setActionBusy(true)
    try {
      await updateMessageFlag(msg.uid, activeFolder, msg.uidValidity, nextFlagged)
      setMessages(prev => prev.map(item => (item.uid === msg.uid ? { ...item, flagged: nextFlagged } : item)))
      setActiveMessage(prev => (prev && prev.uid === msg.uid ? { ...prev, flagged: nextFlagged } : prev))
      pushToast({ title: translate(locale, 'xmailMail.flagUpdated'), tone: 'ok' })
    } catch (err) {
      if (isUncertainApiError(err)) setUncertainOutcome(true)
      pushToast({
        title: t('states.actionFailed', { action: t(nextFlagged ? 'xmailMail.starMessage' : 'xmailMail.removeStar') }),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setActionBusy(false)
    }
  }

  const handleMoveSingle = async (msg: MailMessageSummary, targetFolder: string) => {
    if (actionBusy || uncertainOutcome || !canMove || targetFolder === activeFolder) return
    if (msg.uidValidityObserved !== true || typeof msg.uidValidity !== 'number') {
      pushToast({ title: translate(locale, 'xmailMail.identityRequiredError'), tone: 'warn' })
      return
    }
    setActionBusy(true)
    try {
      const res = await moveMessage(msg.uid, activeFolder, targetFolder, msg.uidValidity)
      if (res.unknownOutcome || res.verificationRequired) {
        setUncertainOutcome(true)
        pushToast({ title: t('states.unknownOutcomeTitle'), description: t('states.unknownOutcomeBody'), tone: 'warn' })
        return
      }
      const movedUid = res.uid
      const movedValidity = res.uidValidity
      const fromFolder = activeFolder
      const targetLabel = mailFolderLabel(targetFolder, locale)
      await Promise.all([loadMeta(), loadFolder(activeFolder)])
      pushToast({
        title: translate(locale, 'xmailMail.moveSuccessTitle'),
        description: translate(locale, 'xmailMail.moveSuccessDesc', { folder: targetLabel }),
        tone: 'ok',
        onUndo:
          res.destinationUidKnown && typeof movedUid === 'number' && typeof movedValidity === 'number'
            ? async () => {
                await moveMessage(movedUid, targetFolder, fromFolder, movedValidity)
                await Promise.all([loadMeta(), loadFolder(fromFolder)])
              }
            : undefined,
      })
    } catch (err) {
      if (isUncertainApiError(err)) setUncertainOutcome(true)
      pushToast({
        title: t('states.actionFailed', { action: t('xmailMail.move') }),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setActionBusy(false)
    }
  }

  const handleReportJunkSingle = async (msg: MailMessageSummary) => {
    if (actionBusy || uncertainOutcome) return
    if (msg.uidValidityObserved !== true || typeof msg.uidValidity !== 'number') {
      pushToast({ title: translate(locale, 'xmailMail.identityRequiredError'), tone: 'warn' })
      return
    }
    const destination: 'Junk' | 'INBOX' = activeFolder === 'Junk' ? 'INBOX' : 'Junk'
    setActionBusy(true)
    try {
      const res = await reportSpamOrHam(msg.uid, activeFolder, destination, msg.uidValidity)
      if (res.unknownOutcome || res.verificationRequired) {
        setUncertainOutcome(true)
        return
      }
      await Promise.all([loadMeta(), loadFolder(activeFolder)])
      pushToast({
        title: destination === 'Junk' ? translate(locale, 'xmailMail.reportSuccessJunk') : translate(locale, 'xmailMail.reportSuccessHam'),
        tone: 'ok',
      })
    } catch (err) {
      if (isUncertainApiError(err)) setUncertainOutcome(true)
      pushToast({
        title: t('states.actionFailed', { action: t(destination === 'Junk' ? 'xmailMail.markJunk' : 'xmailMail.notJunk') }),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setActionBusy(false)
    }
  }

  const handleDeleteSingle = async (msg: MailMessageSummary) => {
    if (actionBusy || uncertainOutcome) return
    if (msg.uidValidityObserved !== true || typeof msg.uidValidity !== 'number') {
      pushToast({ title: translate(locale, 'xmailMail.identityRequiredError'), tone: 'warn' })
      return
    }
    if (activeFolder === 'Trash') {
      setConfirmPermanentDelete({
        kind: 'single',
        uid: msg.uid,
        uidValidity: msg.uidValidity,
        subject: msg.subject || translate(locale, 'xmailMail.noSubject'),
      })
      return
    }
    await handleMoveSingle(msg, 'Trash')
  }

  /** The selected messages with the identity a change needs; says so and returns nothing when none has it. */
  const selectedTargets = () => {
    const targets = messages
      .filter(m => selectedUids.has(m.uid) && m.uidValidityObserved && typeof m.uidValidity === 'number')
      .map(m => ({ uid: m.uid, uidValidity: m.uidValidity as number }))
    if (targets.length === 0) pushToast({ title: translate(locale, 'xmailMail.identityRequiredError'), tone: 'warn' })
    return targets
  }

  /** Changes one message after the other. When the run ends early, what is left stays selected and the notice counts it. */
  const changeEach = async (
    targets: readonly MessageTarget[],
    action: string,
    send: (target: MessageTarget) => Promise<unknown>,
    done: string,
  ) => {
    const run = await sendEach(targets, send)
    const early = run.left.length > 0
    if (run.unconfirmed || isUncertainApiError(run.error)) setUncertainOutcome(true)
    setSelectedUids(new Set(run.left.map(({ uid }) => uid)))
    await Promise.all([loadMeta(), loadFolder(activeFolder, early ? 'refresh' : 'open')])
    pushToast(early
      ? endedEarly(run, t('states.actionFailed', { action }), translate(locale, 'xmailMail.bulkCounts', {
          done: formatMailCount(run.done, locale), left: formatMailCount(run.left.length, locale),
        }), locale)
      : { title: done, tone: 'ok' })
  }

  const runBulk = async (action: string, send: (target: MessageTarget) => Promise<unknown>, done: (count: string) => string) => {
    if (actionBusy || uncertainOutcome || selectedUids.size === 0) return
    const targets = selectedTargets()
    if (targets.length === 0) return
    setActionBusy(true)
    try {
      await changeEach(targets, action, send, done(formatMailCount(targets.length, locale)))
    } catch (err) {
      if (isUncertainApiError(err)) setUncertainOutcome(true)
      pushToast({
        title: t('states.actionFailed', { action }),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setActionBusy(false)
    }
  }

  const handleBulkMove = (targetFolder: string) => runBulk(
    t('xmailMail.move'),
    ({ uid, uidValidity }) => moveMessage(uid, activeFolder, targetFolder, uidValidity),
    count => translate(locale, 'xmailMail.moveBulkSuccess', { count, folder: mailFolderLabel(targetFolder, locale) }),
  )

  const handleBulkReportJunk = () => {
    const destination: 'Junk' | 'INBOX' = activeFolder === 'Junk' ? 'INBOX' : 'Junk'
    return runBulk(
      t(destination === 'Junk' ? 'xmailMail.markJunk' : 'xmailMail.notJunk'),
      ({ uid, uidValidity }) => reportSpamOrHam(uid, activeFolder, destination, uidValidity),
      () => translate(locale, destination === 'Junk' ? 'xmailMail.reportSuccessJunk' : 'xmailMail.reportSuccessHam'),
    )
  }

  const handleBulkDelete = () => {
    if (activeFolder !== 'Trash') {
      void handleBulkMove('Trash')
      return
    }
    const targets = selectedTargets()
    if (targets.length > 0) setConfirmPermanentDelete({ kind: 'bulk', targets })
  }

  const handleConfirmAction = async () => {
    if (!confirmPermanentDelete) return
    setActionBusy(true)
    try {
      if (confirmPermanentDelete.kind === 'single') {
        await deleteMessage(confirmPermanentDelete.uid, 'Trash', confirmPermanentDelete.uidValidity)
        await Promise.all([loadMeta(), loadFolder(activeFolder)])
        pushToast({ title: translate(locale, 'xmailMail.trashBulkSuccess', { count: '1' }), tone: 'ok' })
      } else if (confirmPermanentDelete.kind === 'bulk') {
        const { targets } = confirmPermanentDelete
        await changeEach(
          targets,
          t('xmailMail.deletePermanently'),
          ({ uid, uidValidity }) => deleteMessage(uid, 'Trash', uidValidity),
          translate(locale, 'xmailMail.trashBulkSuccess', { count: formatMailCount(targets.length, locale) }),
        )
      } else {
        const deleted = await emptySpecialFolder(confirmPermanentDelete.folder)
        setSelectedUids(new Set())
        await Promise.all([loadMeta(), loadFolder(activeFolder)])
        pushToast({
          title: translate(locale, 'xmailMail.trashBulkSuccess', { count: formatMailCount(deleted, locale) }),
          tone: 'ok',
        })
      }
    } catch (err) {
      if (isUncertainApiError(err)) setUncertainOutcome(true)
      throw err
    } finally {
      setActionBusy(false)
    }
  }

  const handleQuickReply = async (event: FormEvent) => {
    event.preventDefault()
    if (!activeMessage || quickReplySending || uncertainOutcome || !quickReplyText.trim()) return
    const rawSubject = activeMessage.subject.trim()
    const replySubject = /^re:/i.test(rawSubject) ? rawSubject : `Re: ${rawSubject || translate(locale, 'xmailMail.noSubject')}`
    setQuickReplySending(true)
    try {
      const res = await sendMailMessage({
        to: activeMessage.from,
        cc: '',
        bcc: '',
        subject: replySubject,
        text: quickReplyText,
      })
      setQuickReplyText('')
      pushToast({
        title: res.savedToSent ? translate(locale, 'xmailMail.replySentSaved') : translate(locale, 'xmailMail.replySentNoCopy'),
        tone: 'ok',
      })
    } catch (err) {
      if (isUncertainApiError(err)) setUncertainOutcome(true)
      pushToast({
        title: t('states.actionFailed', { action: t('xmailMail.sendReply') }),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setQuickReplySending(false)
    }
  }

  const quotaInfo = useMemo(() => {
    const usedMb = contextData?.quotaUsedMb
    const limitMb = contextData?.quotaLimitMb
    if (usedMb === null || usedMb === undefined) {
      return { text: translate(locale, 'xmailMail.quotaUnknown'), sizes: [], pct: null }
    }
    const usedBytes = contextData?.quotaUsedBytes ?? usedMb * 1024 * 1024
    const usedLabel = formatMailBytes(usedBytes, locale)
    if (limitMb == null) return { text: usedLabel, sizes: [usedLabel], pct: null }
    if (limitMb === 'unlimited') {
      return { text: `${usedLabel} · ${translate(locale, 'xmailMail.quotaUnlimited')}`, sizes: [usedLabel], pct: null }
    }
    const limitBytes = limitMb * 1024 * 1024
    const limitLabel = formatMailBytes(limitBytes, locale)
    const pct = limitBytes > 0 ? Math.min(100, Math.round((usedBytes / limitBytes) * 100)) : 0
    return {
      text: translate(locale, 'xmailMail.quotaUsedOf', { used: usedLabel, limit: limitLabel }),
      sizes: [usedLabel, limitLabel],
      pct,
    }
  }, [contextData, locale])

  const attachmentsSize = formatMailBytes((attachments ?? []).reduce((sum, item) => sum + item.sizeBytes, 0), locale)

  const listReady = !listLoading && !listError
  const refresh = useCallback(() => {
    const query = listError?.query ?? serverSearchState?.query
    void loadMeta()
    return query ? runServerSearch(query, activeFolder) : loadFolder(activeFolder, listReady ? 'refresh' : 'open')
  }, [activeFolder, listError?.query, listReady, loadFolder, loadMeta, runServerSearch, serverSearchState?.query])

  const secondaryHeaderActions = useMemo(() => {
    const items: ActionMenuItem[] = [
      {
        id: 'refresh',
        label: translate(locale, 'xmailMail.refresh'),
        icon: <RotateCw className="size-4" />,
        disabled: listLoading || actionBusy || loadingOlder,
        onSelect: () => void refresh(),
      },
      {
        id: 'folders',
        label: translate(locale, 'xmailMail.manageFolders'),
        icon: <Folder className="size-4" />,
        onSelect: () => {
          void navigate('/mail/folders')
        },
      },
    ]
    if (activeFolder === 'Trash' || activeFolder === 'Junk') {
      items.push({
        id: 'empty-special',
        label: activeFolder === 'Trash' ? translate(locale, 'xmailMail.emptyTrash') : translate(locale, 'xmailMail.emptyJunk'),
        icon: <Trash2 className="size-4" />,
        destructive: true,
        disabled: !listReady || uncertainOutcome || actionBusy,
        onSelect: () => setConfirmPermanentDelete({ kind: 'empty', folder: activeFolder }),
      })
    }
    return items
  }, [actionBusy, activeFolder, listLoading, listReady, loadingOlder, locale, navigate, refresh, uncertainOutcome])

  const activeFolderUnread =
    folderEntries.allTargetFolders.find(item => item.folder === activeFolder)?.unread ?? null
  const showReader = listReady && activeUid !== null
  // Whether the folder on the page holds mail: what stands around the list depends on it. While a
  // list loads it keeps the answer of the one before, so nothing around it moves.
  const [withMail, setWithMail] = useState<boolean | null>(null)
  if (listReady && withMail !== messages.length > 0) setWithMail(messages.length > 0)
  const firstLoad = listLoading && withMail === null
  const showFolders = withMail === true && !listError
  const partialAttachments = filterMode === 'attachments' && messages.some(row => row.attachments == null)
  const filtered = Boolean(searchInput.trim() || serverSearchState?.active || filterMode !== 'all')
  const clearSearch = () => {
    setSelectedUids(new Set())
    setSearchInput('')
    if (serverSearchState?.active || listError?.query || listLoading) void loadFolder(activeFolder)
    searchField.current?.focus()
  }
  const backToList = () => {
    const target = listPane.current?.querySelector<HTMLButtonElement>('li button[aria-current]') ?? searchField.current
    target?.focus({ preventScroll: true })
    target?.scrollIntoView({ block: 'center' })
  }

  return (
    <div className="space-y-4">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: pageTitle }]}
        statusPill={
          activeMailbox ? (
            <StatusBadge
              tone={uncertainOutcome ? 'warn' : 'neutral'}
              label={activeMailbox}
            />
          ) : undefined
        }
        primaryAction={{
          label: translate(locale, 'xmailMail.compose'),
          icon: <PenSquare className="size-4" />,
          onClick: () => {
            void navigate('/mail/compose')
          },
        }}
        secondaryActions={secondaryHeaderActions}
      />

      {metaError && (
        <ErrorState tone="warn" title={t('states.partialDataTitle')} message={metaError} onRetry={() => void loadMeta()} />
      )}

      {uncertainOutcome && (
        <ErrorState
          tone="warn"
          title={t('states.unknownOutcomeTitle')}
          message={t('states.unknownOutcomeBody')}
          onRetry={() => {
            setUncertainOutcome(false)
            void loadMeta()
            void loadFolder(activeFolder, 'refresh')
          }}
        />
      )}

      {firstLoad && (
        <div className="rounded-card border border-line bg-surface shadow-[var(--shadow)]">
          <ListSkeleton />
        </div>
      )}

      <div hidden={firstLoad} className="@container/mail rounded-card border border-line bg-surface shadow-[var(--shadow)] overflow-clip">
        {/* Mobile folder switcher */}
        <div className={`${showFolders ? '@min-[64rem]/mail:hidden' : ''} border-b border-line p-3 bg-subtle flex flex-wrap items-center gap-2`}>
          <label htmlFor="xmail-mobile-folder" className="text-[13px] leading-[20px] font-medium text-text-2">
            {translate(locale, 'xmailMail.folders')}
          </label>
          <select
            id="xmail-mobile-folder"
            value={activeFolder}
            onChange={(e) => selectFolder(e.target.value)}
            className="ds-input flex-1 min-w-0 max-w-sm"
          >
            {folderEntries.allTargetFolders.map(item => (
              <option key={item.folder} value={item.folder}>
                {item.label}
                {item.unread && item.unread > 0 ? ` (${formatMailCount(item.unread, locale)})` : ''}
              </option>
            ))}
          </select>
        </div>

        <div className={`grid grid-cols-1 items-start ${showReader
          ? '@min-[46rem]/mail:grid-cols-[minmax(0,42%)_minmax(0,1fr)] @min-[64rem]/mail:grid-cols-[13rem_minmax(0,32%)_minmax(0,1fr)]'
          : showFolders ? '@min-[64rem]/mail:grid-cols-[13rem_minmax(0,1fr)]' : ''}`}>
          {/* Pane 1: Folders Sidebar */}
          <aside
            aria-label={translate(locale, 'xmailMail.folders')}
            className={`hidden ${showFolders ? '@min-[64rem]/mail:block' : ''} border-e border-line bg-subtle self-stretch`}
          >
            <div className="sticky top-16 flex max-h-[calc(100dvh-4rem)] flex-col gap-4 overflow-y-auto p-3">
              <div>
                <h2 className="px-2 pb-2 text-[12px] leading-[18px] font-semibold text-text-2">
                  {translate(locale, 'xmailMail.systemFolders')}
                </h2>
                <ul className="p-0 list-none space-y-1">
                  {folderEntries.systemList.map((item) => {
                    const isActive = activeFolder === item.folder
                    return (
                      <li key={item.folder}>
                        <button
                          type="button"
                          onClick={() => selectFolder(item.folder)}
                          aria-current={isActive ? 'true' : undefined}
                          className={`w-full flex items-center justify-between gap-2 min-h-[36px] px-2.5 py-1.5 rounded-control text-[14px] leading-[22px] text-start cursor-pointer transition-colors ${
                            isActive
                              ? 'bg-accent-soft text-accent font-semibold'
                              : 'text-text-2 hover:bg-surface hover:text-text'
                          }`}
                        >
                          <span className="inline-flex items-center gap-2 min-w-0">
                            {folderIconFor(item.folder)}
                            <bdi className="wrap-anywhere">{item.label}</bdi>
                          </span>
                          {item.unread !== null && item.unread > 0 ? (
                            <span className="rounded-pill bg-accent-fill text-on-accent px-2 py-0.5 text-[12px] leading-[18px] font-semibold tabular-nums">
                              <Bdi>{formatMailCount(item.unread, locale)}</Bdi>
                            </span>
                          ) : item.total !== null && item.total > 0 ? (
                            <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                              <Bdi>{formatMailCount(item.total, locale)}</Bdi>
                            </span>
                          ) : null}
                        </button>
                      </li>
                    )
                  })}
                </ul>
              </div>

              {folderEntries.customList.length > 0 && (
                <div className="border-t border-line pt-3">
                  <h2 className="px-2 pb-2 text-[12px] leading-[18px] font-semibold text-text-2">
                    {translate(locale, 'xmailMail.customFolders')}
                  </h2>
                  <ul className="p-0 list-none space-y-1">
                    {folderEntries.customList.map((item) => {
                      const isActive = activeFolder === item.folder
                      return (
                        <li key={item.folder}>
                          <button
                            type="button"
                            onClick={() => selectFolder(item.folder)}
                            aria-current={isActive ? 'true' : undefined}
                            className={`w-full flex items-center justify-between gap-2 min-h-[36px] px-2.5 py-1.5 rounded-control text-[14px] leading-[22px] text-start cursor-pointer transition-colors ${
                              isActive
                                ? 'bg-accent-soft text-accent font-semibold'
                                : 'text-text-2 hover:bg-surface hover:text-text'
                            }`}
                          >
                            <span className="inline-flex items-center gap-2 min-w-0">
                              {folderIconFor(item.folder)}
                              <bdi className="wrap-anywhere">{item.label}</bdi>
                            </span>
                            {item.unread !== null && item.unread > 0 && (
                              <span className="rounded-pill bg-accent-fill text-on-accent px-2 py-0.5 text-[12px] leading-[18px] font-semibold tabular-nums">
                                <Bdi>{formatMailCount(item.unread, locale)}</Bdi>
                              </span>
                            )}
                          </button>
                        </li>
                      )
                    })}
                  </ul>
                </div>
              )}

              <div className="border-t border-line pt-3 space-y-2 px-2">
                <div className="flex items-center justify-between gap-2 text-[12px] leading-[18px]">
                  <span className="font-semibold text-text-2">{translate(locale, 'xmailMail.quota')}</span>
                </div>
                <p className="text-[12px] leading-[18px] text-muted tabular-nums">
                  <IsolatedText text={quotaInfo.text} tokens={quotaInfo.sizes} />
                </p>
                {quotaInfo.pct !== null && (
                  <progress
                    value={quotaInfo.pct}
                    max={100}
                    aria-label={translate(locale, 'xmailMail.quota')}
                    className="w-full h-1.5 rounded-pill overflow-hidden accent-accent"
                  />
                )}
                <Button
                  variant="ghost"
                  size="sm"
                  className="w-full justify-start px-0"
                  onClick={() => void navigate('/mail/folders')}
                >
                  {translate(locale, 'xmailMail.manageFolders')}
                </Button>
              </div>
            </div>
          </aside>

          <section
            ref={listPane}
            aria-label={mailFolderLabel(activeFolder, locale)}
            className="@container/list min-w-0 @min-[46rem]/mail:sticky @min-[46rem]/mail:top-16"
          >
            <div className="flex flex-wrap items-center gap-2 p-3 border-b border-line">
              {showFolders && (listLoading || visibleMessages.length > 0) && (
                <label className="inline-flex items-center justify-center size-11 sm:size-8 cursor-pointer">
                  <input
                    type="checkbox"
                    disabled={listLoading}
                    checked={allVisibleSelected}
                    onChange={event => toggleSelectAll(event.target.checked)}
                    aria-label={translate(locale, 'xmailMail.selectAllMessages')}
                    className="size-4 accent-accent cursor-pointer"
                  />
                </label>
              )}
              <Form
                role="search"
                onSubmit={event => {
                  event.preventDefault()
                  if (!listLoading && searchInput.trim()) void runServerSearch(searchInput, activeFolder)
                }}
                className="flex min-w-0 flex-1 max-w-2xl items-center gap-2"
              >
                <input
                  ref={searchField}
                  type="search"
                  value={searchInput}
                  onChange={event => {
                    if (!event.target.value) clearSearch()
                    else {
                      setSelectedUids(new Set())
                      setSearchInput(event.target.value)
                    }
                  }}
                  placeholder={translate(locale, 'xmailMail.searchPlaceholder')}
                  aria-label={translate(locale, 'xmailMail.searchPlaceholder')}
                  className="ds-input min-w-0 flex-1"
                />
                <Button
                  type="submit"
                  variant="secondary"
                  size="sm"
                  iconOnly
                  aria-label={translate(locale, 'xmailMail.searchSubmit')}
                  title={translate(locale, 'xmailMail.searchSubmit')}
                  disabled={listLoading || !searchInput.trim()}
                >
                  <Search className="size-4" aria-hidden="true" />
                </Button>
              </Form>
              <Button
                variant="ghost"
                size="sm"
                iconOnly
                aria-label={translate(locale, 'xmailMail.refresh')}
                title={translate(locale, 'xmailMail.refresh')}
                disabled={listLoading || actionBusy || loadingOlder}
                onClick={() => void refresh()}
              >
                <RotateCw className={`size-4 ${listLoading ? 'motion-safe:animate-spin' : ''}`} aria-hidden="true" />
              </Button>

              {!listError && (withMail || filtered) && (
                <div className="grid basis-full min-w-0 grid-cols-6 @min-[27rem]/list:grid-cols-[auto_auto_auto_auto_auto] gap-1 rounded-control bg-subtle p-1" role="group" aria-label={t('common.filter')}>
                  {([
                    ['all', translate(locale, 'xmailMail.filterAll')],
                    ['unread', translate(locale, 'xmailMail.filterUnread')],
                    ['starred', translate(locale, 'xmailMail.filterStarred')],
                    ['attachments', translate(locale, 'xmailMail.filterAttachments')],
                    ['reports', translate(locale, 'xmailMail.filterReports')],
                  ] as const).map(([key, label], index) => (
                    <button
                      key={key}
                      type="button"
                      aria-pressed={filterMode === key}
                      onClick={() => {
                        setSelectedUids(new Set())
                        setFilterMode(key)
                      }}
                      className={`${index < 3 ? 'col-span-2' : 'col-span-3'} @min-[27rem]/list:col-span-1 min-w-0 min-h-11 sm:min-h-8 px-1 py-1 rounded-control border text-[13px] leading-(--ds-lh-13) font-medium cursor-pointer wrap-anywhere transition-colors ${
                        filterMode === key
                          ? 'bg-accent-soft text-accent font-semibold border-accent-line'
                          : 'border-transparent text-text-2 hover:bg-surface hover:text-text'
                      }`}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              )}
            </div>

            {listReady && partialAttachments && visibleMessages.length > 0 && (
              <p role="status" className="p-3 text-sm text-text-2">{translate(locale, 'xmailMail.attachmentCoverage')}</p>
            )}
            {listReady && serverSearchState?.active && (
              <div className="px-3 py-2 bg-info-soft border-b border-info-line flex flex-wrap items-center gap-2 text-[13px] leading-(--ds-lh-13) text-text">
                <span role="status" className="min-w-0 grow basis-40 wrap-anywhere">
                  {translate(locale, 'xmailMail.searchResultsBanner', {
                    folder: mailFolderLabel(activeFolder, locale),
                    query: serverSearchState.query,
                    count: formatMailCount(serverSearchState.totalMatches, locale),
                  })}
                </span>
                <Button variant="ghost" size="sm" onClick={clearSearch}>
                  {translate(locale, 'xmailMail.clearSearch')}
                </Button>
              </div>
            )}

            {/* Contextual Bulk Bar — mounted ONLY when >= 1 message is selected */}
            {listReady && selectedUids.size > 0 && (
              <div
                data-bulk-bar="true"
                className="ds-bulk-bar px-3 py-2"
                role="region"
                aria-label={t('table.selectedCount', { count: formatMailCount(selectedUids.size, locale) })}
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-[12px] leading-[18px] font-semibold text-accent tabular-nums">
                    {t('table.selectedCount', { count: formatMailCount(selectedUids.size, locale) })}
                  </span>
                  <Button variant="ghost" size="sm" onClick={() => setSelectedUids(new Set())}>
                    {t('table.clearSelection')}
                  </Button>
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  {canMove && activeFolder !== 'Archive' && (
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={actionBusy || uncertainOutcome}
                      onClick={() => void handleBulkMove('Archive')}
                    >
                      {mailFolderLabel('Archive', locale)}
                    </Button>
                  )}
                  {canMove && activeFolder !== 'Trash' && (
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={actionBusy || uncertainOutcome}
                      onClick={() => void handleBulkReportJunk()}
                    >
                      {activeFolder === 'Junk' ? translate(locale, 'xmailMail.notJunk') : translate(locale, 'xmailMail.markJunk')}
                    </Button>
                  )}
                  {canMove && (
                    <Button
                      variant="danger"
                      size="sm"
                      disabled={actionBusy || uncertainOutcome}
                      onClick={handleBulkDelete}
                    >
                      {activeFolder === 'Trash' ? translate(locale, 'xmailMail.deletePermanently') : t('common.delete')}
                    </Button>
                  )}
                </div>
              </div>
            )}

            {/* List Body */}
            <div className="@min-[46rem]/mail:max-h-[clamp(14rem,100dvh-19rem,65dvh)] @min-[46rem]/mail:overflow-y-auto">
              {listLoading ? (
                <ListSkeleton />
              ) : listError ? (
                <div className="p-4">
                  <ErrorState
                    hostGated={listError.hostGated}
                    message={listError.message}
                    onRetry={refresh}
                  />
                </div>
              ) : visibleMessages.length === 0 ? (
                <EmptyState
                  title={partialAttachments ? translate(locale, 'xmailMail.attachmentsUnconfirmed') : filtered
                    ? translate(locale, 'xmailMail.emptyFilterTitle')
                    : translate(locale, 'xmailMail.emptyFolderTitle', { folder: mailFolderLabel(activeFolder, locale) })}
                  description={translate(locale, partialAttachments ? 'xmailMail.attachmentCoverage' : filtered ? 'xmailMail.emptyFilterBody' : 'xmailMail.emptyFolderBody')}
                  action={filtered ? (
                    <Button variant="secondary" size="sm" onClick={() => {
                      setFilterMode('all')
                      clearSearch()
                    }}>
                      {t('common.clearAll')}
                    </Button>
                  ) : undefined}
                />
              ) : (
                <ul className="p-0 list-none divide-y divide-line" aria-label={mailFolderLabel(activeFolder, locale)}>
                  {visibleMessages.map((msg) => {
                    const isCurrent = activeUid === msg.uid
                    const isChecked = selectedUids.has(msg.uid)
                    const isStarred = msg.flagged === true
                    const hasAttachments = Boolean(msg.attachments && msg.attachments.length > 0)
                    const displayName = msg.fromName || msg.from
                    const displaySubject = msg.subject || translate(locale, 'xmailMail.noSubject')

                    return (
                      <li
                        key={msg.uid}
                        className={`flex items-stretch gap-1 px-2 py-2 transition-colors ${
                          isCurrent ? 'bg-accent-soft' : 'bg-surface hover:bg-subtle'
                        }`}
                      >
                        <div className="flex flex-col items-center justify-start pt-1 shrink-0">
                          <label className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[28px] sm:min-h-[28px] cursor-pointer">
                            <input
                              type="checkbox"
                              data-row-select="true"
                              checked={isChecked}
                              onChange={(e) => toggleSelectOne(msg.uid, e.target.checked)}
                              aria-label={translate(locale, 'xmailMail.selectMessage', { subject: displaySubject })}
                              className="size-4 accent-accent cursor-pointer"
                            />
                          </label>
                          {canFlag && (
                            <button
                              type="button"
                              disabled={actionBusy || uncertainOutcome || msg.uidValidityObserved !== true}
                              onClick={() => void handleToggleStar(msg)}
                              aria-label={isStarred ? translate(locale, 'xmailMail.removeStar') : translate(locale, 'xmailMail.starMessage')}
                              aria-pressed={isStarred}
                              className={`inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[28px] sm:min-h-[28px] rounded-control cursor-pointer disabled:opacity-40 ${
                                isStarred ? 'text-warn' : 'text-muted hover:text-text'
                              }`}
                            >
                              <Star className={`size-3.5 ${isStarred ? 'fill-current' : ''}`} aria-hidden="true" />
                            </button>
                          )}
                        </div>

                        <button
                          type="button"
                          onClick={() => {
                            // Only an explicit row choice moves focus. Background refresh never scrolls.
                            void openMessageByUid(
                              msg.uid,
                              activeFolder,
                              serverSearchState?.active ? { searchUidValidity: serverSearchState.uidValidity } : undefined,
                            )
                            requestAnimationFrame(() => {
                              readerPane.current?.focus({ preventScroll: true })
                              readerPane.current?.scrollIntoView({ block: 'nearest' })
                            })
                          }}
                          aria-current={isCurrent ? 'true' : undefined}
                          className="flex-1 min-w-0 text-start px-2 py-1 rounded-control cursor-pointer space-y-0.5 focus-visible:outline-2"
                        >
                          <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 min-w-0">
                            <span className="inline-flex items-center gap-1.5 min-w-0 grow basis-24">
                              {msg.unread && (
                                <span
                                  className="size-2 rounded-pill bg-accent-fill shrink-0"
                                  role="img" aria-label={translate(locale, 'xmailMail.unreadLabel')}
                                />
                              )}
                              <span
                                className={`truncate text-[14px] leading-[22px] text-text ${
                                  msg.unread ? 'font-semibold' : 'font-normal'
                                }`}
                              >
                                <Bdi>{displayName}</Bdi>
                              </span>
                            </span>
                            <span className="inline-flex min-w-0 flex-wrap items-center gap-1 text-[12px] leading-[18px] text-muted tabular-nums">
                              {hasAttachments && (
                                <Paperclip className="size-3.5 shrink-0" aria-label={translate(locale, 'xmailMail.attachmentClip')} />
                              )}
                              <span data-ds-ts="true"><Bdi>{formatMailTimestamp(msg.receivedAt, locale, timeZone)}</Bdi></span>
                            </span>
                          </div>
                          <div
                            dir="auto"
                            className={`truncate text-[13px] leading-[20px] ${ROW_EDGE} ${
                              msg.unread ? 'font-semibold text-text' : 'font-medium text-text-2'
                            }`}
                          >
                            {displaySubject}
                          </div>
                          {(msg.readReceipt || msg.receiptCandidate || msg.readReceiptRequested) && (
                            <span className="block truncate text-[12px] leading-[18px] text-text-2">
                              {msg.readReceipt ? (
                                <>{translate(locale, 'xmailMail.reportedDisplay')} <Bdi>{msg.readReceipt.recipient}</Bdi></>
                              ) : translate(locale, msg.receiptCandidate ? 'xmailMail.reportCandidate' : 'xmailMail.receiptRequested')}
                            </span>
                          )}
                          {msg.preview && (
                            <div dir="auto" className={`truncate text-[12px] leading-[18px] text-muted ${ROW_EDGE}`}>
                              {msg.preview}
                            </div>
                          )}
                        </button>
                      </li>
                    )
                  })}
                </ul>
              )}
            </div>

            {listReady && (totalMessages !== null || hasMore) && (
              <div className="px-3 py-2 border-t border-line bg-subtle flex flex-wrap items-center gap-2 text-[13px] leading-(--ds-lh-13) text-text-2">
                {totalMessages !== null && (
                  <span role="status" className="grow tabular-nums">
                    {translate(locale, 'xmailMail.showingRange', {
                      shown: formatMailCount(visibleMessages.length, locale),
                      total: formatMailCount(totalMessages, locale),
                    })}
                  </span>
                )}
                {activeFolderUnread !== null && activeFolderUnread > 0 && (
                  <StatusBadge tone="info" label={translate(locale, 'xmailMail.unreadCount', { count: formatMailCount(activeFolderUnread, locale) })} />
                )}
                {hasMore && (
                  <Button
                    variant="secondary"
                    size="sm"
                    loading={loadingOlder}
                    onClick={() => void handleLoadOlder()}
                  >
                    {translate(locale, 'xmailMail.loadOlder')}
                  </Button>
                )}
              </div>
            )}
          </section>

          {showReader && <article
            ref={readerPane}
            tabIndex={-1}
            aria-label={readerLoading ? t('common.loading') : activeMessage?.subject || translate(locale, 'xmailMail.noSubject')}
            className="@container/reader min-w-0 min-h-dvh border-line border-t @min-[46rem]/mail:min-h-0 @min-[46rem]/mail:border-t-0 @min-[46rem]/mail:border-s wrap-anywhere focus-visible:-outline-offset-2"
          >
            <div className="px-3 pt-2 @min-[46rem]/mail:hidden">
              <Button variant="ghost" size="sm" leadingIcon={<ArrowLeft className="size-4 rtl:-scale-x-100" />} onClick={backToList}>
                {translate(locale, 'xmailMail.backToList')}
              </Button>
            </div>
            {readerLoading ? (
              <div className="p-6 space-y-4" aria-busy="true">
                <Skeleton heightClass="h-8" widthClass="w-3/4" />
                <Skeleton heightClass="h-12" />
                <Skeleton heightClass="h-48" />
              </div>
            ) : readerError ? (
              <div className="p-6">
                <ErrorState
                  message={readerError.message}
                  hostGated={readerError.hostGated}
                  onRetry={() => {
                    if (activeUid !== null) return openMessageByUid(activeUid, activeFolder, {
                      searchUidValidity: serverSearchState?.uidValidity,
                    })
                  }}
                />
              </div>
            ) : activeMessage ? (
              <div className="flex flex-col flex-1 min-w-0">
                {/* Reader Toolbar */}
                <div
                  role="group"
                  aria-label={t('common.actions')}
                  className="px-4 py-2.5 border-b border-line flex flex-wrap items-center gap-2 bg-subtle"
                >
                  <Button
                    variant="secondary"
                    size="sm"
                    leadingIcon={<Reply className="size-4 rtl:-scale-x-100" />}
                    onClick={() => {
                      void navigate(
                        `/mail/compose?mode=reply&uid=${activeMessage.uid}&folder=${encodeURIComponent(activeFolder)}`,
                      )
                    }}
                  >
                    {translate(locale, 'xmailMail.reply')}
                  </Button>
                  <Button
                    variant="secondary"
                    size="sm"
                    leadingIcon={<ReplyAll className="size-4 rtl:-scale-x-100" />}
                    onClick={() => {
                      void navigate(
                        `/mail/compose?mode=reply-all&uid=${activeMessage.uid}&folder=${encodeURIComponent(activeFolder)}`,
                      )
                    }}
                  >
                    {translate(locale, 'xmailMail.replyAll')}
                  </Button>
                  <Button
                    variant="secondary"
                    size="sm"
                    leadingIcon={<Forward className="size-4 rtl:-scale-x-100" />}
                    onClick={() => {
                      void navigate(
                        `/mail/compose?mode=forward&uid=${activeMessage.uid}&folder=${encodeURIComponent(activeFolder)}`,
                      )
                    }}
                  >
                    {translate(locale, 'xmailMail.forward')}
                  </Button>

                  {canFlag && (
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={actionBusy || uncertainOutcome || activeMessage.uidValidityObserved !== true}
                      leadingIcon={
                        <Star
                          className={`size-4 ${activeMessage.flagged ? 'fill-current text-warn' : ''}`}
                        />
                      }
                      onClick={() => void handleToggleStar(activeMessage)}
                    >
                      {activeMessage.flagged ? translate(locale, 'xmailMail.removeStar') : translate(locale, 'xmailMail.starMessage')}
                    </Button>
                  )}

                  {canMove && (
                    <ActionMenu
                      label={translate(locale, 'xmailMail.move')}
                      trigger={
                        <Button
                          variant="secondary"
                          size="sm"
                          leadingIcon={<FolderInput className="size-4" />}
                          disabled={actionBusy || uncertainOutcome || activeMessage.uidValidityObserved !== true}
                        >
                          {translate(locale, 'xmailMail.move')}
                        </Button>
                      }
                      items={folderEntries.allTargetFolders
                        .filter(item => item.folder !== activeFolder)
                        .map(item => ({
                          id: item.folder,
                          label: item.label,
                          icon: folderIconFor(item.folder),
                          onSelect: () => {
                            void handleMoveSingle(activeMessage, item.folder)
                          },
                        }))}
                    />
                  )}

                  {canMove && activeFolder !== 'Trash' && (
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={actionBusy || uncertainOutcome || activeMessage.uidValidityObserved !== true}
                      leadingIcon={
                        activeFolder === 'Junk' ? (
                          <ShieldCheck className="size-4" />
                        ) : (
                          <ShieldAlert className="size-4" />
                        )
                      }
                      onClick={() => void handleReportJunkSingle(activeMessage)}
                    >
                      {activeFolder === 'Junk' ? translate(locale, 'xmailMail.notJunk') : translate(locale, 'xmailMail.markJunk')}
                    </Button>
                  )}

                  <div className="flex min-w-0 flex-wrap items-center gap-2">
                    {canMove && activeFolder === 'Trash' && (
                      <Button
                        variant="secondary"
                        size="sm"
                        disabled={actionBusy || uncertainOutcome || activeMessage.uidValidityObserved !== true}
                        leadingIcon={<RotateCcw className="size-4" />}
                        onClick={() => void handleMoveSingle(activeMessage, 'INBOX')}
                      >
                        {translate(locale, 'xmailMail.restoreToInbox')}
                      </Button>
                    )}
                    <Button
                      variant="danger"
                      size="sm"
                      disabled={actionBusy || uncertainOutcome || (!canMove && activeFolder !== 'Trash') || activeMessage.uidValidityObserved !== true}
                      leadingIcon={<Trash2 className="size-4" />}
                      onClick={() => void handleDeleteSingle(activeMessage)}
                    >
                      {activeFolder === 'Trash'
                        ? translate(locale, 'xmailMail.deletePermanently')
                        : translate(locale, 'xmailMail.moveToTrash')}
                    </Button>
                  </div>
                </div>

                {/* Headers */}
                <header className="p-4 @min-[30rem]/reader:p-6 border-b border-line space-y-4">
                  <h2 dir="auto" className={`text-[20px] leading-[26px] font-semibold text-text break-words ${ROW_EDGE}`}>
                    {activeMessage.subject || translate(locale, 'xmailMail.noSubject')}
                  </h2>

                  <div className="flex flex-wrap items-start gap-3">
                    <span
                      aria-hidden="true"
                      className="size-10 rounded-pill bg-accent-soft text-accent border border-accent-line flex items-center justify-center text-[13px] font-semibold shrink-0"
                    >
                      {senderInitials(activeMessage.fromName, activeMessage.from)}
                    </span>

                    <div className="flex-1 min-w-0 space-y-2">
                      <div className="flex flex-wrap items-baseline gap-2">
                        {activeMessage.fromName && (
                          <span dir="auto" className="text-[14px] leading-[22px] font-semibold text-text">
                            {activeMessage.fromName}
                          </span>
                        )}
                        <span className="font-mono text-[13px] leading-[20px] text-text-2">
                          <Bdi>{`<${activeMessage.from}>`}</Bdi>
                        </span>
                      </div>

                      <dl className="grid grid-cols-1 @min-[27rem]/reader:grid-cols-2 gap-4 text-[13px] leading-(--ds-lh-13)">
                        <div className="space-y-2 min-w-0">
                          <dt className="text-muted">{translate(locale, 'xmailMail.to')}</dt>
                          <dd className="font-mono text-text-2">
                            <Bdi>{activeMessage.to || '—'}</Bdi>
                          </dd>
                        </div>
                        {activeMessage.cc && (
                          <div className="space-y-2 min-w-0">
                            <dt className="text-muted">{translate(locale, 'xmailMail.cc')}</dt>
                            <dd className="font-mono text-text-2">
                              <Bdi>{activeMessage.cc}</Bdi>
                            </dd>
                          </div>
                        )}
                        <div className="space-y-2 min-w-0">
                          <dt className="text-muted">{translate(locale, 'xmailMail.received')}</dt>
                          <dd className="text-text-2 tabular-nums">
                            <span data-ds-ts="true">
                              <Bdi>{formatMailTimestamp(activeMessage.receivedAt, locale, timeZone)}</Bdi>
                            </span>
                          </dd>
                        </div>
                        <div className="space-y-2 min-w-0">
                          <dt className="text-muted">{translate(locale, 'xmailMail.size')}</dt>
                          <dd className="text-text-2 tabular-nums">
                            <Bdi>{formatMailBytes(activeMessage.sizeBytes, locale)}</Bdi>
                          </dd>
                        </div>
                      </dl>
                    </div>
                  </div>
                </header>

                <ReceiptNotice message={activeMessage} folder={activeFolder} locale={locale} />

                {/* Remote images privacy notice */}
                {activeMessage.hasRemoteImages && activeMessage.remoteImages === undefined && (
                  <div
                    role="note"
                    className="mx-4 @min-[30rem]/reader:mx-6 mt-4 rounded-card border border-info-line bg-info-soft px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-[13px] leading-[20px] text-text"
                  >
                    <span className="inline-flex items-center gap-2 min-w-0">
                      <ImageIcon className="size-4 text-info shrink-0" aria-hidden="true" />
                      <span>{translate(locale, 'xmailMail.remoteImagesBlocked')}</span>
                    </span>
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        void openMessageByUid(activeMessage.uid, activeFolder, { allowRemoteImages: true })
                      }}
                    >
                      {translate(locale, 'xmailMail.loadRemoteImages')}
                    </Button>
                  </div>
                )}

                {activeMessage.remoteImages && activeMessage.remoteImages.length > 0 && (
                  <div className="mx-4 @min-[30rem]/reader:mx-6 mt-4 flex flex-wrap gap-3">
                    {activeMessage.remoteImages.map((img, idx) => (
                      <img
                        key={`${img.src}-${idx}`}
                        src={img.src}
                        alt={img.alt}
                        referrerPolicy="no-referrer"
                        loading="lazy"
                        className="max-w-full max-h-64 rounded-control border border-line"
                      />
                    ))}
                  </div>
                )}

                {activeMessage.remoteImages && activeMessage.remoteImages.length === 0 && (
                  <p className="mx-4 @min-[30rem]/reader:mx-6 mt-4 text-[13px] leading-[20px] text-muted" role="status">
                    {translate(locale, 'xmailMail.noSafeRemoteImages')}
                  </p>
                )}

                {/* Message Plain Text Body */}
                <div className="p-4 @min-[30rem]/reader:p-6">
                  <div
                    dir="auto"
                    className="whitespace-pre-wrap break-words text-[14px] leading-[22px] text-text max-w-[72ch]"
                  >
                    {activeMessage.body}
                  </div>
                </div>

                {/* Attachments */}
                {((activeMessage.attachments && activeMessage.attachments.length > 0) ||
                  (attachments && attachments.length > 0)) && (
                  <section
                    aria-label={translate(locale, 'xmailMail.attachmentsHeading')}
                    className="p-4 @min-[30rem]/reader:p-6 space-y-3 border-t border-line"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-[14px] leading-[22px] font-semibold text-text">
                        {attachments ? (
                          <IsolatedText
                            text={translate(locale, 'xmailMail.attachmentsCountSize', {
                              count: formatMailCount(attachments.length, locale),
                              size: attachmentsSize,
                            })}
                            tokens={[attachmentsSize]}
                          />
                        ) : translate(locale, 'xmailMail.attachmentsHeading')}
                      </h3>
                      {activeMessage.uidValidityObserved && activeMessage.uidValidity && (
                        <Button
                          variant="ghost"
                          size="sm"
                          loading={attachmentsLoading}
                          onClick={() => {
                            if (!activeMessage.uidValidity) return
                            const token = readGenerationRef.current
                            setAttachmentsLoading(true)
                            setAttachmentsError(null)
                            fetchAttachmentManifest(activeMessage.uid, activeFolder, activeMessage.uidValidity)
                              .then(res => {
                                if (token === readGenerationRef.current) setAttachments(res.attachments)
                              })
                              .catch(err => {
                                if (token === readGenerationRef.current) setAttachmentsError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
                              })
                              .finally(() => {
                                if (token === readGenerationRef.current) setAttachmentsLoading(false)
                              })
                          }}
                        >
                          {translate(locale, 'xmailMail.readAttachments')}
                        </Button>
                      )}
                    </div>

                    {attachmentsError && <ErrorState failedAction={translate(locale, 'xmailMail.readAttachments')} message={attachmentsError} />}

                    {attachments && attachments.length > 0 ? (
                      <>
                        <ul className="p-0 list-none grid grid-cols-1 @min-[34rem]/reader:grid-cols-2 gap-3">
                          {attachments.map((item) => {
                            const expired = Date.parse(item.expiresAt) <= Date.now()
                            return (
                              <li key={item.downloadPath}>
                                <a
                                  href={expired ? undefined : item.downloadPath}
                                  download={item.filename}
                                  onClick={(e) => {
                                    if (Date.parse(item.expiresAt) <= Date.now()) {
                                      e.preventDefault()
                                      setAttachmentsError(translate(locale, 'xmailMail.attachmentExpired'))
                                    }
                                  }}
                                  className="ds-btn ds-btn--secondary w-full no-underline"
                                >
                                  <span className="flex w-full min-w-0 items-center justify-between gap-2">
                                    <span className="inline-flex items-center gap-2 min-w-0">
                                      <Paperclip className="size-4 text-muted shrink-0" aria-hidden="true" />
                                      <span className="truncate font-medium text-text">
                                        <Bdi>{item.filename}</Bdi>
                                      </span>
                                    </span>
                                    <span className="inline-flex items-center gap-2 shrink-0 text-[12px] text-muted tabular-nums">
                                      <Bdi>{formatMailBytes(item.sizeBytes, locale)}</Bdi>
                                      <Download className="size-4" aria-hidden="true" />
                                    </span>
                                  </span>
                                </a>
                              </li>
                            )
                          })}
                        </ul>
                        <p className="text-[12px] leading-[18px] text-muted">
                          {translate(locale, 'xmailMail.attachmentDownloadHint')}
                        </p>
                      </>
                    ) : (
                      !attachmentsLoading &&
                      activeMessage.attachments && (
                        <ul className="p-0 list-none flex flex-wrap gap-2">
                          {activeMessage.attachments.map((item, idx) => (
                            <li
                              key={`${item.name}-${idx}`}
                              className="inline-flex flex-wrap min-w-0 items-center gap-2 rounded-control border border-line bg-subtle px-3 py-1.5 text-[13px] leading-[20px] text-text-2"
                            >
                              <Paperclip className="size-3.5 text-muted shrink-0" aria-hidden="true" />
                              <Bdi>{item.name}</Bdi>
                              <span className="text-muted tabular-nums">
                                <Bdi>{formatMailBytes(item.sizeBytes, locale)}</Bdi>
                              </span>
                            </li>
                          ))}
                        </ul>
                      )
                    )}
                  </section>
                )}

                {/* Quick Reply */}
                <section
                  aria-label={translate(locale, 'xmailMail.quickReply')}
                  className="p-4 @min-[30rem]/reader:p-6 border-t border-line bg-subtle"
                >
                  <Form onSubmit={(e) => void handleQuickReply(e)} className="space-y-3">
                    <label
                      htmlFor="xmail-quick-reply-body"
                      className="block text-[13px] leading-[20px] font-semibold text-text-2"
                    >
                      {translate(locale, 'xmailMail.quickReply')}
                    </label>
                    <textarea
                      id="xmail-quick-reply-body"
                      ref={quickReplyField}
                      rows={3}
                      dir={quickReplyText ? 'auto' : undefined}
                      value={quickReplyText}
                      onChange={(e) => setQuickReplyText(e.target.value)}
                      placeholder={translate(locale, 'xmailMail.quickReplyPlaceholder')}
                      disabled={quickReplySending}
                      className="ds-input"
                    />
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <Button
                        variant="ghost"
                        size="sm"
                        trailingIcon={<ChevronRight className="size-4 rtl:-scale-x-100" />}
                        onClick={() => {
                          void navigate(
                            `/mail/compose?mode=reply&uid=${activeMessage.uid}&folder=${encodeURIComponent(activeFolder)}`,
                          )
                        }}
                      >
                        {translate(locale, 'xmailMail.openFullEditor')}
                      </Button>
                      <Button
                        type="submit"
                        variant="primary"
                        size="sm"
                        loading={quickReplySending}
                        disabled={quickReplySending || uncertainOutcome || !quickReplyText.trim()}
                        leadingIcon={<Send className="size-4" />}
                      >
                        {quickReplySending ? translate(locale, 'xmailMail.sendingReply') : translate(locale, 'xmailMail.sendReply')}
                      </Button>
                    </div>
                  </Form>
                </section>
              </div>
            ) : null}
          </article>}
        </div>
      </div>

      {/* Confirm Permanent Delete / Empty Folder */}
      <ConfirmDialog
        reversible={false}
        open={confirmPermanentDelete !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmPermanentDelete(null)
        }}
        title={
          confirmPermanentDelete?.kind === 'empty'
            ? translate(locale, 'xmailMail.emptyFolderConfirmTitle', {
                folder: mailFolderLabel(confirmPermanentDelete.folder, locale),
              })
            : confirmPermanentDelete?.kind === 'bulk'
              ? translate(locale, 'xmailMail.bulkDeleteConfirmTitle', {
                  count: formatMailCount(confirmPermanentDelete.targets.length, locale),
                })
              : translate(locale, 'xmailMail.deletePermanentConfirmTitle')
        }
        description={
          confirmPermanentDelete?.kind === 'empty'
            ? translate(locale, 'xmailMail.emptyFolderConfirmBody', {
                folder: mailFolderLabel(confirmPermanentDelete.folder, locale),
              })
            : confirmPermanentDelete?.kind === 'bulk'
              ? translate(locale, 'xmailMail.bulkDeleteConfirmBody')
              : translate(locale, 'xmailMail.deletePermanentConfirmBody')
        }
        targetLabel={
          confirmPermanentDelete?.kind === 'single'
            ? confirmPermanentDelete.subject
            : confirmPermanentDelete?.kind === 'empty'
              ? confirmPermanentDelete.folder
              : ''
        }
        confirmLabel={
          confirmPermanentDelete?.kind === 'empty'
            ? confirmPermanentDelete.folder === 'Trash'
              ? translate(locale, 'xmailMail.emptyTrash')
              : translate(locale, 'xmailMail.emptyJunk')
            : translate(locale, 'xmailMail.deletePermanently')
        }
        destructive
        onConfirm={handleConfirmAction}
      />
    </div>
  )
}
