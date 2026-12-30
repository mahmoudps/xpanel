import * as DialogPrimitive from '@radix-ui/react-dialog'
import {
  Archive,
  ArrowLeft,
  ArrowUp,
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  File,
  FileArchive,
  FileCode,
  FileImage,
  FilePlus,
  Folder,
  FolderOpen,
  FolderPlus,
  Home,
  Link as LinkIcon,
  Lock,
  PackageOpen,
  Pencil,
  RefreshCw,
  Replace,
  Save,
  Scissors,
  Search,
  Share2,
  Trash2,
  Upload,
  WrapText,
  X,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link } from 'react-router'
import { ActionMenu, type ActionMenuItem } from '../../../components/ActionMenu.tsx'
import { Bdi, DateCell } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableBulkAction, type DataTableColumn, type RowAction } from '../../../components/DataTable.tsx'
import { Dialog } from '../../../components/Dialog.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { LiveReadState } from '../../../components/LiveReadState.tsx'
import { PageHeader } from '../../../components/PageHeader.tsx'
import { JobProgress, RunningJobs } from '../../../components/ProgressMeter.tsx'
import { Select } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { Switch } from '../../../components/Switch.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiGet, apiPost } from '../../../lib/api-client.ts'
import { downloadBlob } from '../../../lib/download.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatBytes, formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import { useJobRun } from '../../../lib/jobs.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { ImageToolsDialog, isImageName } from './ImageToolsDialog.tsx'
import { FolderPathField, folderAccepted, type FolderCheck } from './FolderPathField.tsx'
import {
  ARCHIVE_FILE_RE,
  base64ToBytes,
  bytesToBase64,
  detectEditorLanguage,
  DIR_MAX_MODE,
  encodeSingleByteText,
  FILE_MAX_BINARY_BYTES,
  FILE_MAX_EDIT_BYTES,
  FILE_MAX_MODE,
  FilesLoadError,
  FilesTableLoading,
  formatApiError,
  formatOctalMode,
  IMAGE_FILE_RE,
  joinAccountPath,
  leafName,
  normalizeAccountPath,
  parentAccountPath,
  parseOctalMode,
  SINGLE_COMPRESSED_RE,
  useFilePageMeta,
  utf8ByteLength,
  type AccountContextPayload,
  type WorkspacePageProps,
} from './shared.tsx'
import { nameProblem, readableName } from '../../../lib/file-names.ts'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

/** Why the chosen folder cannot take these items, or null. The server never replaces an existing item. */
export function relocateProblem(
  locale: LocaleCode,
  mode: 'move' | 'copy',
  entries: readonly FileEntry[],
  check: FolderCheck,
): string | null {
  if (mode === 'move' && entries.some(item => item.kind === 'directory' && `${check.path}/`.startsWith(`${item.path}/`))) {
    return translate(locale, 'xpanelFiles.fileManager.folderCannotMoveItself')
  }
  const taken = entries.filter(item => check.children.some(child => child.name === item.name)).map(item => readableName(item.name))
  if (taken.length === 0) return null
  const names = taken.slice(0, 3).join(', ') + (taken.length > 3 ? ` +${taken.length - 3}` : '')
  return translate(locale, 'xpanelFiles.fileManager.alreadyFolderNames', { names })
}

export interface FileEntry {
  readonly name: string
  readonly path: string
  readonly kind: 'file' | 'directory' | 'symlink'
  readonly sizeBytes: number
  readonly mode: number
  readonly mtime: string
}

/** A folder as the server shows it: all of it, or one page when it holds too much for one answer. */
export interface FolderView {
  readonly entries: readonly FileEntry[]
  readonly total: number
  readonly paged: boolean
}

interface TrashResult {
  readonly id: string
  readonly originalPath: string
  readonly name: string
  readonly sizeBytes: number
  readonly deletedAt: string
}

interface FileTextPayload {
  readonly path: string
  readonly content: string
  readonly sizeBytes: number
  readonly mtime: string
}

type EditorCharset = 'UTF-8' | 'ISO-8859-1' | 'US-ASCII'
type EditorChange = EditorCharset | 'close'

export function matchesEditorRead(path: string, value: FileTextPayload | null, expected?: string): boolean {
  return value?.path === path && typeof value.content === 'string' && Boolean(value.mtime)
    && (expected === undefined || value.content === expected)
}

interface FileBytesPayload {
  readonly path: string
  readonly contentBase64: string
  readonly sizeBytes: number
  readonly mtime: string
}

interface ArchiveExtractionPayload {
  readonly destination: string
  readonly entries: number
  readonly bytes: number
}

interface UploadQueueItem {
  readonly id: string
  readonly name: string
  readonly sizeBytes: number
  readonly status: 'queued' | 'uploading' | 'done' | 'error'
  readonly message?: string
}

type ModalState =
  | { readonly kind: 'none' }
  | { readonly kind: 'new-file' }
  | { readonly kind: 'new-folder' }
  | { readonly kind: 'go-path' }
  | { readonly kind: 'rename'; readonly entry: FileEntry }
  | { readonly kind: 'relocate'; readonly mode: 'move' | 'copy'; readonly entries: readonly FileEntry[] }
  | { readonly kind: 'chmod'; readonly entries: readonly FileEntry[] }
  | { readonly kind: 'compress'; readonly entries: readonly FileEntry[] }
  | { readonly kind: 'extract'; readonly entry: FileEntry }
  | { readonly kind: 'upload' }
  | { readonly kind: 'share'; readonly entry: FileEntry }

const USERNAME_RE = /^[a-z][a-z0-9]{0,15}$/

function FileKindIcon({ name, kind }: { readonly name: string; readonly kind: FileEntry['kind'] }) {
  if (kind === 'directory') {
    return <Folder className="size-4 shrink-0 text-accent" aria-hidden="true" />
  }
  if (kind === 'symlink') {
    return <LinkIcon className="size-4 shrink-0 text-info" aria-hidden="true" />
  }
  const lower = name.toLowerCase()
  if (ARCHIVE_FILE_RE.test(lower) || SINGLE_COMPRESSED_RE.test(lower)) {
    return <FileArchive className="size-4 shrink-0 text-warn" aria-hidden="true" />
  }
  if (IMAGE_FILE_RE.test(lower)) {
    return <FileImage className="size-4 shrink-0 text-info" aria-hidden="true" />
  }
  const { lang } = detectEditorLanguage(name)
  if (lang !== 'TEXT') {
    return <FileCode className="size-4 shrink-0 text-text-2" aria-hidden="true" />
  }
  return <File className="size-4 shrink-0 text-muted" aria-hidden="true" />
}

function renderHighlightedLine(line: string, lang: string): ReactNode {
  if (!line) return ' '
  if (lang === 'JSON') {
    const keyMatch = /^(\s*)"([^"]+)"(\s*:\s*)(.*)$/.exec(line)
    if (keyMatch) {
      return (
        <>
          <span>{keyMatch[1]}</span>
          <span className="text-accent">"{keyMatch[2]}"</span>
          <span className="text-muted">{keyMatch[3]}</span>
          <span>{keyMatch[4]}</span>
        </>
      )
    }
  }
  const trimmed = line.trimStart()
  if (trimmed.startsWith('//') || trimmed.startsWith('/*') || trimmed.startsWith('*') || (trimmed.startsWith('#') && !/^#[0-9a-f]/i.test(trimmed))) {
    return <span className="text-muted italic">{line}</span>
  }
  return line
}

function sortEntries(entries: readonly FileEntry[]): FileEntry[] {
  return [...entries].sort((a, b) => {
    const aDir = a.kind === 'directory' ? 0 : 1
    const bDir = b.kind === 'directory' ? 0 : 1
    if (aDir !== bDir) return aDir - bDir
    return a.name.localeCompare(b.name)
  })
}

const FIRST_PAGE = { page: 1, pageSize: 25, query: '' }

/** The folders of a listing for the folder tree; `more` when a page of nothing but folders is not all of them. */
interface TreeNode {
  readonly folders: readonly FileEntry[]
  readonly more: boolean
}

function treeNode(view: FolderView): TreeNode {
  const folders = sortEntries(view.entries).filter(item => item.kind === 'directory')
  return { folders, more: view.paged && folders.length === view.entries.length && view.total > folders.length }
}

export function FileManagerPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, capabilityState, breadcrumbs } = useFilePageMeta(props)
  const { principal, me } = useAuth()
  const imagesVisible = me?.disabledFeatures?.includes('images') === false
  const { pushToast } = useToast()

  const username = principal?.username ?? ''
  const validUsername = USERNAME_RE.test(username)
  const filesEndpoint = `/api/accounts/${encodeURIComponent(username)}/files`
  const archiveJob = useJobRun()

  // Optional account summary; file operations remain functional via principal.username.
  const { data: accountContext, error: accountContextError } = useLiveResource(async (signal) => {
    if (!validUsername) return null
    return apiGet<AccountContextPayload>('/api/account/home', { silentAuth: true, signal })
  }, { topics: ['state', 'job'], deps: [validUsername] })
  // Unknown when the optional summary did not load: never a guessed path; the views fall back to the username.
  const accountHome = accountContext?.account?.home ?? ''
  const diskUsedBytes: number | null = accountContext?.usage?.diskBytes ?? null
  const diskLimitMb: number | 'unlimited' | null = accountContext?.plan?.resources?.diskMb ?? null

  const [currentDir, setCurrentDir] = useState<string>('')
  // Only a folder too large for one answer is paged by the server.
  const [folderPage, setFolderPage] = useState({ dir: '', ...FIRST_PAGE })
  const asked = folderPage.dir === currentDir ? folderPage : { dir: currentDir, ...FIRST_PAGE }
  const [imageTarget, setImageTarget] = useState<FileEntry | null>(null)
  const [navHistory, setNavHistory] = useState<readonly string[]>([''])
  const [historyIndex, setHistoryIndex] = useState(0)
  const [showHidden, setShowHidden] = useState(true)

  const [treeOpenMobile, setTreeOpenMobile] = useState(false)
  const [expandedDirs, setExpandedDirs] = useState<ReadonlySet<string>>(() => new Set(['']))
  const [treeChildren, setTreeChildren] = useState<Readonly<Record<string, TreeNode>>>({})

  const [clipboard, setClipboard] = useState<{
    readonly mode: 'copy' | 'cut'
    readonly entries: readonly FileEntry[]
  } | null>(null)

  const [modal, setModal] = useState<ModalState>({ kind: 'none' })
  const [modalBusy, setModalBusy] = useState(false)
  const [modalError, setModalError] = useState<string | null>(null)

  const [inputValue, setInputValue] = useState('')
  const [secondaryValue, setSecondaryValue] = useState('')
  const [folderCheck, setFolderCheck] = useState<FolderCheck | null>(null)
  const [archiveFormat, setArchiveFormat] = useState('.tar.gz')
  const [chmodMode, setChmodMode] = useState(0o640)
  const [chmodCeiling, setChmodCeiling] = useState(DIR_MAX_MODE)


  const [uploadQueue, setUploadQueue] = useState<readonly UploadQueueItem[]>([])
  const [uploadOverwrite, setUploadOverwrite] = useState(false)
  const [dragActive, setDragActive] = useState(false)
  const fileInputRef = useRef<HTMLInputElement | null>(null)

  const [shareHours, setShareHours] = useState('24')
  const [shareResultUrl, setShareResultUrl] = useState<string | null>(null)

  // In-app Code Editor Drawer state
  const [editorEntry, setEditorEntry] = useState<FileEntry | null>(null)
  const [discardChange, setDiscardChange] = useState<EditorChange | null>(null)
  const editorRequest = useRef(0)
  const [editorLoading, setEditorLoading] = useState(false)
  const [editorSaving, setEditorSaving] = useState(false)
  const [editorBaseline, setEditorBaseline] = useState<FileTextPayload | null>(null)
  const [editorDraft, setEditorDraft] = useState('')
  const [editorCharset, setEditorCharset] = useState<EditorCharset>('UTF-8')
  const [editorFallbackUtf8, setEditorFallbackUtf8] = useState(false)
  const [editorWrap, setEditorWrap] = useState(false)
  const [editorPreviewMode, setEditorPreviewMode] = useState(false)
  const [editorError, setEditorError] = useState<string | null>(null)
  const [editorConflict, setEditorConflict] = useState<string | null>(null)
  const [findOpen, setFindOpen] = useState(false)
  const [findQuery, setFindQuery] = useState('')
  const [replaceQuery, setReplaceQuery] = useState('')
  const [cursorLineCol, setCursorLineCol] = useState({ line: 1, col: 1 })
  const editorTextareaRef = useRef<HTMLTextAreaElement | null>(null)
  const editorGutterRef = useRef<HTMLPreElement | null>(null)

  const editorDirty = editorBaseline !== null && editorDraft !== editorBaseline.content
  const editorDraftBytes = useMemo(() => utf8ByteLength(editorDraft), [editorDraft])
  const editorLang = useMemo(
    () => (editorBaseline ? detectEditorLanguage(leafName(editorBaseline.path)).lang : 'TEXT'),
    [editorBaseline],
  )

  const callFilesApi = useCallback(async <T,>(body: Record<string, unknown>): Promise<T> => {
    if (!validUsername) {
      throw new Error(translate(locale, 'xpanelFiles.common.accountUsernameUnavailable'))
    }
    return apiPost<T>(filesEndpoint, body)
  }, [validUsername, filesEndpoint, locale])

  const { data: listing, loading, error: rawLoadError, reload: loadDirectory } = useLiveResource(async () => {
    if (!validUsername) {
      throw new Error(translate(locale, 'xpanelFiles.fileManager.fileManagerRequiresActiveHosting'))
    }
    const res = await callFilesApi<FolderView>({
      op: 'browse',
      path: currentDir,
      showHidden,
      search: asked.query,
      page: asked.page,
      pageSize: asked.pageSize,
    })
    return { ...res, dir: currentDir, first: asked.page === 1 && !asked.query, entries: sortEntries(res.entries) }
  }, { topics: ['state', 'job'], deps: [validUsername, filesEndpoint, currentDir, showHidden, asked.query, asked.page, asked.pageSize] })
  const entries = useMemo<readonly FileEntry[]>(() => listing?.entries ?? [], [listing])
  const loadError = useMemo(
    () => (rawLoadError ? formatApiError(rawLoadError, locale) : null),
    [rawLoadError, locale],
  )

  const turning = listing?.paged === true && listing.dir === currentDir

  // Each listing also refreshes that folder's node in the folder tree; folders come first, so a later page has none.
  useEffect(() => {
    if (!listing?.first) return
    setTreeChildren(prev => ({
      ...prev,
      [listing.dir]: treeNode(listing),
    }))
  }, [listing])

  const navigateTo = useCallback((nextDir: string) => {
    if (nextDir === currentDir) {
      void loadDirectory()
      return
    }
    setCurrentDir(nextDir)
    setNavHistory(prev => [...prev.slice(0, historyIndex + 1), nextDir])
    setHistoryIndex(prev => prev + 1)
    setExpandedDirs(prev => {
      const next = new Set(prev)
      next.add('')
      const parts = nextDir.split('/').filter(Boolean)
      let acc = ''
      for (const part of parts) {
        acc = acc ? `${acc}/${part}` : part
        next.add(acc)
      }
      return next
    })
  }, [currentDir, historyIndex, loadDirectory, showHidden])

  const toggleTreeExpand = useCallback(async (dirPath: string) => {
    const isExpanded = expandedDirs.has(dirPath)
    setExpandedDirs((prev) => {
      const next = new Set(prev)
      if (isExpanded) next.delete(dirPath)
      else next.add(dirPath)
      return next
    })
    if (!isExpanded && !treeChildren[dirPath]) {
      try {
        const res = await callFilesApi<FolderView>({
          op: 'browse',
          path: dirPath,
          showHidden,
          search: '',
          page: 1,
          pageSize: 100,
        })
        setTreeChildren(prev => ({
          ...prev,
          [dirPath]: treeNode(res),
        }))
      } catch {
        // Keep tree node collapsed cleanly on read failure.
      }
    }
  }, [expandedDirs, treeChildren, callFilesApi, showHidden])

  const readFileTextForCharset = useCallback(async (
    path: string,
    charset: EditorCharset,
  ): Promise<FileTextPayload> => {
    if (charset === 'UTF-8') {
      return callFilesApi<FileTextPayload>({ op: 'read', path })
    }
    const raw = await callFilesApi<FileBytesPayload>({ op: 'get-bytes', path })
    const bytes = base64ToBytes(raw.contentBase64)
    const maxCode = charset === 'US-ASCII' ? 0x7f : 0xff
    for (let i = 0; i < bytes.length; i++) {
      if ((bytes[i] ?? 0) > maxCode) {
        throw new Error(
          translate(locale, 'xpanelFiles.fileManager.fileContainsBytesOutsideCharset', { charset }),
        )
      }
    }
    const content = Array.from(bytes, b => String.fromCharCode(b)).join('')
    return {
      path: raw.path,
      content,
      sizeBytes: utf8ByteLength(content),
      mtime: raw.mtime,
    }
  }, [callFilesApi, locale])

  const openCodeEditor = useCallback(async (entry: FileEntry, charsetOverride?: EditorCharset) => {
    if (entry.kind !== 'file') return
    if (entry.sizeBytes > FILE_MAX_EDIT_BYTES) {
      pushToast({
        title: translate(locale, 'xpanelFiles.fileManager.fileExceedsEditorLimit'),
        description: translate(locale, 'xpanelFiles.fileManager.textEditingSupportsFilesUp'),
        tone: 'warn',
      })
      return
    }
    const charset = charsetOverride ?? editorCharset
    const request = ++editorRequest.current
    if (!charsetOverride) {
      setEditorBaseline(null)
      setEditorDraft('')
    }
    setEditorEntry(entry)
    setEditorLoading(true)
    setEditorError(null)
    setEditorConflict(null)
    setEditorPreviewMode(false)
    try {
      const payload = await readFileTextForCharset(entry.path, charset)
      if (request !== editorRequest.current) return
      if (!matchesEditorRead(entry.path, payload)) throw new Error(t('states.errorDefaultBody'))
      setEditorCharset(charset)
      setEditorBaseline(payload)
      setEditorDraft(payload.content)
      setCursorLineCol({ line: 1, col: 1 })
    } catch (err) {
      if (request === editorRequest.current) setEditorError(formatApiError(err, locale).message)
    } finally {
      if (request === editorRequest.current) setEditorLoading(false)
    }
  }, [editorCharset, locale, pushToast, readFileTextForCharset, t])

  const changeEditor = (change: EditorChange, confirmed = false) => {
    if (!editorEntry || editorSaving) return
    if (editorDirty && !confirmed) {
      setDiscardChange(change)
      return
    }
    if (change !== 'close') return openCodeEditor(editorEntry, change)
    ++editorRequest.current
    setEditorEntry(null)
    setEditorBaseline(null)
    setEditorDraft('')
    setFindOpen(false)
    setFindQuery('')
    setReplaceQuery('')
  }

  const handleSaveEditor = useCallback(async () => {
    if (!editorBaseline || !editorDirty || editorSaving || editorLoading) return
    if (editorDraftBytes > FILE_MAX_EDIT_BYTES) {
      setEditorError(translate(locale, 'xpanelFiles.fileManager.contentExceeds10Mib'))
      return
    }
    // Non-UTF-8 text is written as its own bytes; text outside the charset is refused before anything is written.
    const singleByte = editorCharset === 'UTF-8' ? null : encodeSingleByteText(editorDraft, editorCharset)
    if (editorCharset !== 'UTF-8' && !singleByte && !editorFallbackUtf8) {
      setEditorError(
        translate(locale, 'xpanelFiles.fileManager.textHasCharactersOutsideEditorcharset', { editorCharset }),
      )
      return
    }
    const savedCharset = singleByte ? editorCharset : 'UTF-8'
    setEditorSaving(true)
    setEditorError(null)
    setEditorConflict(null)
    try {
      // Pre-save mtime and content conflict check before issuing write
      const latest = await readFileTextForCharset(editorBaseline.path, editorCharset)
      if (!matchesEditorRead(editorBaseline.path, latest, editorBaseline.content) || latest.mtime !== editorBaseline.mtime) {
        setEditorConflict(
          translate(locale, 'xpanelFiles.fileManager.fileChangedDiskSinceOpened'),
        )
        return
      }
      await callFilesApi<FileEntry>(
        singleByte
          ? { op: 'put-bytes', path: editorBaseline.path, contentBase64: bytesToBase64(singleByte), overwrite: true, mode: FILE_MAX_MODE }
          : { op: 'write', path: editorBaseline.path, content: editorDraft, overwrite: true, mode: FILE_MAX_MODE },
      )
      const verified = await readFileTextForCharset(editorBaseline.path, savedCharset)
      if (!matchesEditorRead(editorBaseline.path, verified, editorDraft)) {
        setEditorConflict(t('states.unknownOutcomeBody'))
        return
      }
      setEditorCharset(savedCharset)
      setEditorBaseline(verified)
      setEditorDraft(verified.content)
      pushToast({
        title: translate(locale, 'xpanelFiles.fileManager.fileSaved'),
        description: readableName(leafName(editorBaseline.path)),
        tone: 'ok',
      })
      void loadDirectory()
    } catch (err) {
      setEditorError(formatApiError(err, locale).message)
    } finally {
      setEditorSaving(false)
    }
  }, [
    editorBaseline,
    editorDirty,
    t,
    editorSaving,
    editorLoading,
    editorDraftBytes,
    editorDraft,
    editorCharset,
    editorFallbackUtf8,
    readFileTextForCharset,
    callFilesApi,
    locale,
    pushToast,
    loadDirectory,
    currentDir,
    showHidden,
  ])

  const handleDownloadEntry = useCallback(async (entry: FileEntry) => {
    if (entry.kind !== 'file') return
    if (entry.sizeBytes > FILE_MAX_BINARY_BYTES) {
      pushToast({
        title: translate(locale, 'xpanelFiles.fileManager.downloadExceeds20Mib'),
        description: translate(locale, 'xpanelFiles.fileManager.useBackupFtpWebDisk'),
        tone: 'warn',
      })
      return
    }
    try {
      const res = await callFilesApi<FileBytesPayload>({ op: 'get-bytes', path: entry.path })
      const bytes = base64ToBytes(res.contentBase64)
      const copyBuffer = new Uint8Array(bytes.byteLength)
      copyBuffer.set(bytes)
      downloadBlob(new Blob([copyBuffer], { type: 'application/octet-stream' }), readableName(entry.name))
    } catch (err) {
      pushToast({
        title: translate(locale, 'xpanelFiles.fileManager.downloadFailed'),
        description: formatApiError(err, locale).message,
        tone: 'bad',
      })
    }
  }, [callFilesApi, locale, pushToast])

  const handlePasteClipboard = useCallback(async () => {
    if (!clipboard || modalBusy) return
    setModalBusy(true)
    try {
      for (const item of clipboard.entries) {
        const dest = joinAccountPath(currentDir, item.name)
        await callFilesApi<FileEntry>({
          op: clipboard.mode === 'cut' ? 'move' : 'copy',
          path: item.path,
          destination: dest,
        })
      }
      pushToast({
        title: clipboard.mode === 'cut'
          ? translate(locale, 'xpanelFiles.fileManager.movedCurrentFolder')
          : translate(locale, 'xpanelFiles.fileManager.copiedCurrentFolder'),
        tone: 'ok',
      })
      if (clipboard.mode === 'cut') setClipboard(null)
      await loadDirectory()
    } catch (err) {
      pushToast({
        title: translate(locale, 'xpanelFiles.fileManager.pasteFailed'),
        description: formatApiError(err, locale).message,
        tone: 'bad',
      })
    } finally {
      setModalBusy(false)
    }
  }, [clipboard, modalBusy, currentDir, callFilesApi, pushToast, loadDirectory, showHidden, locale])

  const openModal = useCallback((next: ModalState) => {
    setModalError(null)
    setFolderCheck(null)
    setShareResultUrl(null)
    if (next.kind === 'new-file') {
      setInputValue('')
    } else if (next.kind === 'new-folder') {
      setInputValue('')
    } else if (next.kind === 'go-path') {
      setInputValue(currentDir)
    } else if (next.kind === 'rename') {
      setInputValue(readableName(next.entry.name).trim())
    } else if (next.kind === 'relocate') {
      setInputValue(currentDir)
    } else if (next.kind === 'chmod') {
      const hasDir = next.entries.some(e => e.kind === 'directory')
      const ceiling = hasDir ? DIR_MAX_MODE : FILE_MAX_MODE
      setChmodCeiling(ceiling)
      setChmodMode((next.entries[0]?.mode ?? (hasDir ? DIR_MAX_MODE : FILE_MAX_MODE)) & ceiling)
    } else if (next.kind === 'compress') {
      const baseName = next.entries.length === 1 ? readableName(next.entries[0]!.name).trim() : 'archive'
      setInputValue(baseName)
      setArchiveFormat('.tar.gz')
    } else if (next.kind === 'extract') {
      setInputValue(currentDir)
    } else if (next.kind === 'upload') {
      setUploadQueue([])
    } else if (next.kind === 'share') {
      setShareHours('24')
    }
    setModal(next)
  }, [currentDir])

  const folderProblem = modal.kind === 'relocate' && folderCheck
    ? relocateProblem(locale, modal.mode, modal.entries, folderCheck)
    : null
  const folderRefused = (modal.kind === 'go-path' || modal.kind === 'relocate' || modal.kind === 'extract')
    && folderCheck !== null
    && (folderProblem !== null || !folderAccepted(folderCheck.state, modal.kind === 'extract' ? 'any' : 'folder'))

  // A compress or an extract answers once the server's checks pass and goes on as a job; the
  // listing shows the archive or the extracted items once the job ends, however it ended.
  const followArchive = <T,>(started: Promise<unknown>, done: (result: T) => void) => {
    void archiveJob.follow<T>(started)
      .then(done, (err: unknown) => {
        pushToast({ title: formatApiError(err, locale).message, tone: 'bad' })
      })
      .finally(() => void loadDirectory())
  }

  const handleModalSubmit = async () => {
    if (modal.kind === 'none' || modalBusy) return
    setModalBusy(true)
    setModalError(null)
    try {
      if (modal.kind === 'new-file') {
        const clean = normalizeAccountPath(joinAccountPath(currentDir, inputValue))
        if (!clean) throw new Error(translate(locale, 'xpanelFiles.fileManager.enterValidFileName'))
        await callFilesApi<FileEntry>({
          op: 'write',
          path: clean,
          content: '',
          overwrite: false,
          mode: FILE_MAX_MODE,
        })
        setModal({ kind: 'none' })
        await loadDirectory()
        pushToast({ title: translate(locale, 'xpanelFiles.fileManager.fileCreated'), description: leafName(clean), tone: 'ok' })
      } else if (modal.kind === 'new-folder') {
        const clean = normalizeAccountPath(joinAccountPath(currentDir, inputValue))
        if (!clean) throw new Error(translate(locale, 'xpanelFiles.fileManager.enterValidFolderName'))
        await callFilesApi<FileEntry>({
          op: 'mkdir',
          path: clean,
          mode: DIR_MAX_MODE,
        })
        setModal({ kind: 'none' })
        await loadDirectory()
        pushToast({ title: translate(locale, 'xpanelFiles.fileManager.folderCreated'), description: leafName(clean), tone: 'ok' })
      } else if (modal.kind === 'go-path') {
        const target = normalizeAccountPath(inputValue)
        setModal({ kind: 'none' })
        navigateTo(target)
      } else if (modal.kind === 'rename') {
        const newLeaf = inputValue.trim()
        if (!newLeaf || newLeaf.includes('/') || newLeaf === '.' || newLeaf === '..') {
          throw new Error(translate(locale, 'xpanelFiles.fileManager.enterValidSingleItemName'))
        }
        const dest = joinAccountPath(parentAccountPath(modal.entry.path), newLeaf)
        await callFilesApi<FileEntry>({
          op: 'move',
          path: modal.entry.path,
          destination: dest,
        })
        setModal({ kind: 'none' })
        await loadDirectory()
        pushToast({ title: translate(locale, 'xpanelFiles.fileManager.renamed'), description: newLeaf, tone: 'ok' })
      } else if (modal.kind === 'relocate') {
        const destFolder = inputValue.trim() ? normalizeAccountPath(inputValue) : ''
        for (const entry of modal.entries) {
          const dest = joinAccountPath(destFolder, entry.name)
          await callFilesApi<FileEntry>({
            op: modal.mode,
            path: entry.path,
            destination: dest,
          })
        }
        setModal({ kind: 'none' })
        await loadDirectory()
        pushToast({
          title: modal.mode === 'move'
            ? translate(locale, 'xpanelFiles.fileManager.movedSelectedItems')
            : translate(locale, 'xpanelFiles.fileManager.copiedSelectedItems'),
          tone: 'ok',
        })
      } else if (modal.kind === 'chmod') {
        for (const entry of modal.entries) {
          const entryCeiling = entry.kind === 'directory' ? DIR_MAX_MODE : FILE_MAX_MODE
          const safeMode = chmodMode & entryCeiling
          if (safeMode <= 0) {
            throw new Error(translate(locale, 'xpanelFiles.fileManager.selectLeastOnePermissionBit'))
          }
          await callFilesApi<FileEntry>({
            op: 'chmod',
            path: entry.path,
            mode: safeMode,
          })
        }
        setModal({ kind: 'none' })
        await loadDirectory()
        pushToast({ title: translate(locale, 'xpanelFiles.fileManager.permissionsUpdated'), tone: 'ok' })
      } else if (modal.kind === 'compress') {
        const cleanBase = inputValue.trim().replace(/^\/+/, '').replace(/\/+$/, '')
        if (!cleanBase) throw new Error(translate(locale, 'xpanelFiles.fileManager.enterArchiveName'))
        const fileName = ARCHIVE_FILE_RE.test(cleanBase) ? cleanBase : `${cleanBase}${archiveFormat}`
        const destination = normalizeAccountPath(joinAccountPath(currentDir, fileName))
        const started = callFilesApi({
          op: 'compress',
          paths: modal.entries.map(item => item.path),
          destination,
        })
        await started
        setModal({ kind: 'none' })
        followArchive<FileEntry>(started, () => {
          pushToast({ title: translate(locale, 'xpanelFiles.fileManager.archiveCreated'), description: leafName(destination), tone: 'ok' })
        })
      } else if (modal.kind === 'extract') {
        const dest = inputValue.trim() ? normalizeAccountPath(inputValue) : ''
        const started = callFilesApi({
          op: 'extract',
          path: modal.entry.path,
          destination: dest,
        })
        await started
        setModal({ kind: 'none' })
        followArchive<ArchiveExtractionPayload>(started, res => {
          pushToast({
            title: translate(locale, 'xpanelFiles.fileManager.archiveExtracted'),
            description: translate(locale, 'xpanelFiles.fileManager.entriesItemsBytes', { entries: formatNumber(res.entries, locale), bytes: formatBytes(res.bytes, locale) }),
            tone: 'ok',
          })
        })
      } else if (modal.kind === 'share') {
        const baseHome = (accountHome || (username ? `/home/${username}` : '')).replace(/\/+$/, '')
        const relPath = modal.entry.path.replace(/^\/+/, '')
        const fullPath = baseHome ? `${baseHome}/${relPath}` : `/${relPath}`
        const current = await apiGet<{ revision?: string; links?: unknown[] }>('/api/server/file-sharing/links', { silentAuth: true })
        const created = await apiPost<{ path?: string; link?: { path?: string } }>('/api/server/file-sharing/links', {
          path: fullPath,
          expiresHours: Number(shareHours) || 24,
          expectedRevision: current?.revision ?? '',
        })
        const createdPath = created?.path ?? created?.link?.path
        if (!createdPath) {
          throw new Error(translate(locale, 'xpanelFiles.fileManager.shareLinkCouldNotGenerated'))
        }
        const absolute = new URL(createdPath, window.location.origin).href
        setShareResultUrl(absolute)
        pushToast({ title: translate(locale, 'xpanelFiles.fileManager.shareLinkCreated'), tone: 'ok' })
      }
    } catch (err) {
      setModalError(formatApiError(err, locale).message)
    } finally {
      setModalBusy(false)
    }
  }

  const handleUploadFiles = async (fileList: FileList | null) => {
    if (!fileList || fileList.length === 0) return
    const files = Array.from(fileList)
    const initial: UploadQueueItem[] = files.map((file, idx) => ({
      id: `${Date.now()}-${idx}-${file.name}`,
      name: file.name,
      sizeBytes: file.size,
      status: file.size > FILE_MAX_BINARY_BYTES ? 'error' : 'queued',
      message: file.size > FILE_MAX_BINARY_BYTES
        ? translate(locale, 'xpanelFiles.fileManager.exceeds20MibUpload')
        : undefined,
    }))
    setUploadQueue(initial)

    let uploadedAny = false
    for (let i = 0; i < files.length; i++) {
      const file = files[i]!
      const item = initial[i]!
      if (item.status === 'error') continue

      setUploadQueue(prev => prev.map(row => (row.id === item.id ? { ...row, status: 'uploading' } : row)))
      try {
        const buffer = await file.arrayBuffer()
        const contentBase64 = bytesToBase64(new Uint8Array(buffer))
        const targetPath = normalizeAccountPath(joinAccountPath(currentDir, file.name))
        await callFilesApi<FileEntry>({
          op: 'put-bytes',
          path: targetPath,
          contentBase64,
          overwrite: uploadOverwrite,
          mode: FILE_MAX_MODE,
        })
        uploadedAny = true
        setUploadQueue(prev => prev.map(row => (
          row.id === item.id
            ? { ...row, status: 'done', message: translate(locale, 'xpanelFiles.fileManager.uploaded') }
            : row
        )))
      } catch (err) {
        setUploadQueue(prev => prev.map(row => (
          row.id === item.id
            ? { ...row, status: 'error', message: formatApiError(err, locale).message }
            : row
        )))
      }
    }

    if (uploadedAny) {
      await loadDirectory()
    }
  }

  const handleMoveToTrash = useCallback(async (entries: readonly FileEntry[]) => {
    const trashedIds: string[] = []
    try {
      for (const entry of entries) {
        const item = await callFilesApi<TrashResult>({ op: 'trash', path: entry.path })
        trashedIds.push(item.id)
      }
    } catch (err) {
      pushToast({
        title: translate(locale, 'xpanelFiles.fileManager.couldNotMoveTrash'),
        description: `${readableName(entries[trashedIds.length]!.name)}: ${formatApiError(err, locale).message}`,
        tone: 'bad',
      })
    }
    await loadDirectory()
    if (trashedIds.length === 0) return
    pushToast({
      title: translate(locale, 'xpanelFiles.fileManager.movedTrash'),
      description: trashedIds.length === 1
        ? readableName(entries[0]!.name)
        : translate(locale, 'xpanelFiles.fileManager.trashedidscountItems', { trashedIdsCount: formatNumber(trashedIds.length, locale) }),
      tone: 'ok',
      onUndo: async () => {
        for (const trashId of trashedIds) {
          await callFilesApi<FileEntry>({ op: 'restore', trashId, overwrite: false })
        }
        await loadDirectory()
        pushToast({ title: translate(locale, 'xpanelFiles.fileManager.restoredTrash'), tone: 'ok' })
      },
    })
  }, [callFilesApi, loadDirectory, locale, pushToast])

  const rowMenuItems = useCallback((entry: FileEntry): ActionMenuItem[] => {
    const items: ActionMenuItem[] = []
    if (entry.kind === 'directory') {
      items.push({
        id: 'open',
        label: translate(locale, 'xpanelFiles.fileManager.openFolder'),
        icon: <FolderOpen className="size-4" />,
        onSelect: () => navigateTo(entry.path),
      })
    } else if (entry.kind === 'file') {
      const { editable } = detectEditorLanguage(entry.name)
      if (editable && entry.sizeBytes <= FILE_MAX_EDIT_BYTES) {
        items.push({
          id: 'edit',
          label: translate(locale, 'xpanelFiles.fileManager.editCodeEditor'),
          icon: <FileCode className="size-4" />,
          onSelect: () => {
            void openCodeEditor(entry)
          },
        })
      }
      if (entry.sizeBytes <= FILE_MAX_BINARY_BYTES) {
        items.push({
          id: 'download',
          label: translate(locale, 'xpanelFiles.common.download'),
          icon: <Download className="size-4" />,
          onSelect: () => {
            void handleDownloadEntry(entry)
          },
        })
      }
      if (SINGLE_COMPRESSED_RE.test(entry.name)) {
        items.push({
          id: 'extract',
          label: translate(locale, 'xpanelFiles.fileManager.extractArchive'),
          icon: <PackageOpen className="size-4" />,
          onSelect: () => openModal({ kind: 'extract', entry }),
        })
      }
      items.push({
        id: 'share',
        label: translate(locale, 'xpanelFiles.fileManager.createShareLink'),
        icon: <Share2 className="size-4" />,
        onSelect: () => openModal({ kind: 'share', entry }),
      })
    }

    if (imagesVisible && (entry.kind === 'directory' || (entry.kind === 'file' && isImageName(entry.name)))) {
      items.push({
        id: 'images',
        label: translate(locale, 'xpanelFiles.common.imageTools'),
        icon: <FileImage className="size-4" />,
        onSelect: () => setImageTarget(entry),
      })
    }

    items.push(
      {
        id: 'rename',
        label: translate(locale, 'xpanelFiles.fileManager.rename'),
        icon: <Pencil className="size-4" />,
        onSelect: () => openModal({ kind: 'rename', entry }),
      },
      {
        id: 'copy',
        label: translate(locale, 'xpanelFiles.fileManager.copy'),
        icon: <Copy className="size-4" />,
        onSelect: () => openModal({ kind: 'relocate', mode: 'copy', entries: [entry] }),
      },
      {
        id: 'move',
        label: translate(locale, 'xpanelFiles.fileManager.move'),
        icon: <Scissors className="size-4" />,
        onSelect: () => openModal({ kind: 'relocate', mode: 'move', entries: [entry] }),
      },
      {
        id: 'compress',
        label: translate(locale, 'xpanelFiles.fileManager.compress'),
        icon: <Archive className="size-4" />,
        onSelect: () => openModal({ kind: 'compress', entries: [entry] }),
      },
      {
        id: 'chmod',
        label: translate(locale, 'xpanelFiles.fileManager.changePermissions'),
        icon: <Lock className="size-4" />,
        onSelect: () => openModal({ kind: 'chmod', entries: [entry] }),
      },
      {
        id: 'trash',
        label: translate(locale, 'xpanelFiles.fileManager.moveTrash'),
        icon: <Trash2 className="size-4" />,
        destructive: true,
        onSelect: () => { void handleMoveToTrash([entry]) },
      },
    )
    return items
  }, [locale, navigateTo, openCodeEditor, handleDownloadEntry, openModal, imagesVisible, handleMoveToTrash])

  const columns = useMemo<DataTableColumn<FileEntry>[]>(() => [
    {
      id: 'name',
      header: translate(locale, 'xpanelFiles.common.name'),
      sortValue: row => `${row.kind === 'directory' ? '0' : '1'}:${row.name}`,
      mobileRole: 'primary',
      cell: row => (
        <div className="flex items-center gap-2.5 min-w-0">
          <FileKindIcon name={row.name} kind={row.kind} />
          <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
            {row.kind === 'directory' ? (
              <button
                type="button"
                onClick={() => navigateTo(row.path)}
                className="font-mono text-[13px] leading-[20px] font-semibold text-accent hover:underline text-start truncate cursor-pointer min-h-[44px] sm:min-h-0 flex items-center"
              >
                <Bdi>{readableName(row.name)}</Bdi>
              </button>
            ) : (
              <button
                type="button"
                onClick={() => {
                  if (row.kind === 'file' && row.sizeBytes <= FILE_MAX_EDIT_BYTES) {
                    void openCodeEditor(row)
                  }
                }}
                className="font-mono text-[13px] leading-[20px] font-medium text-text hover:text-accent text-start truncate cursor-pointer min-h-[44px] sm:min-h-0 flex items-center"
              >
                <Bdi>{readableName(row.name)}</Bdi>
              </button>
            )}
            {nameProblem(row.name) && (
              <StatusBadge
                tone="info"
                className="shrink-0"
                label={nameProblem(row.name) === 'oldEncoding'
                  ? translate(locale, 'xpanelFiles.fileManager.oldEncoding')
                  : translate(locale, 'xpanelFiles.fileManager.hiddenCharacter')}
              />
            )}
          </div>
        </div>
      ),
    },
    {
      id: 'size',
      header: translate(locale, 'xpanelFiles.common.size'),
      sortValue: row => row.sizeBytes,
      align: 'end',
      numeric: true,
      mobileRole: 'metric',
      phone: 'opposite',
      cell: row => row.kind === 'directory' ? null : (
        <Bdi className="text-[13px] leading-[20px] text-text-2 tabular-nums">{formatBytes(row.sizeBytes, locale)}</Bdi>
      ),
    },
    {
      id: 'modified',
      header: translate(locale, 'xpanelFiles.fileManager.modified'),
      sortValue: row => row.mtime,
      mobileRole: 'secondary',
      phone: 'under',
      cell: row => (
        <span className="text-[13px] leading-[20px] text-muted">
          <DateCell>{formatDateTime(row.mtime, locale)}</DateCell>
        </span>
      ),
    },
    {
      id: 'mode',
      header: translate(locale, 'xpanelFiles.fileManager.permissions'),
      sortValue: row => row.mode,
      phone: 'under',
      cell: row => (
        <Bdi className="font-mono text-[12px] leading-[18px] text-text-2 tabular-nums">
          {formatOctalMode(row.mode)}
        </Bdi>
      ),
    },
  ], [locale, navigateTo, openCodeEditor])

  const rowActions = useMemo<readonly RowAction<FileEntry>[]>(() => [
    {
      id: 'edit',
      // The name and the menu open the editor too.
      phone: 'none',
      action: row => row.kind === 'file' && row.sizeBytes <= FILE_MAX_EDIT_BYTES && detectEditorLanguage(row.name).editable && (
        <Button
          variant="ghost"
          size="sm"
          onClick={() => {
            void openCodeEditor(row)
          }}
        >
          {t('common.edit')}
        </Button>
      ),
    },
    {
      id: 'menu',
      action: row => (
        <ActionMenu items={rowMenuItems(row)} label={`${t('common.actions')}: ${readableName(row.name)}`} />
      ),
    },
  ], [t, openCodeEditor, rowMenuItems])

  const bulkActions = useMemo<DataTableBulkAction<FileEntry>[]>(() => [
    {
      id: 'copy',
      label: translate(locale, 'xpanelFiles.common.copy'),
      onAction: rows => openModal({ kind: 'relocate', mode: 'copy', entries: rows }),
    },
    {
      id: 'move',
      label: translate(locale, 'xpanelFiles.fileManager.moveLabel'),
      onAction: rows => openModal({ kind: 'relocate', mode: 'move', entries: rows }),
    },
    {
      id: 'clip-copy',
      label: translate(locale, 'xpanelFiles.fileManager.clipboardCopy'),
      onAction: rows => setClipboard({ mode: 'copy', entries: rows }),
    },
    {
      id: 'clip-cut',
      label: translate(locale, 'xpanelFiles.fileManager.cut'),
      onAction: rows => setClipboard({ mode: 'cut', entries: rows }),
    },
    {
      id: 'compress',
      label: translate(locale, 'xpanelFiles.fileManager.compress'),
      onAction: rows => openModal({ kind: 'compress', entries: rows }),
    },
    {
      id: 'chmod',
      label: translate(locale, 'xpanelFiles.fileManager.permissions'),
      onAction: rows => openModal({ kind: 'chmod', entries: rows }),
    },
    {
      id: 'trash',
      label: translate(locale, 'xpanelFiles.fileManager.trash'),
      variant: 'danger',
      onAction: rows => { void handleMoveToTrash(rows) },
    },
  ], [locale, openModal, handleMoveToTrash])

  const pathSegments = useMemo(() => currentDir.split('/').filter(Boolean), [currentDir])

  const renderTreeBranch = (dirPath: string, depth: number): ReactNode => {
    const { folders, more } = treeChildren[dirPath] ?? { folders: [], more: false }
    if (!expandedDirs.has(dirPath) || folders.length === 0) return null
    return (
      <ul className="list-none ps-4 space-y-0.5 border-s border-line ms-2.5">
        {folders.map((child) => {
          const isCurrent = currentDir === child.path
          const isExpanded = expandedDirs.has(child.path)
          return (
            <li key={child.path}>
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => {
                    void toggleTreeExpand(child.path)
                  }}
                  aria-label={isExpanded
                    ? translate(locale, 'xpanelFiles.fileManager.collapseName', { name: readableName(child.name) })
                    : translate(locale, 'xpanelFiles.fileManager.expandName', { name: readableName(child.name) })}
                  className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[24px] sm:min-h-[24px] rounded-control text-muted hover:text-text cursor-pointer shrink-0"
                >
                  {isExpanded ? <ChevronDown className="size-3.5" aria-hidden="true" /> : <ChevronRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />}
                </button>
                <button
                  type="button"
                  onClick={() => navigateTo(child.path)}
                  aria-current={isCurrent ? 'location' : undefined}
                  className={`flex-1 min-w-0 flex items-center gap-2 rounded-control px-2 py-1.5 min-h-[44px] sm:min-h-[30px] text-[13px] leading-[18px] text-start cursor-pointer ${
                    isCurrent
                      ? 'bg-accent-soft text-accent font-semibold'
                      : 'text-text-2 hover:bg-subtle hover:text-text'
                  }`}
                >
                  {isCurrent ? <FolderOpen className="size-3.5 shrink-0" aria-hidden="true" /> : <Folder className="size-3.5 shrink-0" aria-hidden="true" />}
                  <Bdi className="font-mono truncate">{readableName(child.name)}</Bdi>
                </button>
              </div>
              {depth < 5 && renderTreeBranch(child.path, depth + 1)}
            </li>
          )
        })}
        {more && (
          <li className="px-2 py-1.5 text-[12px] leading-[18px] text-muted">
            {translate(locale, 'xpanelFiles.fileManager.treeMoreFolders')}
          </li>
        )}
      </ul>
    )
  }

  const permissionBits = [
    { label: translate(locale, 'xpanelFiles.fileManager.owner'), shift: 6 },
    { label: translate(locale, 'xpanelFiles.fileManager.group'), shift: 3 },
    { label: translate(locale, 'xpanelFiles.fileManager.world'), shift: 0 },
  ] as const

  const secondaryActions: ActionMenuItem[] = [
    {
      id: 'new-file',
      label: translate(locale, 'xpanelFiles.fileManager.newFile'),
      icon: <FilePlus className="size-4" />,
      onSelect: () => openModal({ kind: 'new-file' }),
    },
    {
      id: 'new-folder',
      label: translate(locale, 'xpanelFiles.fileManager.newFolder'),
      icon: <FolderPlus className="size-4" />,
      onSelect: () => openModal({ kind: 'new-folder' }),
    },
    {
      id: 'toggle-hidden',
      label: showHidden
        ? translate(locale, 'xpanelFiles.fileManager.hideDotfiles')
        : translate(locale, 'xpanelFiles.fileManager.showHiddenFiles'),
      onSelect: () => setShowHidden(prev => !prev),
    },
    {
      id: 'refresh',
      label: t('common.refresh'),
      icon: <RefreshCw className="size-4" />,
      onSelect: () => {
        void loadDirectory()
      },
    },
  ]

  const editorLines = useMemo(() => editorDraft.split('\n'), [editorDraft])
  const findCount = useMemo(() => {
    if (!findQuery) return 0
    const escaped = findQuery.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
    return (editorDraft.match(new RegExp(escaped, 'gi')) ?? []).length
  }, [editorDraft, findQuery])

  const updateCursorPos = () => {
    const el = editorTextareaRef.current
    if (!el) return
    const pos = el.selectionStart ?? 0
    const before = el.value.slice(0, pos)
    const lines = before.split('\n')
    const line = lines.length
    const col = (lines[lines.length - 1]?.length ?? 0) + 1
    setCursorLineCol({ line, col })
  }

  return (
    <div className="space-y-4 min-w-0">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xpanelFiles.fileManager.upload'),
          icon: <Upload className="size-4" />,
          disabled: !validUsername,
          onClick: () => openModal({ kind: 'upload' }),
        }}
        secondaryActions={secondaryActions}
      />

      {/* Directory Breadcrumb & Location Bar */}
      <Card className="ds-card--row">
        <div className="flex flex-wrap items-center gap-1.5 min-w-0 flex-1">
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            disabled={historyIndex <= 0}
            aria-label={t('common.back')}
            onClick={() => {
              if (historyIndex <= 0) return
              const nextIdx = historyIndex - 1
              setHistoryIndex(nextIdx)
              setCurrentDir(navHistory[nextIdx] ?? '')
            }}
          >
            <ArrowLeft className="size-4 rtl:-scale-x-100" />
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            disabled={!currentDir}
            aria-label={translate(locale, 'xpanelFiles.fileManager.parentDirectory')}
            onClick={() => navigateTo(parentAccountPath(currentDir))}
          >
            <ArrowUp className="size-4" />
          </Button>
          <nav aria-label={translate(locale, 'xpanelFiles.fileManager.currentDirectory')} className="flex flex-wrap items-center gap-1 min-w-0 max-w-full">
            <button
              type="button"
              onClick={() => navigateTo('')}
              className={`inline-flex items-center gap-1.5 rounded-control px-2 py-1 min-h-[44px] sm:min-h-[32px] max-w-full min-w-0 text-[13px] leading-[20px] font-mono cursor-pointer ${
                currentDir === '' ? 'bg-accent-soft text-accent font-semibold' : 'text-text-2 hover:bg-subtle'
              }`}
            >
              <Home className="size-3.5 shrink-0" aria-hidden="true" />
              <Bdi className="truncate">{accountHome || username}</Bdi>
            </button>
            {pathSegments.map((seg, idx) => {
              const segPath = pathSegments.slice(0, idx + 1).join('/')
              const isLeaf = idx === pathSegments.length - 1
              return (
                <span key={segPath} className="inline-flex items-center gap-1 max-w-full min-w-0">
                  <ChevronRight className="size-3.5 text-muted shrink-0 rtl:-scale-x-100" aria-hidden="true" />
                  <button
                    type="button"
                    onClick={() => navigateTo(segPath)}
                    className={`rounded-control px-2 py-1 min-h-[44px] sm:min-h-[32px] max-w-full min-w-0 truncate text-[13px] leading-[20px] font-mono cursor-pointer ${
                      isLeaf ? 'bg-accent-soft text-accent font-semibold' : 'text-text-2 hover:bg-subtle'
                    }`}
                  >
                    <Bdi>{readableName(seg)}</Bdi>
                  </button>
                </span>
              )
            })}
          </nav>
        </div>

        <div className="flex flex-wrap items-center gap-2 min-w-0 max-w-full">
          {diskUsedBytes !== null ? (
            <span className="text-[12px] leading-[18px] text-muted tabular-nums">
              <Bdi>
                {formatBytes(diskUsedBytes, locale)}
                {typeof diskLimitMb === 'number' ? ` / ${formatBytes(diskLimitMb * 1024 * 1024, locale)}` : ''}
              </Bdi>
            </span>
          ) : accountContextError && (
            <span className="text-[12px] leading-[18px] text-muted">
              {t('toolsGrid.info.diskUsage')}: {t('states.unavailable')}
            </span>
          )}
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<FilePlus className="size-3.5" />}
            onClick={() => openModal({ kind: 'new-file' })}
          >
            {translate(locale, 'xpanelFiles.fileManager.newFile')}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            leadingIcon={<FolderPlus className="size-3.5" />}
            onClick={() => openModal({ kind: 'new-folder' })}
          >
            {translate(locale, 'xpanelFiles.fileManager.newFolder')}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            onClick={() => openModal({ kind: 'go-path' })}
          >
            {translate(locale, 'xpanelFiles.fileManager.goPath')}
          </Button>
          <Link to="/files/trash" className="ds-btn ds-btn--ghost ds-btn--sm">
            <Trash2 className="size-3.5" aria-hidden="true" />
            <span>{translate(locale, 'xpanelFiles.fileManager.trashSpan')}</span>
          </Link>
        </div>
      </Card>

      {clipboard && (
        <div
          role="region"
          aria-label={translate(locale, 'xpanelFiles.fileManager.clipboard')}
          className="rounded-card border border-accent-line bg-accent-soft px-4 py-2.5 flex flex-wrap items-center justify-between gap-3"
        >
          <span className="text-[13px] leading-[20px] font-medium text-accent">
            {clipboard.mode === 'cut'
              ? translate(locale, 'xpanelFiles.fileManager.entriescountItemSReadyMove', { entriesCount: formatNumber(clipboard.entries.length, locale) })
              : translate(locale, 'xpanelFiles.fileManager.entriescountItemSReadyCopy', { entriesCount: formatNumber(clipboard.entries.length, locale) })}
          </span>
          <div className="flex items-center gap-2">
            <Button variant="primary" size="sm" loading={modalBusy} onClick={() => { void handlePasteClipboard() }}>
              {translate(locale, 'xpanelFiles.fileManager.pasteHere')}
            </Button>
            <Button variant="ghost" size="sm" onClick={() => setClipboard(null)}>
              {t('common.clear')}
            </Button>
          </div>
        </div>
      )}

      {archiveJob.job && <JobProgress job={archiveJob.job} />}
      <RunningJobs kindPrefix="files." except={archiveJob.job?.id} />

      {/* Split Folder Tree + DataTable File List */}
      <div className="grid grid-cols-1 lg:grid-cols-12 gap-4 items-start">
        <aside className="lg:col-span-3 min-w-0">
          <Card>
            <div className="flex items-center justify-between gap-2 pb-2 border-b border-line">
              <h2 className="text-[14px] leading-[22px] font-semibold text-text">
                {translate(locale, 'xpanelFiles.common.folders')}
              </h2>
              <span className="lg:hidden">
                <Button
                  variant="ghost"
                  size="sm"
                  aria-expanded={treeOpenMobile}
                  onClick={() => setTreeOpenMobile(prev => !prev)}
                >
                  {treeOpenMobile ? t('common.close') : translate(locale, 'xpanelFiles.fileManager.browse')}
                </Button>
              </span>
            </div>
            <nav
              aria-label={translate(locale, 'xpanelFiles.fileManager.folderTree')}
              className={`${treeOpenMobile ? 'block' : 'hidden'} lg:block pt-2 lg:max-h-[520px] lg:overflow-y-auto`}
            >
              <div className="flex items-center gap-1">
                <button
                  type="button"
                  onClick={() => {
                    void toggleTreeExpand('')
                  }}
                  aria-label={expandedDirs.has('')
                    ? translate(locale, 'xpanelFiles.fileManager.collapseHomeFolder')
                    : translate(locale, 'xpanelFiles.fileManager.expandHomeFolder')}
                  className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[24px] sm:min-h-[24px] rounded-control text-muted hover:text-text cursor-pointer shrink-0"
                >
                  {expandedDirs.has('') ? <ChevronDown className="size-3.5" aria-hidden="true" /> : <ChevronRight className="size-3.5 rtl:-scale-x-100" aria-hidden="true" />}
                </button>
                <button
                  type="button"
                  onClick={() => navigateTo('')}
                  aria-current={currentDir === '' ? 'location' : undefined}
                  className={`flex-1 min-w-0 flex items-center gap-2 rounded-control px-2 py-1.5 min-h-[44px] sm:min-h-[30px] text-[13px] leading-[18px] text-start cursor-pointer ${
                    currentDir === ''
                      ? 'bg-accent-soft text-accent font-semibold'
                      : 'text-text-2 hover:bg-subtle hover:text-text'
                  }`}
                >
                  <Home className="size-3.5 shrink-0" aria-hidden="true" />
                  <Bdi className="font-mono truncate">{accountHome || username || '/'}</Bdi>
                </button>
              </div>
              {renderTreeBranch('', 0)}
            </nav>
          </Card>
        </aside>

        <section className="lg:col-span-9 min-w-0 grid gap-4 content-start">
          {/* A page too far into a very large folder is refused: the table stays, for its search and its other pages. */}
          {loadError && !(loading && !turning) && <FilesLoadError error={loadError} onRetry={loadDirectory} />}
          {loading && !turning ? (
            <FilesTableLoading rows={6} columns={5} />
          ) : (!loadError || turning) && (
            <DataTable
              rows={entries}
              serverPage={listing?.paged ? { ...asked, total: listing.total, onChange: next => setFolderPage({ dir: currentDir, ...next }) } : undefined}
              columns={columns}
              rowActions={rowActions}
              getRowId={row => row.path}
              getRowLabel={row => readableName(row.name)}
              selectable
              bulkActions={bulkActions}
              searchable
              searchPlaceholder={translate(locale, 'xpanelFiles.fileManager.filterFilesFolder')}
              searchMatcher={(row, q) => readableName(row.name).toLowerCase().includes(q)}
              pageSize={25}
              emptyTitle={translate(locale, 'xpanelFiles.fileManager.directoryEmpty')}
              emptyDescription={translate(locale, 'xpanelFiles.fileManager.uploadFilesCreateNewFile')}
              toolbarExtra={
                <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                  {translate(locale, 'xpanelFiles.fileManager.entriescountItems', { entriesCount: formatNumber(listing?.total ?? 0, locale) })}
                </span>
              }
            />
          )}
        </section>
      </div>

      {/* Create / Rename / Move / Copy / Chmod / Compress / Extract / Go-to-Path / Upload / Share Dialogs */}
      <Dialog
        open={modal.kind !== 'none'}
        onOpenChange={(open) => {
          if (!open && !modalBusy) setModal({ kind: 'none' })
        }}
        title={
          modal.kind === 'new-file' ? translate(locale, 'xpanelFiles.fileManager.createNewFile')
            : modal.kind === 'new-folder' ? translate(locale, 'xpanelFiles.fileManager.createNewFolder')
            : modal.kind === 'go-path' ? translate(locale, 'xpanelFiles.fileManager.goFolderPath')
            : modal.kind === 'rename' ? translate(locale, 'xpanelFiles.fileManager.renameItem')
            : modal.kind === 'relocate' ? (modal.mode === 'move' ? translate(locale, 'xpanelFiles.fileManager.moveItems') : translate(locale, 'xpanelFiles.fileManager.copyItems'))
            : modal.kind === 'chmod' ? translate(locale, 'xpanelFiles.fileManager.changePermissions')
            : modal.kind === 'compress' ? translate(locale, 'xpanelFiles.fileManager.compressItems')
            : modal.kind === 'extract' ? translate(locale, 'xpanelFiles.fileManager.extractArchive')
            : modal.kind === 'upload' ? translate(locale, 'xpanelFiles.fileManager.uploadFiles')
            : modal.kind === 'share' ? translate(locale, 'xpanelFiles.fileManager.createTemporaryShareLink')
            : ''
        }
        footer={
          modal.kind === 'upload' ? (
            <Button variant="secondary" onClick={() => setModal({ kind: 'none' })}>
              {t('common.close')}
            </Button>
          ) : modal.kind === 'share' && shareResultUrl ? (
            <Button variant="primary" onClick={() => setModal({ kind: 'none' })}>
              {t('common.close')}
            </Button>
          ) : (
            <>
              <Button variant="secondary" onClick={() => setModal({ kind: 'none' })} disabled={modalBusy}>
                {t('common.cancel')}
              </Button>
              <Button variant="primary" loading={modalBusy} disabled={folderRefused} onClick={() => { void handleModalSubmit() }}>
                {modal.kind === 'go-path'
                  ? translate(locale, 'xpanelFiles.fileManager.open')
                  : modal.kind === 'compress'
                    ? translate(locale, 'xpanelFiles.fileManager.compress')
                    : modal.kind === 'extract'
                      ? translate(locale, 'xpanelFiles.fileManager.extract')
                      : modal.kind === 'share'
                        ? translate(locale, 'xpanelFiles.fileManager.createLink')
                        : t('common.apply')}
              </Button>
            </>
          )
        }
      >
        <div className="space-y-4">
          {(modal.kind === 'new-file' || modal.kind === 'new-folder' || modal.kind === 'rename') && (
            <Field
              label={
                modal.kind === 'new-file'
                  ? translate(locale, 'xpanelFiles.fileManager.fileName')
                  : modal.kind === 'new-folder'
                    ? translate(locale, 'xpanelFiles.fileManager.folderName')
                    : translate(locale, 'xpanelFiles.fileManager.newName')
              }
              required
              hint={modal.kind === 'rename' && nameProblem(modal.entry.name)
                ? translate(locale, 'xpanelFiles.fileManager.renameAsShown')
                : translate(locale, 'xpanelFiles.fileManager.insideCurrentdir', { currentDir: readableName(currentDir) || '/' })}
            >
              {({ id, invalid, describedBy }) => (
                <Input
                  id={id}
                  value={inputValue}
                  onChange={e => setInputValue(e.target.value)}
                  aria-invalid={invalid || undefined}
                  aria-describedby={describedBy}
                  placeholder={modal.kind === 'new-folder' ? 'assets' : 'index.html'}
                  technicalLtr
                  autoFocus
                />
              )}
            </Field>
          )}

          {(modal.kind === 'go-path' || modal.kind === 'relocate' || modal.kind === 'extract') && (
            <FolderPathField
              key={modal.kind}
              label={translate(locale, 'xpanelFiles.fileManager.accountrelativeFolderPath')}
              value={inputValue}
              onChange={setInputValue}
              home={accountHome}
              expect={modal.kind === 'extract' ? 'any' : 'folder'}
              problem={folderProblem}
              onCheck={setFolderCheck}
              browsing
              autoFocus
            />
          )}

          {modal.kind === 'compress' && (
            <div className="space-y-4">
              <Field label={translate(locale, 'xpanelFiles.fileManager.archiveName')} required>
                {({ id }) => (
                  <Input
                    id={id}
                    value={inputValue}
                    onChange={e => setInputValue(e.target.value)}
                    technicalLtr
                    autoFocus
                  />
                )}
              </Field>
              <Field label={translate(locale, 'xpanelFiles.fileManager.format')}>
                {({ id }) => (
                  <Select
                    id={id}
                    value={archiveFormat}
                    onValueChange={setArchiveFormat}
                    options={[
                      { value: '.tar.gz', label: '.tar.gz' },
                      { value: '.zip', label: '.zip' },
                      { value: '.tar', label: '.tar' },
                      { value: '.tar.bz2', label: '.tar.bz2' },
                      { value: '.tar.zst', label: '.tar.zst' },
                    ]}
                  />
                )}
              </Field>
            </div>
          )}

          {modal.kind === 'chmod' && (
            <div className="space-y-4">
              <p className="text-[13px] leading-[20px] text-muted">
                {translate(locale, 'xpanelFiles.fileManager.maximumAllowedModeChmodceilingWorldwritable', { chmodCeiling: formatOctalMode(chmodCeiling) })}
              </p>
              <div className="rounded-card border border-line overflow-hidden">
                <table className="ds-table">
                  <thead>
                    <tr>
                      <th scope="col">{translate(locale, 'xpanelFiles.fileManager.scope')}</th>
                      <th scope="col">{translate(locale, 'xpanelFiles.fileManager.read4')}</th>
                      <th scope="col">{translate(locale, 'xpanelFiles.fileManager.write2')}</th>
                      <th scope="col">{translate(locale, 'xpanelFiles.fileManager.execute1')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {permissionBits.map(row => (
                      <tr key={row.shift}>
                        <td className="font-medium text-text">{row.label}</td>
                        {[4, 2, 1].map((bitVal) => {
                          const bitMask = bitVal << row.shift
                          const allowed = (bitMask & chmodCeiling) === bitMask
                          const checked = (chmodMode & bitMask) === bitMask
                          return (
                            <td key={bitVal}>
                              <label className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[28px] sm:min-h-[28px] cursor-pointer">
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  disabled={!allowed}
                                  aria-label={`${row.label} ${bitVal}`}
                                  onChange={(e) => {
                                    setChmodMode(prev => (e.target.checked ? prev | bitMask : prev & ~bitMask))
                                  }}
                                  className="size-4 accent-accent cursor-pointer"
                                />
                              </label>
                            </td>
                          )
                        })}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
              <Field label={translate(locale, 'xpanelFiles.fileManager.octalMode')}>
                {({ id }) => (
                  <Input
                    id={id}
                    value={formatOctalMode(chmodMode)}
                    onChange={(e) => {
                      const parsed = parseOctalMode(e.target.value, chmodCeiling)
                      if (parsed !== null) setChmodMode(parsed)
                      setSecondaryValue(e.target.value)
                    }}
                    technicalLtr
                  />
                )}
              </Field>
              {secondaryValue && parseOctalMode(secondaryValue, chmodCeiling) === null && (
                <p className="text-[12px] leading-[18px] text-muted">
                  {translate(locale, 'xpanelFiles.fileManager.enter34OctalDigits')}
                </p>
              )}
            </div>
          )}

          {modal.kind === 'upload' && (
            <div className="space-y-4">
              <div
                onDragOver={(e) => {
                  e.preventDefault()
                  setDragActive(true)
                }}
                onDragLeave={() => setDragActive(false)}
                onDrop={(e) => {
                  e.preventDefault()
                  setDragActive(false)
                  void handleUploadFiles(e.dataTransfer.files)
                }}
                className={`rounded-card border-2 border-dashed p-6 text-center space-y-3 ${
                  dragActive ? 'border-accent bg-accent-soft' : 'border-line bg-subtle'
                }`}
              >
                <Upload className="size-6 mx-auto text-accent" aria-hidden="true" />
                <div className="space-y-1">
                  <p className="text-[14px] leading-[22px] font-semibold text-text">
                    {translate(locale, 'xpanelFiles.fileManager.dropFilesHereUpload')}
                  </p>
                  <p className="text-[13px] leading-[20px] text-muted">
                    {translate(locale, 'xpanelFiles.fileManager.up20MibPer')}
                  </p>
                </div>
                <input
                  ref={fileInputRef}
                  type="file"
                  multiple
                  aria-label={translate(locale, 'xpanelFiles.fileManager.selectFilesUpload')}
                  className="sr-only"
                  onChange={(e) => {
                    void handleUploadFiles(e.target.files)
                    e.target.value = ''
                  }}
                />
                <Button
                  variant="primary"
                  size="sm"
                  onClick={() => fileInputRef.current?.click()}
                >
                  {translate(locale, 'xpanelFiles.fileManager.chooseFiles')}
                </Button>
              </div>

              <Switch
                checked={uploadOverwrite}
                onCheckedChange={setUploadOverwrite}
                label={translate(locale, 'xpanelFiles.fileManager.overwriteExistingFiles')}
              />

              {uploadQueue.length > 0 && (
                <ul className="list-none p-0 space-y-2 max-h-48 overflow-y-auto">
                  {uploadQueue.map(item => (
                    <li
                      key={item.id}
                      className="rounded-control border border-line bg-surface px-3 py-2 flex items-center justify-between gap-2 text-[13px] leading-[20px]"
                    >
                      <div className="min-w-0 flex-1">
                        <Bdi className="font-mono text-text truncate block">{item.name}</Bdi>
                        <span className="text-[12px] text-muted tabular-nums">
                          {formatBytes(item.sizeBytes, locale)}
                          {item.message ? ` · ${item.message}` : ''}
                        </span>
                      </div>
                      <StatusBadge
                        tone={
                          item.status === 'done' ? 'ok'
                            : item.status === 'error' ? 'bad'
                            : item.status === 'uploading' ? 'info'
                            : 'neutral'
                        }
                        label={
                          item.status === 'done' ? translate(locale, 'xpanelFiles.fileManager.done')
                            : item.status === 'error' ? t('common.failed')
                            : item.status === 'uploading' ? translate(locale, 'xpanelFiles.fileManager.uploading')
                            : t('common.pending')
                        }
                      />
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}

          {modal.kind === 'share' && (
            <div className="space-y-4">
              <div className="rounded-control bg-subtle border border-line px-3 py-2 text-[13px] leading-[20px] font-mono text-text">
                <Bdi>{readableName(modal.entry.path)}</Bdi>
              </div>
              {shareResultUrl ? (
                <div className="space-y-3">
                  <p className="text-[13px] leading-[20px] text-ok font-medium">
                    {translate(locale, 'xpanelFiles.fileManager.copyShareLinkNowSecret')}
                  </p>
                  <div className="flex items-center gap-2">
                    <Input value={shareResultUrl} readOnly technicalLtr aria-label={translate(locale, 'xpanelFiles.fileManager.shareLinkUrl')} />
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        void navigator.clipboard?.writeText(shareResultUrl)
                        pushToast({ title: translate(locale, 'xpanelFiles.fileManager.copiedClipboard'), tone: 'ok' })
                      }}
                    >
                      {translate(locale, 'xpanelFiles.common.copy')}
                    </Button>
                  </div>
                </div>
              ) : (
                <Field label={translate(locale, 'xpanelFiles.fileManager.linkExpiry')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={shareHours}
                      onValueChange={setShareHours}
                      options={[
                        { value: '1', label: translate(locale, 'xpanelFiles.fileManager.1Hour') },
                        { value: '12', label: translate(locale, 'xpanelFiles.fileManager.12Hours') },
                        { value: '24', label: translate(locale, 'xpanelFiles.fileManager.24Hours') },
                        { value: '72', label: translate(locale, 'xpanelFiles.fileManager.72Hours') },
                        { value: '168', label: translate(locale, 'xpanelFiles.fileManager.7Days') },
                      ]}
                    />
                  )}
                </Field>
              )}
            </div>
          )}

          {modalError && <ErrorState message={modalError} />}
        </div>
      </Dialog>

      {/* In-App Monospace Code Editor Drawer */}
      <DialogPrimitive.Root
        open={!!editorEntry}
        onOpenChange={(open) => {
          if (!open) void changeEditor('close')
        }}
      >
        <DialogPrimitive.Portal>
          <DialogPrimitive.Overlay className="ds-overlay" />
          <DialogPrimitive.Content className="fixed inset-y-0 inset-e-0 z-[80] w-[min(96vw,820px)] max-h-dvh flex flex-col overflow-y-auto overscroll-contain bg-surface text-text border-s border-line p-4 sm:p-6 shadow-[var(--shadow)]">
            <div className="flex items-start justify-between gap-4 pb-4 border-b border-line">
              <div className="min-w-0 flex-1 space-y-1">
                <div className="flex flex-wrap items-center gap-2">
                  <DialogPrimitive.Title className="text-[18px] leading-[24px] font-semibold text-text min-w-0 wrap-anywhere">
                    <Bdi className="font-mono">{readableName(editorEntry?.path ?? '')}</Bdi>
                  </DialogPrimitive.Title>
                  <StatusBadge tone="info" label={editorLang} />
                  {editorDirty && <StatusBadge tone="warn" label={translate(locale, 'xpanelFiles.fileManager.unsaved')} />}
                </div>
                <DialogPrimitive.Description className="text-[12px] leading-[18px] text-muted tabular-nums">
                  {editorBaseline ? (
                    <>
                      {translate(locale, 'xpanelFiles.fileManager.modifiedLabel')}{' '}
                      <Bdi data-ds-ts="true">{formatDateTime(editorBaseline.mtime, locale)}</Bdi>
                      {' · '}
                      <Bdi>{formatBytes(editorDraftBytes, locale)} / 1.0 MiB</Bdi>
                      {' · '}
                      {translate(locale, 'xpanelFiles.fileManager.lnLineColCol', { line: formatNumber(cursorLineCol.line, locale), col: formatNumber(cursorLineCol.col, locale) })}
                    </>
                  ) : editorLoading ? t('common.loading') : t('common.unavailable')}
                </DialogPrimitive.Description>
              </div>
              <DialogPrimitive.Close asChild>
                <button
                  type="button"
                  aria-label={t('common.close')}
                  disabled={editorSaving}
                  className="ds-btn ds-btn--ghost ds-btn--sm ds-btn--icon shrink-0"
                >
                  <X className="size-4" aria-hidden="true" />
                </button>
              </DialogPrimitive.Close>
            </div>

            {/* Editor Toolbar */}
            <div className="flex flex-wrap items-center justify-between gap-2 py-3 border-b border-line">
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant={findOpen ? 'primary' : 'secondary'}
                  size="sm"
                  leadingIcon={<Search className="size-3.5" />}
                  aria-expanded={findOpen}
                  disabled={!editorBaseline || editorLoading}
                  onClick={() => setFindOpen(prev => !prev)}
                >
                  {translate(locale, 'xpanelFiles.fileManager.findReplace')}
                </Button>
                <Button
                  variant={editorWrap ? 'primary' : 'secondary'}
                  size="sm"
                  leadingIcon={<WrapText className="size-3.5" />}
                  aria-pressed={editorWrap}
                  disabled={!editorBaseline || editorLoading}
                  onClick={() => setEditorWrap(prev => !prev)}
                >
                  {translate(locale, 'xpanelFiles.fileManager.wrap')}
                </Button>
                <Button
                  variant={editorPreviewMode ? 'primary' : 'secondary'}
                  size="sm"
                  disabled={!editorBaseline || editorLoading}
                  onClick={() => setEditorPreviewMode(prev => !prev)}
                >
                  {editorPreviewMode ? translate(locale, 'xpanelFiles.fileManager.edit') : translate(locale, 'xpanelFiles.fileManager.highlightView')}
                </Button>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <div className="w-32">
                  <Select
                    value={editorCharset}
                    ariaLabel={translate(locale, 'xpanelFiles.fileManager.characterSet')}
                    disabled={editorLoading || editorSaving}
                    onValueChange={next => void changeEditor(next as EditorCharset)}
                    options={[
                      { value: 'UTF-8', label: 'UTF-8' },
                      { value: 'ISO-8859-1', label: 'ISO-8859-1' },
                      { value: 'US-ASCII', label: 'US-ASCII' },
                    ]}
                  />
                </div>
                {editorCharset !== 'UTF-8' && (
                  <label className="inline-flex items-center gap-1.5 text-[12px] leading-[18px] text-text-2 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={editorFallbackUtf8}
                      onChange={e => setEditorFallbackUtf8(e.target.checked)}
                      className="size-4 accent-accent"
                    />
                    <span>{translate(locale, 'xpanelFiles.fileManager.fallbackUtf8')}</span>
                  </label>
                )}
              </div>
            </div>

            {findOpen && (
              <div className="py-3 border-b border-line flex flex-wrap items-center gap-2">
                <div className="flex-1 min-w-[160px]">
                  <Input
                    value={findQuery}
                    onChange={e => setFindQuery(e.target.value)}
                    placeholder={translate(locale, 'xpanelFiles.fileManager.find')}
                    aria-label={translate(locale, 'xpanelFiles.fileManager.findFile')}
                    technicalLtr
                  />
                </div>
                <span className="text-[12px] leading-[18px] text-muted tabular-nums">
                  {formatNumber(findCount, locale)}
                </span>
                <div className="flex-1 min-w-[160px]">
                  <Input
                    value={replaceQuery}
                    onChange={e => setReplaceQuery(e.target.value)}
                    placeholder={translate(locale, 'xpanelFiles.fileManager.replace')}
                    aria-label={translate(locale, 'xpanelFiles.fileManager.replaceArialabel')}
                    technicalLtr
                  />
                </div>
                <Button
                  variant="secondary"
                  size="sm"
                  leadingIcon={<Replace className="size-3.5" />}
                  disabled={!findQuery || editorSaving || editorLoading || !editorBaseline}
                  onClick={() => {
                    if (!findQuery) return
                    const escaped = findQuery.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
                    setEditorDraft(prev => prev.replace(new RegExp(escaped, 'gi'), () => replaceQuery))
                  }}
                >
                  {translate(locale, 'xpanelFiles.fileManager.replaceAll')}
                </Button>
              </div>
            )}

            {editorConflict && (
              <div className="mt-3">
                <ErrorState
                  title={translate(locale, 'xpanelFiles.fileManager.fileModifiedDisk')}
                  message={editorConflict}
                  onRetry={() => changeEditor(editorCharset)}
                  retryLabel={translate(locale, 'xpanelFiles.fileManager.reloadServerCopy')}
                />
              </div>
            )}

            {editorError && (
              <div className="mt-3">
                <ErrorState message={editorError} />
              </div>
            )}

            <div className="flex-1 min-h-44 mt-3 rounded-card border border-line bg-sunken overflow-hidden flex">
              {editorLoading ? (
                <div role="status" className="p-4 text-[13px] text-muted">{t('common.loading')}</div>
              ) : !editorBaseline ? null : editorPreviewMode ? (
                <div className="flex-1 overflow-auto p-4 font-mono text-[13px] leading-[20px] text-text" dir="ltr">
                  {editorLines.map((line, idx) => (
                    <div key={idx} className="flex gap-4">
                      <span className="select-none w-10 text-end text-muted tabular-nums shrink-0">{idx + 1}</span>
                      <span className="whitespace-pre">{renderHighlightedLine(line, editorLang)}</span>
                    </div>
                  ))}
                </div>
              ) : (
                <>
                  <pre
                    ref={editorGutterRef}
                    aria-hidden="true"
                    className="py-3 px-3 bg-subtle border-e border-line text-end font-mono text-[13px] leading-[20px] text-muted select-none overflow-hidden tabular-nums shrink-0"
                  >
                    {editorLines.map((_, idx) => idx + 1).join('\n')}
                  </pre>
                  <textarea
                    ref={editorTextareaRef}
                    aria-label={translate(locale, 'xpanelFiles.fileManager.fileContents')}
                    value={editorDraft}
                    readOnly={editorSaving}
                    dir="ltr"
                    spellCheck={false}
                    wrap={editorWrap ? 'soft' : 'off'}
                    onChange={(e) => {
                      setEditorDraft(e.target.value)
                      updateCursorPos()
                    }}
                    onClick={updateCursorPos}
                    onKeyUp={updateCursorPos}
                    onScroll={(e) => {
                      if (editorGutterRef.current) {
                        editorGutterRef.current.scrollTop = e.currentTarget.scrollTop
                      }
                    }}
                    onKeyDown={(e) => {
                      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
                        e.preventDefault()
                        void handleSaveEditor()
                      }
                    }}
                    className="flex-1 min-w-0 resize-none border-0 bg-transparent p-3 font-mono text-[16px] sm:text-[13px] leading-[20px] text-text focus-visible:-outline-offset-2"
                  />
                </>
              )}
            </div>

            <div className="mt-4 pt-4 border-t border-line flex flex-wrap items-center justify-between gap-3">
              <Button
                variant="ghost"
                size="sm"
                leadingIcon={<RefreshCw className="size-3.5" />}
                disabled={editorLoading || editorSaving}
                onClick={() => void changeEditor(editorCharset)}
              >
                {translate(locale, 'xpanelFiles.fileManager.reload')}
              </Button>
              <div className="flex flex-wrap items-center gap-2">
                <Button variant="secondary" onClick={() => void changeEditor('close')} disabled={editorSaving}>
                  {t('common.close')}
                </Button>
                <Button
                  variant="primary"
                  leadingIcon={editorSaving ? undefined : <Save className="size-4" />}
                  loading={editorSaving}
                  disabled={!editorBaseline || editorLoading || !editorDirty || editorDraftBytes > FILE_MAX_EDIT_BYTES}
                  onClick={() => {
                    void handleSaveEditor()
                  }}
                >
                  {t('common.save')}
                </Button>
              </div>
            </div>
          </DialogPrimitive.Content>
        </DialogPrimitive.Portal>
      </DialogPrimitive.Root>
      <ConfirmDialog
        reversible={false}
        open={discardChange !== null}
        onOpenChange={open => { if (!open) setDiscardChange(null) }}
        title={t('states.discardEdits')}
        description={translate(locale, 'xpanelFiles.fileManager.changesFileLostCannotUndone')}
        targetLabel={readableName(editorEntry?.path ?? '')}
        confirmLabel={t('common.discard')}
        destructive
        onConfirm={() => { if (discardChange) return changeEditor(discardChange, true) }}
      />
      {imageTarget && (
        <ImageToolsDialog entry={imageTarget} onClose={() => setImageTarget(null)} onChanged={() => loadDirectory()} />
      )}
    </div>
  )
}
