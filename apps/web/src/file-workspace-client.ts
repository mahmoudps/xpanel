/// <reference lib="dom" />
import { DISPLAY_DATETIME_BINDING, formatDisplayDateTime as canonicalFormatDisplayDateTime } from './tokens.ts'
import type { MessageValues } from './i18n.ts'
import './i18n.ts'
import { clientTemplate as canonicalClientTemplate, clientTemplateSlot as canonicalClientTemplateSlot, cloneClientTemplate as canonicalCloneClientTemplate } from './client-templates.ts'
import { ASCII_BYTES_BINDING, formatIsolatedBytes as canonicalFormatClientBytes } from './display-format.ts'

// Module-local aliases retained for browser IIFE serialization.
const formatClientBytes = canonicalFormatClientBytes
const clientTemplate = canonicalClientTemplate
const clientTemplateSlot = canonicalClientTemplateSlot
const cloneClientTemplate = canonicalCloneClientTemplate
const formatDisplayDateTime = canonicalFormatDisplayDateTime

export const WORKSPACE_EDIT_BYTES = 1024 * 1024
export const WORKSPACE_BINARY_BYTES = 2 * 1024 * 1024
export interface WorkspaceEntry { name: string; path: string; kind: 'file' | 'directory' | 'symlink'; sizeBytes: number; mode: number; mtime: string }
export interface WorkspaceText { path: string; content: string; sizeBytes: number; mtime: string }
type WorkspaceRequest = Record<string, unknown>
type WorkspaceSend = (body: WorkspaceRequest) => Promise<unknown>
type WorkspaceConfirm = (options: Record<string, unknown>) => Promise<string | boolean | null>

function workspaceObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value)
}

export function workspacePath(value: unknown, root = false): string {
  if (typeof value !== 'string' || !value.isWellFormed() || new TextEncoder().encode(value).length > 4096 || /[\u0000-\u001f\u007f-\u009f\u2028\u2029\\]/.test(value) || value.startsWith('/') || /^[a-z]:/i.test(value)) {
    throw new Error('invalid_account_path')
  }
  if (value === '' && root) return value
  if (value === '.trash' || value.startsWith('.trash/')) throw new Error('invalid_account_path')
  if (value.split('/').some(part => !part || part === '.' || part === '..')) throw new Error('invalid_account_path')
  return value
}

export function workspaceLeaf(value: unknown): string {
  const path = workspacePath(value)
  if (path.includes('/')) throw new Error('name_must_be_one_leaf')
  return path
}

/** Parses an operator-entered octal mode and enforces the approved ceiling (0640 file / 0750 folder). */
export function workspaceMode(value: unknown, ceiling: number): number {
  if (typeof value !== 'string' || !/^0?[0-7]{3}$/.test(value.trim())) throw new Error('invalid_file_mode')
  if (!Number.isSafeInteger(ceiling) || ceiling <= 0 || ceiling > 0o7777) throw new Error('invalid_file_mode_ceiling')
  const mode = Number.parseInt(value.trim(), 8)
  if (mode <= 0 || (mode & ~ceiling) !== 0) throw new Error('file_mode_exceeds_ceiling')
  return mode
}

export function workspaceTextBytes(value: unknown): number {
  if (typeof value !== 'string' || !value.isWellFormed()) throw new Error('invalid_unicode_text')
  const bytes = new TextEncoder().encode(value).length
  if (bytes > WORKSPACE_EDIT_BYTES) throw new Error('editor_limit_exceeded')
  return bytes
}

function workspaceTime(value: unknown): value is string {
  if (typeof value !== 'string' || !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,3})?Z$/.test(value)) return false
  const date = new Date(value)
  if (!Number.isFinite(date.getTime())) return false
  const normalized = value.includes('.') ? value.replace(/\.(\d{1,3})Z$/, (_, digits: string) => '.' + digits.padEnd(3, '0') + 'Z') : value.replace(/Z$/, '.000Z')
  return date.toISOString() === normalized
}

export function workspaceEntry(value: unknown, path?: string): WorkspaceEntry {
  if (!workspaceObject(value) || typeof value.name !== 'string' || typeof value.path !== 'string' || !['file', 'directory', 'symlink'].includes(String(value.kind)) || typeof value.sizeBytes !== 'number' || !Number.isSafeInteger(value.sizeBytes) || value.sizeBytes < 0 || typeof value.mode !== 'number' || !Number.isSafeInteger(value.mode) || value.mode < 0 || value.mode > 0o7777 || !workspaceTime(value.mtime)) {
    throw new Error('invalid_file_entry')
  }
  const actual = workspacePath(value.path)
  if ((path !== undefined && actual !== path) || value.name !== actual.split('/').at(-1)) throw new Error('wrong_file_target')
  return value as unknown as WorkspaceEntry
}

export function workspaceListing(value: unknown, directory: string): WorkspaceEntry[] {
  workspacePath(directory, true)
  if (!workspaceObject(value) || !Array.isArray(value.entries) || value.entries.length > 10000) throw new Error('invalid_directory_listing')
  const paths = new Set<string>()
  return value.entries.map(raw => {
    const row = workspaceEntry(raw)
    if (row.path.split('/').slice(0, -1).join('/') !== directory || paths.has(row.path)) throw new Error('wrong_directory_entry')
    paths.add(row.path)
    return row
  })
}

export function workspaceText(value: unknown, path: string): WorkspaceText {
  if (!workspaceObject(value) || value.path !== workspacePath(path) || typeof value.content !== 'string' || typeof value.sizeBytes !== 'number' || workspaceTextBytes(value.content) !== value.sizeBytes || !workspaceTime(value.mtime)) {
    throw new Error('invalid_file_text')
  }
  return value as unknown as WorkspaceText
}

export function workspaceBinary(value: unknown, path: string): Uint8Array {
  if (!workspaceObject(value) || value.path !== workspacePath(path) || typeof value.contentBase64 !== 'string' || value.contentBase64.length > Math.ceil(WORKSPACE_BINARY_BYTES / 3) * 4 || !Number.isSafeInteger(value.sizeBytes) || !workspaceTime(value.mtime) || !/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(value.contentBase64)) {
    throw new Error('invalid_binary_file')
  }
  let binary: string
  try { binary = atob(value.contentBase64) } catch { throw new Error('invalid_binary_file') }
  if (binary.length !== value.sizeBytes || binary.length > WORKSPACE_BINARY_BYTES || btoa(binary) !== value.contentBase64) throw new Error('invalid_binary_file')
  return Uint8Array.from(binary, character => character.charCodeAt(0))
}

export function workspaceCharsetLimit(charset: string): number {
  return charset === 'US-ASCII' ? 0x7f : 0xff
}

/** Text of a single-byte file; a byte outside the charset refuses, because it would show the wrong character. */
export function workspaceDecoded(value: unknown, path: string, charset: string): WorkspaceText {
  const bytes = workspaceBinary(value, path)
  const limit = workspaceCharsetLimit(charset)
  if (bytes.some(byte => byte > limit)) throw new Error('charset_mismatch')
  const content = Array.from(bytes, byte => String.fromCharCode(byte)).join('')
  return { path, content, sizeBytes: workspaceTextBytes(content), mtime: (value as { mtime: string }).mtime }
}

export function workspaceWriteUncertain(error: unknown): boolean {
  const failure = workspaceObject(error) ? error : {}
  const details = workspaceObject(failure.details) ? failure.details : {}
  if (['unknownOutcome', 'verificationRequired', 'stateChanged', 'needsAttention'].some(key => failure[key] === true || details[key] === true)) return true
  return !(failure.stateChanged === false || details.stateChanged === false)
}

export interface WorkspaceState { directory: string; hasListed: boolean; entries: WorkspaceEntry[]; opened: WorkspaceText | null; draft: string; dirty: boolean; busy: boolean; loading: boolean; uncertain: boolean; notice: string; noticeKind: string; charset: string; fallback: boolean }

export function createFileWorkspace(options: { send: WorkspaceSend; confirm?: WorkspaceConfirm; changed?: (state: WorkspaceState) => void }) {
  const copy = (message: string, values?: MessageValues) => xpT(message, values)
  const state: WorkspaceState = { directory: '', hasListed: false, entries: [], opened: null, draft: '', dirty: false, busy: false, loading: false, uncertain: false, notice: '', noticeKind: 'idle', charset: 'UTF-8', fallback: false }
  const readFile = async (send: WorkspaceSend, path: string, charset = state.charset): Promise<WorkspaceText> =>
    charset === 'UTF-8' ? workspaceText(await send({ op: 'read', path }), path) : workspaceDecoded(await send({ op: 'get-bytes', path }), path, charset)
  let directoryGeneration = 0, fileGeneration = 0, reviewPending: (() => Promise<void>) | null = null
  const emit = () => options.changed?.({ ...state, entries: state.entries, opened: state.opened ? { ...state.opened } : null })
  const note = (text: string, kind = 'read') => { state.notice = text; state.noticeKind = kind; emit() }
  const confirmDiscard = async () => {
    if (!state.dirty) return true
    if (state.busy) return false
    state.busy = true
    const token = fileGeneration
    emit()
    try { return (await options.confirm?.({ title: copy('Discard unsaved changes?'), body: copy('Your draft will be replaced only after the new file or directory is read successfully.'), confirm: copy('Discard draft'), danger: true })) === true && token === fileGeneration }
    catch { note(copy('Confirmation failed. Your draft is kept.'), 'failed'); return false }
    finally { state.busy = false; emit() }
  }
  const listReply = async (path: string) => workspaceListing(await options.send({ op: 'list', path }), path)
  const refresh = async () => {
    if (state.busy) return false
    const path = state.directory, token = ++directoryGeneration
    state.loading = true; emit()
    try {
      const rows = await listReply(path)
      if (token !== directoryGeneration || path !== state.directory) return false
      state.entries = rows; state.hasListed = true; note(copy('Directory read.')); return true
    } catch {
      if (token === directoryGeneration) note(copy('Directory could not be verified. Previous records are kept.'), 'failed')
      return false
    } finally { if (token === directoryGeneration) { state.loading = false; emit() } }
  }
  const navigate = async (value: string) => {
    if (state.busy || !await confirmDiscard()) return false
    let path: string
    try { path = workspacePath(value, true) } catch { note(copy('Invalid account-relative directory.'), 'failed'); return false }
    const token = ++directoryGeneration, editorToken = ++fileGeneration
    state.loading = true; emit()
    try {
      const rows = await listReply(path)
      if (token !== directoryGeneration || editorToken !== fileGeneration) return false
      state.directory = path; state.entries = rows; state.hasListed = true; state.opened = null; state.draft = ''; state.dirty = false; note(copy('Directory read.')); return true
    } catch {
      if (token === directoryGeneration && editorToken === fileGeneration) note(copy('Directory could not be verified. Your draft is kept.'), 'failed')
      return false
    } finally { if (token === directoryGeneration) { state.loading = false; emit() } }
  }
  const open = async (value: string) => {
    if (state.busy || !await confirmDiscard()) return false
    let path: string
    try { path = workspacePath(value) } catch { note(copy('Invalid file path.'), 'failed'); return false }
    const token = ++fileGeneration; ++directoryGeneration
    state.loading = true; emit()
    try {
      const file = await readFile(options.send, path)
      if (token !== fileGeneration) return false
      state.opened = file; state.draft = file.content; state.dirty = false; note(copy('File read.')); return true
    } catch (error) {
      if (token === fileGeneration) note(error instanceof Error && error.message === 'charset_mismatch' ? copy('This file has bytes outside {charset}. Choose another character set.', { charset: state.charset }) : copy('File could not be verified. Your draft is kept.'), 'failed')
      return false
    } finally { if (token === fileGeneration) { state.loading = false; emit() } }
  }
  const edit = (content: string) => { if (state.busy) return; fileGeneration++; state.loading = false; state.draft = content; state.dirty = state.opened ? content !== state.opened.content : content !== ''; emit() }
  const perform = async (prepare: () => Promise<WorkspaceRequest | null>, verify: (send: WorkspaceSend, request: WorkspaceRequest, reply: unknown) => Promise<void>, review: (send: WorkspaceSend, request: WorkspaceRequest) => Promise<void>, done?: (request: WorkspaceRequest) => void, messages?: { pending?: string; success?: (request: WorkspaceRequest) => string; refused?: (error: unknown) => string | null }) => {
    if (state.busy || state.uncertain) return false
    state.busy = true; state.loading = false; ++directoryGeneration; ++fileGeneration; emit()
    let dispatched = false
    try {
      const body = await prepare(); if (!body) return false
      reviewPending = () => review(options.send, body); dispatched = true
      if (messages?.pending) note(messages.pending, 'loading')
      const reply = await options.send(body); await verify(options.send, body, reply); done?.(body); reviewPending = null
      try { state.entries = await listReply(state.directory); state.hasListed = true }
      catch { note(copy('Operation verified; directory refresh failed.'), 'read'); return true }
      note(messages?.success?.(body) ?? copy('Operation acknowledged and current state verified.'), 'saved'); return true
    } catch (error) {
      state.uncertain = dispatched && workspaceWriteUncertain(error)
      note(state.uncertain ? copy('The write outcome is uncertain. Your draft is kept. Use Refresh or Reload to review current state before another change.') : messages?.refused?.(error) ?? copy('The operation was refused. Your draft is kept.'), state.uncertain ? 'uncertain' : 'failed')
      if (!dispatched && error instanceof Error && error.message === 'file_changed_before_save') note(copy('The file changed since it was opened. Your draft and original baseline are kept. Use Reload to explicitly reopen the current file.'), 'conflict')
      if (!dispatched && error instanceof Error && error.message === 'editor_limit_exceeded') note(copy('Text exceeds the 1 MiB UTF-8 editor limit. Your draft is kept.'), 'failed')
      return false
    } finally { state.busy = false; emit() }
  }
  const save = async () => {
    const baseline = state.opened ? { ...state.opened } : null, content = state.draft, charset = state.charset, fallback = state.fallback
    if (!baseline || !state.dirty) { note(copy('Open and edit a file first.'), 'failed'); return false }
    const fits = charset === 'UTF-8' || [...content].every(character => character.codePointAt(0)! <= workspaceCharsetLimit(charset)), kept = fits ? charset : 'UTF-8'
    if (!fits && !fallback) { note(copy('A character in the draft does not exist in {charset}. Nothing was saved.', { charset }), 'failed'); return false }
    return perform(async () => {
      workspaceTextBytes(content)
      const current = await readFile(options.send, baseline.path)
      if (current.content !== baseline.content || current.mtime !== baseline.mtime) throw new Error('file_changed_before_save')
      return { op: 'write', path: baseline.path, content, overwrite: true, mode: 0o640, ...(charset === 'UTF-8' ? {} : { to_charset: charset, fallback }) }
    }, async (send, _body, reply) => {
      const ack = workspaceEntry(reply, baseline.path)
      if (ack.kind !== 'file' || ack.mode !== 0o640 || ack.sizeBytes !== (kept === 'UTF-8' ? workspaceTextBytes(content) : content.length)) throw new Error('invalid_write_ack')
      const observed = await readFile(send, baseline.path, kept)
      if (observed.content !== content) throw new Error('write_readback_mismatch')
      state.opened = observed; state.draft = content; state.dirty = false; state.charset = kept
    }, async send => { await readFile(send, baseline.path) })
  }
  const review = async () => {
    if (state.busy || !state.uncertain || !reviewPending) return false
    state.busy = true; emit()
    try { await reviewPending(); state.uncertain = false; reviewPending = null; note(copy('Current state was read. The original write result is still unverified. Your draft and original baseline are kept; reopen explicitly to replace them.'), 'reviewed'); return true }
    catch { note(copy('Current state could not be verified. Further writes remain locked.'), 'uncertain'); return false }
    finally { state.busy = false; emit() }
  }
  const install = (file: WorkspaceText) => { const verified = workspaceText(file, file.path); state.opened = verified; state.draft = verified.content; state.dirty = false; emit() }
  const readAction = async (work: (send: WorkspaceSend) => Promise<void>) => {
    if (state.busy) return false
    const fileToken = fileGeneration, directoryToken = directoryGeneration
    try { await work(options.send); return true }
    catch { if (fileToken === fileGeneration && directoryToken === directoryGeneration) note(copy('The read operation could not be verified.'), 'failed'); return false }
  }
  const setCharset = (charset: string, fallback: boolean) => { state.charset = charset; state.fallback = fallback; emit() }
  return { state, refresh, navigate, open, edit, save, perform, review, confirmDiscard, install, readAction, setCharset }
}

export function workspaceTrash(value: unknown, path?: string): { id: string; originalPath: string; name: string; sizeBytes: number; deletedAt: string } {
  if (!workspaceObject(value) || typeof value.id !== 'string' || !/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i.test(value.id) || typeof value.originalPath !== 'string' || workspacePath(value.originalPath) !== value.originalPath || (path !== undefined && value.originalPath !== path) || value.name !== value.originalPath.split('/').at(-1) || typeof value.sizeBytes !== 'number' || !Number.isSafeInteger(value.sizeBytes) || value.sizeBytes < 0 || !workspaceTime(value.deletedAt)) {
    throw new Error('invalid_trash_result')
  }
  return value as unknown as { id: string; originalPath: string; name: string; sizeBytes: number; deletedAt: string }
}

export function workspaceTrashList(value: unknown): unknown[] {
  if (!workspaceObject(value) || !Array.isArray(value.items) || value.items.length > 10000) throw new Error('invalid_trash_list')
  const ids = new Set<string>()
  for (const raw of value.items) { const item = workspaceTrash(raw); if (ids.has(item.id)) throw new Error('duplicate_trash_id'); ids.add(item.id) }
  return value.items
}

/** Explains a definite move or copy refusal by its stable code; null leaves the generic refusal text. */
export function workspaceRelocateRefusal(error: unknown): string | null {
  const code = workspaceObject(error) ? error.code : undefined
  if (code === 'VALIDATION' || (error instanceof Error && ['invalid_account_path', 'destination_inside_source'].includes(error.message))) return xpT('Enter a different path inside your home. It cannot be the item itself or a folder inside it. Nothing was changed.')
  if (code === 'CONFLICT') return xpT('Something already exists at that path. Nothing was replaced.')
  if (code === 'FORBIDDEN') return xpT('The change was refused: the path leaves your home or crosses a link, the item is a link or special file, or your access does not allow file changes. Nothing was changed.')
  if (code === 'NOT_FOUND') return xpT('The item or the destination folder no longer exists. Refresh files to see the current state.')
  if (code === 'LIMIT_EXCEEDED') return xpT('This exceeds a file limit: 10000 items or 128 MiB per copy, or your disk quota. Nothing was changed.')
  if (code === 'PRECONDITION_FAILED') return xpT('File operations are unavailable on this server. Nothing was changed.')
  return null
}

/** Explains a definite compress or extract refusal by its stable code and reason; null leaves the generic refusal text. */
export function workspaceArchiveRefusal(error: unknown): string | null {
  const failure = workspaceObject(error) ? error : {}, details = workspaceObject(failure.details) ? failure.details : {}, code = failure.code
  if (details.reason === 'archive_format_unavailable') return xpT('This archive format is not available on this server. Nothing was changed.')
  if (details.reason === 'archive_capacity_busy') return xpT('Other archive work is running on this server. Try again shortly. Nothing was changed.')
  if (error instanceof Error && error.message === 'unsupported_archive_name') return xpT('End the archive name in .zip, .tar, .tar.gz, .tar.bz2 or .tar.zst. Nothing was changed.')
  if (code === 'VALIDATION' || (error instanceof Error && ['invalid_account_path', 'destination_inside_source'].includes(error.message))) return xpT('Use a path inside your home, outside the item itself, and a complete, unencrypted zip, tar, tar.gz, tar.bz2, tar.zst, gz, bz2 or zst file. Nothing was changed.')
  if (code === 'CONFLICT') return xpT('An item with that name already exists, or the archive repeats a name. Nothing was replaced.')
  if (code === 'FORBIDDEN') return xpT('The archive was refused: it holds links, special files or paths that leave the folder, the path crosses a link, or your access does not allow file changes. Nothing was changed.')
  if (code === 'NOT_FOUND') return xpT('The item or the destination folder no longer exists. Refresh files to see the current state.')
  if (code === 'LIMIT_EXCEEDED') return xpT('This exceeds an archive limit: 10000 items, 512 MiB, expanding more than 250 times, or your disk quota. Nothing was changed.')
  if (code === 'PRECONDITION_FAILED') return xpT('File operations are unavailable on this server. Nothing was changed.')
  return null
}

function fileSvg(pathData: string, size = 16): string {
  return '<svg class="v2-icon" aria-hidden="true" focusable="false" width="' + size + '" height="' + size + '" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="' + pathData + '"></path></svg>'
}

function fileDescriptor(name: string, kind: string): { tile: string; icon: string; lang: string; editable: boolean } {
  const paths: Record<string, string> = {
    folder: 'M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V18a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z',
    home: 'M3 11l9-7 9 7M5 9.5V20h14V9.5M10 20v-6h4v6',
    code: 'M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8zM14 3v5h5M10 12.5l-2 2 2 2M14 12.5l2 2-2 2',
    archive: 'M3 4h18v5H3zM5 9v11h14V9M10 13h4',
    image: 'M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM3 16l5-5 4 4 3-3 6 6M15 9h.01',
    link: 'M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1',
    file: 'M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8zM14 3v5h5',
  }
  if (kind === 'directory') return { tile: 'folder', icon: paths.folder!, lang: 'DIR', editable: false }
  if (kind === 'symlink') return { tile: 'link', icon: paths.link!, lang: 'LINK', editable: false }
  const lower = name.toLowerCase()
  if (/[.](?:zip|tar|tgz|tbz2|tzst|gz|bz2|zst|xz|7z|rar)$/i.test(lower)) return { tile: 'archive', icon: paths.archive!, lang: 'ARCHIVE', editable: false }
  if (/[.](?:png|jpe?g|gif|webp|ico|bmp|avif)$/i.test(lower)) return { tile: 'image', icon: paths.image!, lang: 'IMAGE', editable: false }
  const codeMap: Record<string, string> = {
    '.htaccess': 'APACHE', '.htpasswd': 'CONFIG', '.env': 'ENV', '.gitignore': 'GIT', '.user.ini': 'INI',
    php: 'PHP', ts: 'TS', tsx: 'TSX', js: 'JS', jsx: 'JSX', mjs: 'MJS', cjs: 'CJS',
    css: 'CSS', scss: 'SCSS', html: 'HTML', htm: 'HTML', svg: 'SVG', xml: 'XML',
    json: 'JSON', yaml: 'YAML', yml: 'YAML', sql: 'SQL', sh: 'SHELL', bash: 'SHELL',
    py: 'PYTHON', rb: 'RUBY', go: 'GO', rs: 'RUST', ini: 'INI', conf: 'CONF',
    md: 'MARKDOWN', txt: 'TEXT', log: 'LOG', csv: 'CSV',
  }
  if (Object.hasOwn(codeMap, lower)) return { tile: 'code', icon: paths.code!, lang: codeMap[lower]!, editable: true }
  const dot = lower.lastIndexOf('.')
  const ext = dot > 0 ? lower.slice(dot + 1) : ''
  if (ext && Object.hasOwn(codeMap, ext)) return { tile: 'code', icon: paths.code!, lang: codeMap[ext]!, editable: true }
  return { tile: 'file', icon: paths.file!, lang: 'TEXT', editable: false }
}

type FileContextAction = { label: string; shortcut?: string; icon?: string; danger?: boolean; disabled?: boolean; separatorBefore?: boolean; run?: () => void }

function createFileContextMenu() {
  let menuEl: HTMLUListElement | null = null
  let restoreFocus: HTMLElement | null = null
  const close = (returnFocus = false) => {
    if (!menuEl || menuEl.hidden) return
    menuEl.hidden = true
    menuEl.textContent = ''
    if (returnFocus && restoreFocus?.isConnected) restoreFocus.focus({ preventScroll: true })
    restoreFocus = null
  }
  const ensure = () => {
    if (menuEl && menuEl.isConnected) return menuEl
    menuEl = document.createElement('ul')
    menuEl.className = 'v2-file-menu'
    menuEl.setAttribute('role', 'menu')
    menuEl.setAttribute('data-file-context-menu', 'true')
    menuEl.hidden = true
    document.body.appendChild(menuEl)
    document.addEventListener('pointerdown', event => { if (menuEl && !menuEl.hidden && !menuEl.contains(event.target as Node)) close(false) })
    document.addEventListener('keydown', event => {
      if (!menuEl || menuEl.hidden) return
      if (event.key === 'Escape') { event.preventDefault(); close(true); return }
      const items = [...menuEl.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)')]
      if (!items.length) return
      const index = items.indexOf(document.activeElement as HTMLButtonElement)
      if (event.key === 'ArrowDown') { event.preventDefault(); items[(index + 1) % items.length]!.focus() }
      else if (event.key === 'ArrowUp') { event.preventDefault(); items[(index - 1 + items.length) % items.length]!.focus() }
      else if (event.key === 'Home') { event.preventDefault(); items[0]!.focus() }
      else if (event.key === 'End') { event.preventDefault(); items[items.length - 1]!.focus() }
      else if (event.key === 'Tab') close(false)
    })
    window.addEventListener('resize', () => close(false))
    window.addEventListener('blur', () => close(false))
    return menuEl
  }
  const open = (x: number, y: number, ariaLabel: string, actions: FileContextAction[], anchorEl?: HTMLElement | null) => {
    const list = ensure()
    restoreFocus = anchorEl && anchorEl.isConnected ? anchorEl : (document.activeElement instanceof HTMLElement ? document.activeElement : null)
    list.setAttribute('aria-label', ariaLabel)
    list.textContent = ''
    for (const action of actions) {
      if (action.separatorBefore) {
        const sep = document.createElement('li')
        sep.setAttribute('role', 'separator')
        sep.className = 'v2-file-menu__sep'
        list.appendChild(sep)
      }
      const li = document.createElement('li')
      li.setAttribute('role', 'none')
      const btn = document.createElement('button')
      btn.type = 'button'
      btn.setAttribute('role', 'menuitem')
      btn.className = 'v2-file-menu__item' + (action.danger ? ' v2-file-menu__item--danger' : '')
      btn.disabled = !!action.disabled
      if (action.icon) {
        const ic = document.createElement('span')
        ic.className = 'v2-file-menu__icon'
        ic.setAttribute('aria-hidden', 'true')
        ic.innerHTML = fileSvg(action.icon, 16)
        btn.appendChild(ic)
      }
      const lbl = document.createElement('span')
      lbl.className = 'v2-file-menu__label'
      lbl.textContent = action.label
      btn.appendChild(lbl)
      if (action.shortcut) {
        const kbd = document.createElement('kbd')
        kbd.className = 'v2-file-menu__key'
        kbd.setAttribute('aria-hidden', 'true')
        kbd.textContent = action.shortcut
        btn.appendChild(kbd)
      }
      btn.addEventListener('click', () => { close(false); action.run?.() })
      li.appendChild(btn)
      list.appendChild(li)
    }
    list.hidden = false
    const rect = list.getBoundingClientRect()
    const rtl = document.documentElement.dir === 'rtl'
    const margin = 8
    const clampedY = Math.max(margin, Math.min(y, window.innerHeight - rect.height - margin))
    const rawStart = rtl ? window.innerWidth - x : x
    const clampedStart = Math.max(margin, Math.min(rawStart, window.innerWidth - rect.width - margin))
    list.style.setProperty('--xp-menu-x', Math.round(clampedStart) + 'px')
    list.style.setProperty('--xp-menu-y', Math.round(clampedY) + 'px')
    list.querySelector<HTMLButtonElement>('[role="menuitem"]:not(:disabled)')?.focus({ preventScroll: true })
  }
  return { open, close, contains: (node: Node | null) => !!menuEl && !!node && menuEl.contains(node) }
}

type FileViewEntry = { key: string; name: string; path: string; kind: string; sizeBytes: number; mode?: number; mtime: string }
function createFilePresentation(root: HTMLElement, copy: (text: string, values?: MessageValues) => string, size: (bytes: number) => string, when: (value: string) => string, changed?: () => void) {
  const must = (selector: string, tag?: string): HTMLElement => {
    const found = [...root.querySelectorAll<HTMLElement>(selector)]
    if (found.length !== 1 || found[0]!.closest('[data-file-manager]') !== root || (tag && found[0]!.tagName !== tag)) throw new Error('invalid_file_presentation')
    return found[0]!
  }
  const all = must('[data-file-select-all]', 'INPUT') as HTMLInputElement
  const filter = must('[data-file-filter]', 'INPUT') as HTMLInputElement
  if (root.querySelectorAll('[data-file-manager-table] thead th').length !== 7) throw new Error('invalid_file_headers')
  const count = must('[data-file-selection-count]', 'OUTPUT')
  const clear = must('[data-file-selection-clear]', 'BUTTON') as HTMLButtonElement
  if (all.type !== 'checkbox' || filter.type !== 'search' || clear.type !== 'button') throw new Error('invalid_file_presentation')
  const fields = new Map<string, HTMLElement>(['name', 'path', 'kind', 'size', 'mode', 'modified', 'owner'].map(key => [key, must('[data-file-detail="' + key + '"]', 'SPAN')]))
  const bits = [...root.querySelectorAll<HTMLElement>('[data-file-permission-bit]')]
  if (bits.length !== 9 || new Set(bits.map(bit => bit.dataset.filePermissionBit)).size !== 9 || bits.some(bit => bit.closest('[data-file-manager]') !== root || !/^([0-2])-([0-2])$/.test(bit.dataset.filePermissionBit ?? '') || bit.tagName !== 'SPAN')) throw new Error('invalid_file_permissions_view')
  const noMatches = must('[data-file-filter-empty]'), localStatus = must('[data-file-selection-status]')
  const primary = must('[data-file-detail-primary]', 'BUTTON') as HTMLButtonElement
  const secondary = must('[data-file-detail-secondary]', 'BUTTON') as HTMLButtonElement
  const copyPath = must('[data-file-copy-path]', 'BUTTON') as HTMLButtonElement
  if ([primary, secondary, copyPath].some(button => button.type !== 'button')) throw new Error('invalid_file_detail_action')
  const browse = root.dataset.fileManager === 'browse', username = root.dataset.accountUsername, mode = root.dataset.fileManager
  const editorPanel = browse ? must('[data-file-editor-panel]') : undefined
  const closed = browse ? must('[data-file-editor-closed]') : undefined
  const show = browse ? must('[data-file-editor-show]', 'BUTTON') as HTMLButtonElement : undefined
  const close = browse ? must('[data-file-editor-close]', 'BUTTON') as HTMLButtonElement : undefined
  const uploads = browse ? must('[data-file-uploads]', 'UL') : undefined
  const uploadsEmpty = browse ? must('[data-file-uploads-empty]') : undefined
  const uploadCount = browse ? must('[data-file-upload-count]', 'OUTPUT') : undefined
  const uploadTemplate = browse ? clientTemplate(root, 'file-upload-row') : undefined
  const bulkBar = browse ? root.querySelector<HTMLElement>('[data-file-bulk-bar]') : null
  const gridContainer = browse ? root.querySelector<HTMLElement>('[data-file-grid]') : null
  const cloneUpload = () => {
    const row = cloneClientTemplate(uploadTemplate!, 'li', ['name', 'bytes', 'state', 'progress', 'dismiss'])
    clientTemplateSlot(row, 'name', 'bdi'); clientTemplateSlot(row, 'bytes', 'bdi'); clientTemplateSlot(row, 'state', 'span')
    if (clientTemplateSlot(row, 'dismiss', 'button').getAttribute('type') !== 'button') throw new Error('invalid_file_upload_dismiss')
    const progress = clientTemplateSlot(row, 'progress', 'div')
    if (progress.getAttribute('role') !== 'progressbar' || progress.hasAttribute('aria-valuenow')) throw new Error('invalid_file_upload_progress')
    return row
  }
  if (browse) { if (show!.type !== 'button' || close!.type !== 'button') throw new Error('invalid_file_editor_view'); cloneUpload() }
  const selected = new Set<string>()
  let entries: FileViewEntry[] = [], entriesByKey = new Map<string, FileViewEntry>(), observed = false, locked = true, editorClosed = true, openedPath = '', editorState: WorkspaceState | undefined
  let lastAnchorKey = ''
  const inScope = () => root.isConnected && root.dataset.accountUsername === username && root.dataset.fileManager === mode
  const rows = () => [...root.querySelectorAll<HTMLElement>('[data-file-manager-table] tbody [data-file-key]')].filter(row => row.closest('[data-file-manager]') === root)
  const gridCards = () => gridContainer ? [...gridContainer.querySelectorAll<HTMLElement>('[data-file-grid-key]')].filter(card => card.closest('[data-file-manager]') === root) : []
  const current = () => entries.filter(entry => selected.has(entry.key))
  const rowFor = (entry: FileViewEntry) => rows().find(row => row.dataset.fileKey === entry.key)
  const fullPath = (entry: FileViewEntry) => root.dataset.accountHome?.startsWith('/') ? root.dataset.accountHome.replace(/\/+$/, '') + '/' + entry.path : entry.path
  const forward = (secondaryAction = false) => {
    if (locked || !inScope()) return
    const chosen = current(); if (chosen.length !== 1) return
    const action = browse ? (secondaryAction ? 'chmod' : chosen[0]!.kind === 'directory' ? 'directory' : 'open') : (secondaryAction ? 'purge' : 'restore')
    const button = [...(rowFor(chosen[0]!)?.querySelectorAll<HTMLButtonElement>('[data-file-workspace-action]') ?? [])].find(btn => btn.dataset.fileWorkspaceAction === action)
    if (button && !button.disabled) button.click()
  }
  const applyFilter = () => {
    const term = filter.value.trim().toLowerCase()
    const visibleKeys = new Set<string>()
    for (const row of rows()) {
      const key = row.dataset.fileKey ?? ''
      const entry = entriesByKey.get(key)
      const hidden = !!entry && !!term && !(entry.name + ' ' + entry.path).toLowerCase().includes(term)
      row.hidden = hidden
      if (!hidden && entry) visibleKeys.add(key)
    }
    for (const card of gridCards()) {
      const key = card.dataset.fileGridKey ?? ''
      card.hidden = !visibleKeys.has(key)
    }
  }
  const paint = () => {
    if (!inScope()) {
      selected.clear(); entries = []; entriesByKey.clear(); observed = false
      rows().forEach(row => { row.hidden = true })
      gridCards().forEach(card => { card.hidden = true })
      uploads?.replaceChildren(); if (uploadCount) uploadCount.textContent = '0'; if (uploadsEmpty) uploadsEmpty.hidden = false
    }
    const chosen = current(), single = chosen.length === 1 ? chosen[0] : undefined, missing = copy('Unavailable')
    count.textContent = String(chosen.length)
    for (const row of rows()) {
      const key = row.dataset.fileKey ?? ''
      const checkbox = row.querySelector<HTMLInputElement>('[data-xp-slot="select"]')
      const checked = selected.has(key)
      if (checkbox) { checkbox.checked = checked; checkbox.disabled = locked || !observed || !inScope() }
      row.toggleAttribute('data-file-selected', checked)
    }
    for (const card of gridCards()) {
      const key = card.dataset.fileGridKey ?? ''
      const checkbox = card.querySelector<HTMLInputElement>('[data-xp-slot="select"]')
      const checked = selected.has(key)
      if (checkbox) { checkbox.checked = checked; checkbox.disabled = locked || !observed || !inScope() }
      card.toggleAttribute('data-file-selected', checked)
    }
    const visible = rows().filter(row => !row.hidden), selectedVisible = visible.filter(row => selected.has(row.dataset.fileKey ?? '')).length
    all.checked = visible.length > 0 && selectedVisible === visible.length
    all.indeterminate = selectedVisible > 0 && selectedVisible < visible.length
    all.disabled = locked || !observed || !visible.length || !inScope()
    clear.disabled = locked || !selected.size
    filter.disabled = locked || !observed || !inScope()
    if (bulkBar) bulkBar.hidden = locked || !observed || !selected.size || !inScope()
    const names = chosen.length > 1 ? chosen.slice(0, 3).map(entry => entry.name).join(', ') + (chosen.length > 3 ? '…' : '') : single?.name ?? copy('No file selected')
    const values = {
      name: names, path: single ? fullPath(single) : missing,
      kind: single ? (single.kind === 'directory' ? copy(msgctxt('file-workspace-client', 'Folder')) : single.kind === 'symlink' ? copy('Symbolic link') : browse ? copy(msgctxt('file-workspace-client', 'File')) : copy('Trashed item')) : missing,
      size: single ? size(single.sizeBytes) : missing,
      mode: !single ? missing : single.mode === undefined ? copy('Not recorded') : single.mode.toString(8).padStart(4, '0'),
      modified: single ? when(single.mtime) : missing, owner: missing,
    }
    for (const [key, node] of fields) node.textContent = values[key as keyof typeof values]
    for (const bit of bits) {
      const [who, which] = (bit.dataset.filePermissionBit ?? '').split('-').map(Number)
      bit.textContent = single?.mode === undefined ? missing : copy((single.mode & (1 << ((2 - who!) * 3 + (2 - which!)))) !== 0 ? 'Yes' : 'No')
    }
    const action = browse ? (single?.kind === 'directory' ? 'directory' : 'open') : 'restore'
    const singleRowBtns = [...(single ? rowFor(single)?.querySelectorAll<HTMLButtonElement>('[data-file-workspace-action]') ?? [] : [])]
    const available = singleRowBtns.find(btn => btn.dataset.fileWorkspaceAction === action)
    const second = singleRowBtns.find(btn => btn.dataset.fileWorkspaceAction === (browse ? 'chmod' : 'purge'))
    primary.textContent = copy(browse ? (single?.kind === 'directory' ? msgctxt('file-workspace-client', 'Open') : msgctxt('file-workspace-client', 'Edit')) : 'Restore')
    secondary.textContent = copy(browse ? 'Permissions' : 'Delete for good…')
    primary.disabled = locked || !available || available.disabled
    secondary.disabled = locked || !second || second.disabled
    copyPath.disabled = locked || !single || typeof navigator.clipboard?.writeText !== 'function'
    noMatches.hidden = !observed || !entries.length || visible.length !== 0
    changed?.()
  }
  const editor = () => {
    if (!browse || !editorState) return
    if (!inScope()) { editorPanel!.hidden = true; closed!.hidden = false; show!.disabled = true; close!.disabled = true; return }
    if (editorState.opened?.path !== openedPath) { openedPath = editorState.opened?.path ?? ''; editorClosed = !openedPath }
    editorPanel!.hidden = !openedPath || editorClosed
    closed!.hidden = !!openedPath && !editorClosed
    show!.disabled = locked || !openedPath
    close!.disabled = locked || !openedPath
  }
  all.addEventListener('change', () => {
    if (locked || !inScope()) return
    for (const row of rows().filter(row => !row.hidden)) {
      const key = row.dataset.fileKey!
      if (all.checked) selected.add(key)
      else selected.delete(key)
    }
    paint()
  })
  clear.addEventListener('click', () => { selected.clear(); lastAnchorKey = ''; paint() })
  filter.addEventListener('input', () => { if (locked || !inScope()) return; selected.clear(); lastAnchorKey = ''; applyFilter(); paint() })
  primary.addEventListener('click', () => forward())
  secondary.addEventListener('click', () => forward(true))
  copyPath.addEventListener('click', () => {
    const chosen = current()
    if (locked || !inScope() || chosen.length !== 1 || typeof navigator.clipboard?.writeText !== 'function') return
    void navigator.clipboard.writeText(fullPath(chosen[0]!)).then(() => {
      if (inScope()) { localStatus.hidden = false; localStatus.textContent = copy('Path copied.') }
    }).catch(() => {
      if (inScope()) { localStatus.hidden = false; localStatus.textContent = copy('Path could not be copied.') }
    })
  })
  show?.addEventListener('click', () => { if (!locked && inScope() && openedPath) { editorClosed = false; editor(); root.querySelector<HTMLTextAreaElement>('#jailed-code-editor')?.focus() } })
  close?.addEventListener('click', () => { if (!locked) { editorClosed = true; editor(); show?.focus() } })

  const selectSingle = (key: string) => { selected.clear(); selected.add(key); lastAnchorKey = key; paint() }
  const toggleSelect = (key: string) => { if (selected.has(key)) selected.delete(key); else selected.add(key); lastAnchorKey = key; paint() }
  const rangeSelect = (targetKey: string) => {
    const visibleKeys = rows().filter(row => !row.hidden).map(row => row.dataset.fileKey ?? '').filter(Boolean)
    const start = visibleKeys.indexOf(lastAnchorKey), end = visibleKeys.indexOf(targetKey)
    if (start < 0 || end < 0) { selectSingle(targetKey); return }
    const [lo, hi] = start <= end ? [start, end] : [end, start]
    for (let i = lo; i <= hi; i++) selected.add(visibleKeys[i]!)
    paint()
  }
  const selectAllVisible = () => {
    if (locked || !inScope()) return
    for (const row of rows().filter(row => !row.hidden)) { const key = row.dataset.fileKey; if (key) selected.add(key) }
    paint()
  }
  return {
    reset: (records: FileViewEntry[], known: boolean, keepSelection = false) => {
      entries = records; entriesByKey = new Map(records.map(entry => [entry.key, entry])); observed = known
      if (!keepSelection) { selected.clear(); lastAnchorKey = ''; filter.value = '' }
      else { for (const k of [...selected]) { if (!entriesByKey.has(k)) selected.delete(k) } }
      localStatus.hidden = true
      for (const row of rows()) {
        const input = row.querySelector<HTMLInputElement>('[data-xp-slot="select"]')
        input?.addEventListener('change', event => {
          event.stopPropagation(); const key = row.dataset.fileKey
          if (!key || locked || !inScope()) { paint(); return }
          if (input.checked) { selected.add(key); lastAnchorKey = key } else selected.delete(key)
          paint()
        })
      }
      applyFilter(); paint()
    },
    sync: (value: boolean, state?: WorkspaceState) => { locked = value; if (state) editorState = state; paint(); editor() },
    selection: () => current().map(entry => ({ path: entry.path, kind: entry.kind, name: entry.name })),
    selectedKeys: () => new Set(selected),
    selectSingle, toggleSelect, rangeSelect, selectAllVisible,
    clearSelection: () => { selected.clear(); lastAnchorKey = ''; paint() },
    openEditor: () => {
      if (!inScope() || !openedPath) return
      editorClosed = false
      editor()
      const reduce = typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches
      editorPanel?.scrollIntoView?.({ behavior: reduce ? 'auto' : 'smooth', block: 'nearest' })
      root.querySelector<HTMLTextAreaElement>('#jailed-code-editor')?.focus()
    },
    upload: (name: string, bytes: number) => {
      const row = cloneUpload()
      clientTemplateSlot(row, 'name').textContent = name; clientTemplateSlot(row, 'bytes').textContent = size(bytes)
      const dismiss = clientTemplateSlot(row, 'dismiss', 'button') as HTMLButtonElement
      dismiss.setAttribute('aria-label', copy('Close')); dismiss.textContent = '×'
      dismiss.addEventListener('click', () => { if (dismiss.disabled || !inScope()) return; row.remove(); uploadCount!.textContent = String(uploads!.children.length); uploadsEmpty!.hidden = uploads!.children.length > 0 })
      uploads!.append(row); uploadCount!.textContent = String(uploads!.children.length); uploadsEmpty!.hidden = true
      return row
    },
    uploadState: (row: HTMLElement, state: string, pending = false) => {
      if (!inScope() || !uploads?.contains(row)) return
      clientTemplateSlot(row, 'state', 'span').textContent = copy(state)
      const progress = clientTemplateSlot(row, 'progress', 'div')
      progress.hidden = !pending; progress.setAttribute('aria-label', copy('Uploads')); progress.setAttribute('aria-valuetext', copy(state))
      const dismiss = clientTemplateSlot(row, 'dismiss', 'button') as HTMLButtonElement
      const blocked = pending || state === 'Upload outcome uncertain'
      if (blocked) dismiss.setAttribute('data-capability-unavailable', 'true'); else dismiss.removeAttribute('data-capability-unavailable')
      dismiss.disabled = blocked
    },
  }
}

function fileWorkspaceTemplates(root: HTMLElement, trash: boolean) {
  const row = clientTemplate(root, trash ? 'trash-row' : 'file-row')
  const action = clientTemplate(root, trash ? 'trash-action' : 'file-action')
  const empty = trash ? undefined : clientTemplate(root, 'file-empty-row')
  const purge = trash ? clientTemplate(root, 'trash-purge-action') : undefined
  const cloneRow = () => {
    const element = cloneClientTemplate(row, 'tr', ['select', 'name', 'kind', 'size', 'mode', 'modified', 'owner', 'actions'])
    if (element.children.length !== 7 || clientTemplateSlot(element, 'select', 'input').getAttribute('type') !== 'checkbox') throw new Error('invalid_file_row_template')
    for (const name of ['name', 'size', 'mode']) clientTemplateSlot(element, name, 'bdi')
    clientTemplateSlot(element, 'owner', 'span'); clientTemplateSlot(element, 'kind', 'span')
    clientTemplateSlot(element, 'modified', 'time'); clientTemplateSlot(element, 'actions', 'td')
    for (const [name, index] of [['select', 0], ['name', 1], ['kind', 1], ['size', 2], ['modified', 3], ['mode', 4], ['owner', 5], ['actions', 6]] as const) {
      if (clientTemplateSlot(element, name).closest('td') !== element.children[index]) throw new Error('invalid_file_column_template')
    }
    if (element.querySelector('[data-xp-slot="path"]')) clientTemplateSlot(element, 'path', 'bdi')
    return element
  }
  const cloneAction = (purging = false) => {
    const element = cloneClientTemplate(purging ? purge! : action, 'button', ['label']) as HTMLButtonElement
    if (element.getAttribute('type') !== 'button') throw new Error('invalid_file_action_template')
    return element
  }
  const cloneEmpty = () => {
    const element = cloneClientTemplate(empty!, 'tr', ['message'])
    if (clientTemplateSlot(element, 'message', 'td').getAttribute('colspan') !== '7') throw new Error('invalid_file_empty_template')
    return element
  }
  const optTemplate = (name: string): HTMLTemplateElement | null => {
    try { return clientTemplate(root, name) } catch { return null }
  }
  const gridTpl = trash ? null : optTemplate('file-grid-item')
  const treeTpl = trash ? null : optTemplate('file-tree-item')
  const crumbTpl = trash ? null : optTemplate('file-crumb-item')
  cloneRow(); cloneAction(); if (trash) cloneAction(true); else cloneEmpty()
  return {
    cloneRow, cloneAction, cloneEmpty,
    cloneGrid: gridTpl ? () => cloneClientTemplate(gridTpl, 'article', ['select', 'menu', 'name', 'kind', 'size', 'mode', 'modified']) : null,
    cloneTree: treeTpl ? () => cloneClientTemplate(treeTpl, 'li', ['trigger', 'label', 'children']) : null,
    cloneCrumb: crumbTpl ? () => cloneClientTemplate(crumbTpl, 'li', ['trigger', 'label']) : null,
  }
}

function setupCodeEditorIde(root: HTMLElement, editor: HTMLTextAreaElement, saveFn: () => void, copy: (text: string, values?: MessageValues) => string, askDialog?: WorkspaceConfirm) {
  const gutter = root.querySelector<HTMLElement>('[data-editor-gutter]')
  const langEl = root.querySelector<HTMLElement>('[data-editor-lang]')
  const dirtyEl = root.querySelector<HTMLElement>('[data-editor-dirty]')
  const cursorEl = root.querySelector<HTMLElement>('[data-editor-cursor]')
  const bytesEl = root.querySelector<HTMLElement>('[data-editor-bytes]')
  const bytesBar = root.querySelector<HTMLProgressElement>('[data-editor-bytes-bar]')
  const wrapBtn = root.querySelector<HTMLButtonElement>('[data-editor-wrap]')
  const fullBtn = root.querySelector<HTMLButtonElement>('[data-editor-fullscreen]')
  const findToggle = root.querySelector<HTMLButtonElement>('[data-editor-find-toggle]')
  const findBar = root.querySelector<HTMLElement>('[data-editor-find-bar]')
  const findQuery = root.querySelector<HTMLInputElement>('[data-editor-find-query]')
  const findCount = root.querySelector<HTMLElement>('[data-editor-find-count]')
  const findPrev = root.querySelector<HTMLButtonElement>('[data-editor-find-prev]')
  const findNext = root.querySelector<HTMLButtonElement>('[data-editor-find-next]')
  const findClose = root.querySelector<HTMLButtonElement>('[data-editor-find-close]')
  const replaceInput = root.querySelector<HTMLInputElement>('[data-editor-replace-value]')
  const replaceOne = root.querySelector<HTMLButtonElement>('[data-editor-replace-one]')
  const replaceAll = root.querySelector<HTMLButtonElement>('[data-editor-replace-all]')
  const editorCard = root.querySelector<HTMLElement>('[data-in-browser-editor]')
  let lastLineCount = 0, matches: { start: number; end: number }[] = [], activeMatch = -1, lastOpenedPath = ''

  const updateGutterAndMetrics = () => {
    const val = editor.value || ''
    const lines = val.split('\n').length
    if (gutter && lines !== lastLineCount) {
      lastLineCount = lines
      const nums: string[] = []
      for (let i = 1; i <= lines; i++) nums.push(String(i))
      gutter.textContent = nums.join('\n')
    }
    if (gutter) gutter.scrollTop = editor.scrollTop
    const pos = editor.selectionStart ?? 0
    const before = val.slice(0, pos)
    const rowNum = before.split('\n').length
    const colNum = before.length - before.lastIndexOf('\n')
    if (cursorEl) cursorEl.textContent = 'Ln ' + rowNum + ', Col ' + colNum + ' · ' + lines + 'L'
    const utf8Bytes = new TextEncoder().encode(val).length
    if (bytesEl) bytesEl.textContent = formatClientBytes(utf8Bytes) + ' / 1.00 MiB'
    if (bytesBar) bytesBar.value = Math.min(WORKSPACE_EDIT_BYTES, utf8Bytes)
  }

  const refreshFind = (jump = false) => {
    const q = findQuery?.value ?? ''
    matches = []
    if (q) {
      const re = new RegExp(q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'gi')
      for (let m = re.exec(editor.value); m; m = re.exec(editor.value)) {
        matches.push({ start: m.index, end: m.index + m[0].length }); if (!m[0].length) re.lastIndex++
      }
    }
    if (!matches.length) {
      activeMatch = -1
      if (findCount) findCount.textContent = '0 / 0'
      return
    }
    if (activeMatch < 0 || activeMatch >= matches.length) activeMatch = 0
    if (findCount) findCount.textContent = (activeMatch + 1) + ' / ' + matches.length
    if (jump && editor.isConnected) {
      const hit = matches[activeMatch]!
      editor.focus({ preventScroll: true })
      editor.setSelectionRange(hit.start, hit.end)
      const ratio = editor.value.slice(0, hit.start).split('\n').length / Math.max(1, editor.value.split('\n').length)
      editor.scrollTop = Math.max(0, Math.round(editor.scrollHeight * ratio - editor.clientHeight / 3))
      updateGutterAndMetrics()
    }
  }

  const openFind = () => {
    if (!findBar) return
    findBar.hidden = false
    const sel = editor.value.slice(editor.selectionStart ?? 0, editor.selectionEnd ?? 0)
    if (sel && !sel.includes('\n') && findQuery && !findQuery.value) findQuery.value = sel
    refreshFind(false)
    findQuery?.focus()
    findQuery?.select()
  }

  const dispatchDraft = (nextValue: string, selStart: number, selEnd: number) => {
    editor.value = nextValue
    editor.setSelectionRange(selStart, selEnd)
    editor.dispatchEvent(new Event('input', { bubbles: true }))
    updateGutterAndMetrics()
  }

  editor.addEventListener('scroll', () => { if (gutter) gutter.scrollTop = editor.scrollTop })
  editor.addEventListener('input', () => { updateGutterAndMetrics(); if (findBar && !findBar.hidden) refreshFind(false) })
  editor.addEventListener('click', updateGutterAndMetrics)
  editor.addEventListener('keyup', updateGutterAndMetrics)
  editor.addEventListener('keydown', event => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's') { event.preventDefault(); saveFn(); return }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') { event.preventDefault(); openFind(); return }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'g') {
      event.preventDefault()
      if (!askDialog) return
      const curLine = editor.value.slice(0, editor.selectionStart ?? 0).split('\n').length
      void askDialog({ title: copy('Go to line'), input: true, label: copy('Line number'), value: String(curLine), confirm: copy('Go') }).then(raw => {
        if (typeof raw !== 'string') return
        const n = Number.parseInt(raw.trim(), 10)
        if (!Number.isFinite(n) || n < 1) return
        const lines = editor.value.split('\n')
        const targetLine = Math.min(n, lines.length)
        let offset = 0
        for (let i = 0; i < targetLine - 1; i++) offset += lines[i]!.length + 1
        editor.focus({ preventScroll: true })
        editor.setSelectionRange(offset, offset + (lines[targetLine - 1]?.length ?? 0))
        const ratio = targetLine / Math.max(1, lines.length)
        editor.scrollTop = Math.max(0, Math.round(editor.scrollHeight * ratio - editor.clientHeight / 3))
        updateGutterAndMetrics()
      })
      return
    }
    if (editor.readOnly) return
    if (event.key === 'Enter' && !event.shiftKey && !event.ctrlKey && !event.metaKey) {
      const start = editor.selectionStart ?? 0, end = editor.selectionEnd ?? start, val = editor.value
      const lineStart = val.lastIndexOf('\n', start - 1) + 1
      const indentMatch = /^[ \t]+/.exec(val.slice(lineStart, start))
      if (indentMatch) {
        event.preventDefault()
        const insert = '\n' + indentMatch[0]
        dispatchDraft(val.slice(0, start) + insert + val.slice(end), start + insert.length, start + insert.length)
      }
      return
    }
    if ((event.ctrlKey || event.metaKey) && (event.key === ']' || event.key === '[')) {
      event.preventDefault()
      const val = editor.value, start = editor.selectionStart ?? 0, end = editor.selectionEnd ?? start
      const lineStart = val.lastIndexOf('\n', start - 1) + 1
      const lineEndIdx = val.indexOf('\n', end)
      const lineEnd = lineEndIdx === -1 ? val.length : lineEndIdx
      const block = val.slice(lineStart, lineEnd)
      const outdent = event.key === '['
      const nextBlock = block.split('\n').map(line => outdent ? line.replace(/^ {1,2}/, '') : '  ' + line).join('\n')
      const delta = nextBlock.length - block.length
      dispatchDraft(val.slice(0, lineStart) + nextBlock + val.slice(lineEnd), Math.max(lineStart, start + (outdent ? -Math.min(2, start - lineStart) : 2)), Math.max(lineStart, end + delta))
    }
  })

  wrapBtn?.addEventListener('click', () => {
    const next = editor.dataset.wrap !== 'true'
    editor.dataset.wrap = next ? 'true' : 'false'
    wrapBtn.setAttribute('aria-pressed', String(next))
  })
  fullBtn?.addEventListener('click', () => {
    if (!editorCard) return
    const next = !editorCard.classList.contains('v2-file-editor--fullscreen')
    editorCard.classList.toggle('v2-file-editor--fullscreen', next)
    fullBtn.setAttribute('aria-pressed', String(next))
    fullBtn.setAttribute('aria-label', next ? copy('Exit fullscreen editor') : copy('Expand editor'))
    editor.focus()
  })
  document.addEventListener('keydown', event => {
    if (event.key === 'Escape' && editorCard?.classList.contains('v2-file-editor--fullscreen')) {
      editorCard.classList.remove('v2-file-editor--fullscreen')
      fullBtn?.setAttribute('aria-pressed', 'false'); fullBtn?.setAttribute('aria-label', copy('Expand editor'))
    }
  })
  findToggle?.addEventListener('click', () => {
    if (!findBar) return
    if (findBar.hidden) openFind(); else { findBar.hidden = true; editor.focus() }
  })
  findClose?.addEventListener('click', () => { if (findBar) { findBar.hidden = true; editor.focus() } })
  findQuery?.addEventListener('input', () => { activeMatch = 0; refreshFind(false) })
  findQuery?.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); if (matches.length) { activeMatch = (activeMatch + (event.shiftKey ? -1 + matches.length : 1)) % matches.length; refreshFind(true) } } })
  findPrev?.addEventListener('click', () => { if (matches.length) { activeMatch = (activeMatch - 1 + matches.length) % matches.length; refreshFind(true) } })
  findNext?.addEventListener('click', () => { if (matches.length) { activeMatch = (activeMatch + 1) % matches.length; refreshFind(true) } })
  replaceOne?.addEventListener('click', () => {
    if (editor.readOnly || !findQuery?.value) return
    refreshFind(false); if (!matches.length || activeMatch < 0) return
    const rep = replaceInput?.value ?? '', hit = matches[activeMatch]!
    dispatchDraft(editor.value.slice(0, hit.start) + rep + editor.value.slice(hit.end), hit.start, hit.start + rep.length)
    refreshFind(false)
  })
  replaceAll?.addEventListener('click', () => {
    if (editor.readOnly || !findQuery?.value) return
    const q = findQuery.value, rep = replaceInput?.value ?? '', hay = editor.value
    const re = new RegExp(q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'gi')
    if (!re.test(hay)) return
    re.lastIndex = 0
    const out = hay.replace(re, () => rep)
    dispatchDraft(out, 0, 0)
    refreshFind(false)
  })

  return {
    syncState: (state: WorkspaceState) => {
      if (langEl) langEl.textContent = state.opened ? fileDescriptor(state.opened.path.split('/').at(-1) ?? '', 'file').lang : 'TEXT'
      if (dirtyEl) dirtyEl.hidden = !state.dirty
      const nextPath = state.opened?.path ?? ''
      if (nextPath !== lastOpenedPath) { lastOpenedPath = nextPath; activeMatch = 0 }
      updateGutterAndMetrics(); if (findBar && !findBar.hidden) refreshFind(false); else { matches = []; activeMatch = -1 }
    },
  }
}

function bindFileWorkspace(askDialog?: WorkspaceConfirm): void {
  document.querySelectorAll<HTMLElement>('[data-file-manager="browse"]').forEach(root => {
    if (root.dataset.fileWorkspaceBound === 'true') return
    root.dataset.fileWorkspaceBound = 'true'
    const copy = (message: string, values?: MessageValues) => xpT(message, values)
    const denied = '[data-wiring="soon"],[data-wiring="unavailable"],[data-readonly="true"],[data-read-only="true"],[data-capability-unavailable],[aria-disabled="true"],fieldset:disabled'
    const charset = root.querySelector<HTMLSelectElement>('[data-editor-charset]'), fallback = root.querySelector<HTMLInputElement>('[data-editor-fallback]')
    const username = root.dataset.accountUsername ?? '', editor = root.querySelector<HTMLTextAreaElement>('#jailed-code-editor'), tbody = root.querySelector<HTMLTableSectionElement>('[data-file-manager-table] tbody'), status = root.querySelector<HTMLElement>('[data-file-status]')
    const transport = (window as Window & { xpanelSessionRequest?: (method: string, path: string, body: unknown) => Promise<unknown> }).xpanelSessionRequest
    if (!editor || !tbody || !status) return
    const current = root.querySelector<HTMLElement>('[data-file-current-path]'), selectedPathEl = root.querySelector<HTMLElement>('[data-file-selected-path]')
    const eligible = () => root.isConnected && root.dataset.fileManager === 'browse' && !root.closest(denied) && root.dataset.accountUsername === username && /^[a-z][a-z0-9]{0,15}$/.test(username)
    const disableAll = () => root.querySelectorAll<HTMLButtonElement | HTMLInputElement | HTMLTextAreaElement>('button,input,textarea').forEach(node => { node.disabled = true })
    if (!eligible() || typeof transport !== 'function') { disableAll(); status.hidden = false; status.dataset.state = 'unavailable'; status.textContent = copy('File operations are unavailable.'); return }
    let templates: ReturnType<typeof fileWorkspaceTemplates>, presentation: ReturnType<typeof createFilePresentation>
    try { templates = fileWorkspaceTemplates(root, false) } catch { disableAll(); status.hidden = false; status.dataset.state = 'unavailable'; status.textContent = copy('File operations are unavailable.'); return }
    const send: WorkspaceSend = body => {
      if (!eligible()) return Promise.reject(Object.assign(new Error('workspace_context_changed'), { stateChanged: false }))
      return transport('POST', '/api/accounts/' + encodeURIComponent(username) + '/files', body)
    }
    let renderedEntries: WorkspaceEntry[] | null = null, renderedRead = false
    const size = (bytes: number) => formatClientBytes(bytes)
    const when = (value: string) => formatDisplayDateTime(value)
    const relocators = document.querySelectorAll('[data-file-manager="browse"]').length === 1 ? [...document.querySelectorAll<HTMLButtonElement>('[data-file-selection-action]')].filter(button => button.type === 'button' && ['copy', 'move', 'compress', 'extract'].includes(button.dataset.fileSelectionAction ?? '')) : []
    const archiveFile = /[.](?:zip|tar|tgz|tbz2|tzst|gz|bz2|zst)$/i
    let latest: WorkspaceState | undefined

    const sortState: { key: 'name' | 'size' | 'modified' | 'mode' | null; dir: 'asc' | 'desc' } = { key: null, dir: 'asc' }
    let viewMode: 'list' | 'grid' = 'list'
    const historyBack: string[] = []
    let activeDirTracker = ''
    let clipboard: { op: 'copy' | 'move'; items: { path: string; name: string; kind: string }[] } | null = null
    let draggedPaths: string[] = []
    let renamingPath: string | null = null
    const treeChildren = new Map<string, WorkspaceEntry[]>()
    const treeExpanded = new Set<string>([''])
    const contextMenu = createFileContextMenu()

    const gridContainer = root.querySelector<HTMLElement>('[data-file-grid]')
    const tableWrap = root.querySelector<HTMLElement>('[data-file-table-wrap]')
    const crumbsList = root.querySelector<HTMLElement>('[data-file-crumbs]')
    const treeList = root.querySelector<HTMLElement>('[data-file-tree-list]')
    const canvasSummary = root.querySelector<HTMLElement>('[data-file-canvas-summary]')
    const explorerCanvas = root.querySelector<HTMLElement>('[data-file-canvas]')
    const clipboardBar = root.querySelector<HTMLElement>('[data-file-clipboard-bar]')
    const clipboardText = root.querySelector<HTMLElement>('[data-file-clipboard-text]')
    const backBtn = root.querySelector<HTMLButtonElement>('[data-action="nav-back"]')
    const viewButtons = [...root.querySelectorAll<HTMLButtonElement>('[data-file-view-mode]')]
    const sortButtons = [...root.querySelectorAll<HTMLButtonElement>('[data-file-sort]')]
    const quickButtons = [...root.querySelectorAll<HTMLButtonElement>('[data-file-quick-action]')]
    const treeDisclosure = root.querySelector<HTMLElement>('[data-file-tree-disclosure]')
    const treeToggle = root.querySelector<HTMLButtonElement>('[data-file-tree-toggle]')
    treeToggle?.addEventListener('click', () => {
      if (!treeDisclosure) return
      const next = treeDisclosure.getAttribute('data-mobile-open') !== 'true'
      treeDisclosure.setAttribute('data-mobile-open', String(next))
      treeToggle.setAttribute('aria-expanded', String(next))
    })
    const hasEnhancedExplorer = !!gridContainer

    const syncRelocators = () => {
      const chosen = latest ? presentation.selection() : [], one = chosen.length === 1 ? chosen[0]! : null
      for (const button of relocators) {
        const action = button.dataset.fileSelectionAction
        button.disabled = !latest || !!button.closest(denied) || button.hasAttribute('data-capability-unavailable') || latest.busy || latest.loading || latest.uncertain || !eligible() || (action === 'compress' ? !chosen.length || chosen.some(item => item.kind === 'symlink') : !one || one.kind === 'symlink' || (action === 'extract' && (one.kind !== 'file' || !archiveFile.test(one.path))))
      }
      for (const button of quickButtons) {
        const action = button.dataset.fileQuickAction
        const canMutate = !!latest && !latest.busy && !latest.loading && !latest.uncertain && eligible()
        const nonLinks = chosen.filter(item => item.kind !== 'symlink')
        button.disabled = !canMutate || (action === 'rename' ? nonLinks.length !== 1 : nonLinks.length === 0)
      }
      if (clipboardBar) {
        clipboardBar.hidden = !clipboard || !clipboard.items.length
        if (clipboardText && clipboard) {
          clipboardText.textContent = clipboard.op === 'move'
            ? copy('{count} item(s) ready to move', { count: String(clipboard.items.length) })
            : copy('{count} item(s) copied', { count: String(clipboard.items.length) })
        }
      }
      for (const btn of viewButtons) {
        btn.setAttribute('aria-pressed', String(btn.dataset.fileViewMode === viewMode))
        btn.disabled = !latest || latest.busy || !eligible()
      }
      if (backBtn) backBtn.disabled = !latest || latest.busy || !eligible() || !historyBack.length
      for (const btn of sortButtons) {
        btn.dataset.sortDir = btn.dataset.fileSort === sortState.key ? sortState.dir : ''
      }
    }

    try { presentation = createFilePresentation(root, copy, size, when, syncRelocators) }
    catch { disableAll(); status.hidden = false; status.dataset.state = 'unavailable'; status.textContent = copy('File operations are unavailable.'); return }

    const sortEntries = (list: WorkspaceEntry[]) => {
      if (!sortState.key) return list
      return [...list].sort((a, b) => {
        const aDir = a.kind === 'directory' ? 0 : 1, bDir = b.kind === 'directory' ? 0 : 1
        if (aDir !== bDir) return aDir - bDir
        let diff = 0
        if (sortState.key === 'size') diff = a.sizeBytes - b.sizeBytes
        else if (sortState.key === 'modified') diff = a.mtime < b.mtime ? -1 : a.mtime > b.mtime ? 1 : 0
        else if (sortState.key === 'mode') diff = a.mode - b.mode
        else diff = a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' })
        if (diff === 0) diff = a.name.localeCompare(b.name)
        return sortState.dir === 'asc' ? diff : -diff
      })
    }

    const homePrefix = () => (root.dataset.accountHome ?? '').replace(/\/+$/, '')
    const fullEntryPath = (path: string) => { const h = homePrefix(); return h.startsWith('/') ? (path ? h + '/' + path : h) : (path || '.') }
    const copyEntryPath = (path: string) => {
      if (typeof navigator.clipboard?.writeText !== 'function') return
      void navigator.clipboard.writeText(fullEntryPath(path)).then(() => {
        if (eligible()) { status.hidden = false; status.dataset.state = 'read'; status.setAttribute('role', 'status'); status.textContent = copy('Path copied.') }
      }).catch(() => undefined)
    }

    const actionButton = (parent: HTMLElement, label: string, kind: string, path: string, action: () => void) => {
      const button = templates.cloneAction()
      button.dataset.fileWorkspaceAction = kind; button.dataset.path = path
      clientTemplateSlot(button, 'label').textContent = label
      button.addEventListener('click', event => { event.stopPropagation(); if (button.disabled || !eligible()) return; action() })
      parent.appendChild(button)
      return button
    }

    const enqueueUploads = (files: File[], targetDir: string) => {
      const queue = [...files]
      if (!queue.length || !eligible() || controller.state.busy || controller.state.uncertain) return
      const next = () => {
        const file = queue.shift()
        if (!file) return
        enqueueUploadWithNext(file, targetDir, next)
      }
      next()
    }

    const setClipboard = (next: { op: 'copy' | 'move'; items: { path: string; name: string; kind: string }[] } | null, refresh = false) => {
      clipboard = next
      syncRelocators()
      paint(controller.state.entries, controller.state.hasListed, refresh)
    }

    const navigateTo = async (targetDir: string, recordHistory = true) => {
      const prev = controller.state.directory
      const ok = await controller.navigate(targetDir)
      if (ok) {
        if (recordHistory && prev !== targetDir) historyBack.push(prev)
        activeDirTracker = controller.state.directory
        treeExpanded.add('')
        let acc = ''
        for (const seg of activeDirTracker.split('/').filter(Boolean)) { acc = acc ? acc + '/' + seg : seg; treeExpanded.add(acc) }
        syncRelocators()
      }
      return ok
    }

    const performChmod = (entry: WorkspaceEntry) => {
      void (async () => {
        if (controller.state.busy || controller.state.uncertain || !eligible()) return
        const ceiling = entry.kind === 'directory' ? 0o750 : 0o640
        const suggestion = entry.mode.toString(8).padStart(4, '0')
        const raw = await askDialog?.({ title: copy('Change permissions'), body: copy('Maximum 0640 for files and 0750 for folders; world-writable modes are refused.'), code: entry.path, input: true, label: copy('Permissions (octal)'), value: suggestion, preserveWhitespace: true, confirm: copy('Apply permissions') })
        if (typeof raw !== 'string') return
        let mode: number
        try { mode = workspaceMode(raw, ceiling) } catch { status.hidden = false; status.dataset.state = 'failed'; status.setAttribute('role', 'alert'); status.textContent = copy('Use an octal mode within the allowed ceiling (0640 file / 0750 folder); no change was made.'); return }
        const parent = entry.path.split('/').slice(0, -1).join('/')
        await controller.perform(async () => ({ op: 'chmod', path: entry.path, mode }), async (request, _body, ack) => {
          const changed = workspaceEntry(ack, entry.path); if (changed.mode !== mode) throw new Error('invalid_chmod_ack')
          const rows = workspaceListing(await request({ op: 'list', path: parent }), parent)
          const observed = rows.find(row => row.path === entry.path)
          if (!observed || observed.mode !== mode) throw new Error('chmod_not_observed')
        }, async request => { workspaceListing(await request({ op: 'list', path: parent }), parent) })
      })()
    }

    const performDownload = (entry: WorkspaceEntry) => {
      void controller.readAction(async request => {
        const bytes = workspaceBinary(await request({ op: 'get-bytes', path: entry.path }), entry.path)
        const url = URL.createObjectURL(new Blob([Uint8Array.from(bytes)]))
        try { const link = document.createElement('a'); link.href = url; link.download = entry.name; link.click() }
        finally { URL.revokeObjectURL(url) }
      })
    }

    const performTrashList = (items: { path: string; kind: string }[]) => {
      const targets = items.filter(item => item.kind !== 'symlink')
      if (!targets.length || controller.state.busy || controller.state.uncertain || !eligible()) return
      if (targets.length === 1) {
        const targetPath = targets[0]!.path
        const parent = targetPath.split('/').slice(0, -1).join('/')
        void controller.perform(async () => {
          const ok = await askDialog?.({ title: copy(msgctxt('file-workspace-client', 'Move to trash')), body: targetPath, confirm: copy(msgctxt('file-workspace-client', 'Move to trash')), danger: true })
          return ok === true ? { op: 'trash', path: targetPath } : null
        }, async (request, _body, result) => {
          workspaceTrash(result, targetPath)
          const rows = workspaceListing(await request({ op: 'list', path: parent }), parent)
          if (rows.some(item => item.path === targetPath)) throw new Error('trash_not_observed')
        }, async request => { workspaceListing(await request({ op: 'list', path: parent }), parent) })
        return
      }
      void (async () => {
        const ok = await askDialog?.({ title: copy(msgctxt('file-workspace-client', 'Move to trash')), body: targets.map(t => t.path).slice(0, 5).join('\n') + (targets.length > 5 ? '\n…' : ''), confirm: copy(msgctxt('file-workspace-client', 'Move to trash')), danger: true })
        if (ok !== true) return
        for (const item of targets) {
          if (!eligible() || controller.state.uncertain) break
          const p = item.path.split('/').slice(0, -1).join('/')
          const moved = await controller.perform(async () => ({ op: 'trash', path: item.path }), async (request, _body, result) => {
            workspaceTrash(result, item.path)
            const rows = workspaceListing(await request({ op: 'list', path: p }), p)
            if (rows.some(row => row.path === item.path)) throw new Error('trash_not_observed')
          }, async request => { workspaceListing(await request({ op: 'list', path: p }), p) })
          if (!moved) break
        }
      })()
    }

    const executeMoveOrCopyToFolder = async (op: 'copy' | 'move', items: { path: string; kind: string; name: string }[], targetFolder: string) => {
      const valid = items.filter(item => item.kind !== 'symlink')
      if (!valid.length || !eligible() || controller.state.busy || controller.state.uncertain) return
      const listed = async (request: WorkspaceSend, path: string) => {
        const parent = path.split('/').slice(0, -1).join('/')
        return workspaceListing(await request({ op: 'list', path: parent }), parent)
      }
      let movedAll = true
      for (const item of valid) {
        if (!eligible() || controller.state.uncertain) { movedAll = false; break }
        const destination = targetFolder ? targetFolder + '/' + item.name : item.name
        if (destination === item.path || destination.startsWith(item.path + '/')) {
          status.hidden = false; status.dataset.state = 'failed'; status.setAttribute('role', 'alert')
          status.textContent = copy('Enter a different path inside your home. It cannot be the item itself or a folder inside it. Nothing was changed.')
          movedAll = false; break
        }
        const ok = await controller.perform(async () => ({ op, path: item.path, destination }), async (request, body, reply) => {
          const dest = body.destination as string
          if (workspaceEntry(reply, dest).kind !== item.kind) throw new Error('invalid_relocate_ack')
          if (!(await listed(request, dest)).some(row => row.path === dest && row.kind === item.kind)) throw new Error('relocate_not_observed')
          if (op === 'move' && (await listed(request, item.path)).some(row => row.path === item.path)) throw new Error('move_source_still_present')
        }, async (request, body) => { await listed(request, body.destination as string); await listed(request, item.path) }, undefined, {
          pending: op === 'copy' ? copy('Copying. The result is shown only after it is read back.') : copy('Moving. The result is shown only after it is read back.'),
          success: body => op === 'copy' ? copy('Copied to {path}. The folder was read back.', { path: String(body.destination) }) : copy('Moved to {path}. The folder was read back.', { path: String(body.destination) }),
          refused: workspaceRelocateRefusal,
        })
        if (!ok) { movedAll = false; break }
      }
      if (op === 'move' && movedAll && clipboard?.op === 'move') clipboard = null
      syncRelocators()
    }

    const startInlineRename = (entry: WorkspaceEntry) => {
      if (entry.kind === 'symlink' || controller.state.busy || controller.state.uncertain || !eligible()) return
      renamingPath = entry.path
      paint(controller.state.entries, controller.state.hasListed)
    }

    const commitInlineRename = async (entry: WorkspaceEntry, rawName: string) => {
      renamingPath = null
      const trimmed = rawName.trim()
      if (!trimmed || trimmed === entry.name) { paint(controller.state.entries, controller.state.hasListed); return }
      let leafName: string
      try { leafName = workspaceLeaf(trimmed) } catch {
        status.hidden = false; status.dataset.state = 'failed'; status.setAttribute('role', 'alert')
        status.textContent = copy('Enter a valid file or folder name without slashes.')
        paint(controller.state.entries, controller.state.hasListed)
        return
      }
      const parent = entry.path.split('/').slice(0, -1).join('/')
      const destination = parent ? parent + '/' + leafName : leafName
      const listed = async (request: WorkspaceSend, p: string) => workspaceListing(await request({ op: 'list', path: parent }), parent).some(r => r.path === p && r.kind === entry.kind)
      await controller.perform(async () => ({ op: 'move', path: entry.path, destination }), async (request, body, reply) => {
        const dest = body.destination as string
        if (workspaceEntry(reply, dest).kind !== entry.kind) throw new Error('invalid_relocate_ack')
        if (!(await listed(request, dest))) throw new Error('relocate_not_observed')
        if (await listed(request, entry.path)) throw new Error('move_source_still_present')
      }, async (request, body) => { await listed(request, body.destination as string); await listed(request, entry.path) }, undefined, {
        pending: copy('Moving. The result is shown only after it is read back.'),
        success: body => copy('Renamed to {path}.', { path: String(body.destination) }),
        refused: workspaceRelocateRefusal,
      })
    }

    const attachDropTarget = (targetEl: HTMLElement, destination: string | (() => string), canAccept?: () => boolean) => {
      const resolveDest = typeof destination === 'function' ? destination : () => destination
      targetEl.addEventListener('dragover', event => {
        if (canAccept && !canAccept()) return
        const destinationFolder = resolveDest()
        const hasFiles = !!event.dataTransfer?.types && [...event.dataTransfer.types].includes('Files')
        const validMove = draggedPaths.length > 0 && draggedPaths.every(src => src !== destinationFolder && !destinationFolder.startsWith(src + '/') && src.split('/').slice(0, -1).join('/') !== destinationFolder)
        if (!hasFiles && !validMove) return
        event.preventDefault()
        event.stopPropagation()
        targetEl.setAttribute('data-drop-target', 'true')
      })
      targetEl.addEventListener('dragleave', event => {
        if (!targetEl.contains(event.relatedTarget as Node)) targetEl.removeAttribute('data-drop-target')
      })
      targetEl.addEventListener('drop', event => {
        targetEl.removeAttribute('data-drop-target')
        if (canAccept && !canAccept()) return
        const destinationFolder = resolveDest()
        const files = event.dataTransfer?.files
        if (files && files.length > 0) {
          event.preventDefault(); event.stopPropagation()
          enqueueUploads([...files], destinationFolder)
          return
        }
        if (draggedPaths.length > 0) {
          event.preventDefault(); event.stopPropagation()
          const byPath = new Map(controller.state.entries.map(item => [item.path, item]))
          const moving = draggedPaths.map(p => byPath.get(p) ?? { path: p, kind: 'file', name: p.split('/').at(-1)! })
          draggedPaths = []
          void executeMoveOrCopyToFolder('move', moving, destinationFolder)
        }
      })
    }

    const openContextForEntry = (x: number, y: number, entry: WorkspaceEntry, anchor?: HTMLElement | null) => {
      const selKeys = presentation.selectedKeys()
      if (!selKeys.has(entry.path)) presentation.selectSingle(entry.path)
      const chosen = presentation.selection()
      const multi = chosen.length > 1
      const canEdit = !multi && entry.kind === 'file'
      const actions: FileContextAction[] = []
      if (multi) {
        actions.push({ label: copy('{count} selected', { count: String(chosen.length) }), disabled: true })
        actions.push({ label: copy('Compress'), icon: 'M3 4h18v5H3zM5 9v11h14V9M10 13h4', separatorBefore: true, run: () => void archive('compress', chosen) })
        actions.push({ label: copy('Copy'), shortcut: 'Ctrl+C', icon: 'M9 9h10v10H9zM5 15V5h10', run: () => setClipboard({ op: 'copy', items: chosen }) })
        actions.push({ label: copy('Cut'), shortcut: 'Ctrl+X', icon: 'M6 4a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5M6 15a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5M8.2 8.2L20 19M8.2 15.8L20 5', run: () => setClipboard({ op: 'move', items: chosen }) })
        actions.push({ label: copy('Clear selection'), icon: 'M6 6l12 12M18 6L6 18', run: () => presentation.clearSelection() })
        actions.push({ label: copy(msgctxt('file-workspace-client', 'Move to trash')), shortcut: 'Del', icon: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5', danger: true, separatorBefore: true, run: () => performTrashList(chosen) })
      } else {
        if (entry.kind === 'directory') {
          actions.push({ label: copy(msgctxt('file-workspace-client', 'Open')), shortcut: 'Enter', icon: 'M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V18a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z', run: () => void navigateTo(entry.path) })
          if (!treeChildren.has(entry.path)) {
            actions.push({ label: copy('Load subfolders'), icon: 'M9 6l6 6-6 6', run: () => { void controller.readAction(async req => { const rows = workspaceListing(await req({ op: 'list', path: entry.path }), entry.path); treeChildren.set(entry.path, rows); treeExpanded.add(entry.path); paintTree() }) } })
          }
          if (clipboard?.items.length) {
            actions.push({ label: copy('Paste here'), icon: 'M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2M9 2h6v4H9z', run: () => { const c = clipboard; if (c) void executeMoveOrCopyToFolder(c.op, c.items, entry.path) } })
          }
        } else if (canEdit) {
          actions.push({ label: copy(msgctxt('file-workspace-client', 'Edit')), shortcut: 'Enter', icon: 'M4 20h4L19 9a2.8 2.8 0 0 0-4-4L4 16zM13.5 6.5l4 4', run: () => void controller.open(entry.path).then(ok => { if (ok) presentation.openEditor() }) })
          actions.push({ label: copy('Download'), icon: 'M12 4v11M7 10l5 5 5-5M5 20h14', run: () => performDownload(entry) })
          if (archiveFile.test(entry.path)) actions.push({ label: copy('Extract'), icon: 'M4 4h16v5H4zM5 9v11h14V9M12 12v5M9.5 14.5L12 17l2.5-2.5', disabled: !relocators.length || !!root.querySelector('[data-file-selection-action="extract"]')?.hasAttribute('data-capability-unavailable'), run: () => void archive('extract', [entry]) })
        }
        if (entry.kind !== 'symlink') {
          actions.push({ label: copy('Rename'), shortcut: 'F2', icon: 'M4 19h16M14 5l4 4L9 18H5v-4z', separatorBefore: true, run: () => { if (controller.state.entries.some(e => e.path === entry.path)) startInlineRename(entry); else void relocate('move', entry) } })
          actions.push({ label: copy('Copy'), shortcut: 'Ctrl+C', icon: 'M9 9h10v10H9zM5 15V5h10', run: () => setClipboard({ op: 'copy', items: [{ path: entry.path, name: entry.name, kind: entry.kind }] }) })
          actions.push({ label: copy('Cut'), shortcut: 'Ctrl+X', icon: 'M6 4a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5M6 15a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5M8.2 8.2L20 19M8.2 15.8L20 5', run: () => setClipboard({ op: 'move', items: [{ path: entry.path, name: entry.name, kind: entry.kind }] }) })
          actions.push({ label: copy('Copy to…'), icon: 'M9 9h10v10H9zM5 15V5h10', run: () => void relocate('copy', entry) })
          actions.push({ label: copy('Move to…'), icon: 'M5 9l-3 3 3 3M9 5l3-3 3 3M15 19l-3 3-3-3M19 9l3 3-3 3M2 12h20M12 2v20', run: () => void relocate('move', entry) })
          actions.push({ label: copy('Compress'), icon: 'M3 4h18v5H3zM5 9v11h14V9M10 13h4', run: () => void archive('compress', [entry]) })
          actions.push({ label: copy('Permissions'), icon: 'M4 15a4 4 0 1 0 8 0a4 4 0 1 0-8 0M11 12l9-9M16 7l3 3', separatorBefore: true, run: () => performChmod(entry) })
        }
        actions.push({ label: copy('Copy path'), icon: 'M9 9h10v10H9zM5 15V5h10', run: () => copyEntryPath(entry.path) })
        if (entry.kind !== 'symlink') {
          actions.push({ label: copy(msgctxt('file-workspace-client', 'Move to trash')), shortcut: 'Del', icon: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5', danger: true, separatorBefore: true, run: () => performTrashList([{ path: entry.path, kind: entry.kind }]) })
        }
      }
      contextMenu.open(x, y, copy('Actions for {name}', { name: entry.name }), actions, anchor)
    }

    const openCanvasContextMenu = (x: number, y: number, targetDirectory: string, anchor?: HTMLElement | null) => {
      const actions: FileContextAction[] = [
        { label: copy('New File'), icon: 'M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8zM14 3v5h5M12 11v6M9 14h6', run: () => void create('file', targetDirectory) },
        { label: copy('New Folder'), icon: 'M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V18a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM12 11v5M9.5 13.5h5', run: () => void create('directory', targetDirectory) },
        { label: copy('Upload File'), icon: 'M12 16V4M7 9l5-5 5 5M4 16v3a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-3', run: () => { if (picker && !controller.state.busy && !controller.state.uncertain) { uploadDirectory = targetDirectory; picker.click() } } },
      ]
      if (clipboard?.items.length) {
        actions.push({ label: copy('Paste here'), shortcut: 'Ctrl+V', icon: 'M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2M9 2h6v4H9z', separatorBefore: true, run: () => { const c = clipboard; if (c) void executeMoveOrCopyToFolder(c.op, c.items, targetDirectory) } })
      }
      actions.push({ label: copy('Select all'), shortcut: 'Ctrl+A', separatorBefore: true, run: () => presentation.selectAllVisible() })
      actions.push({ label: copy('Refresh files'), icon: 'M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7', run: () => { if (eligible()) void (controller.state.uncertain ? controller.review() : controller.refresh()) } })
      contextMenu.open(x, y, copy('Folder actions'), actions, anchor)
    }

    const paintBreadcrumbs = () => {
      const cloneCrumb = templates.cloneCrumb
      if (!crumbsList || !cloneCrumb) return
      crumbsList.textContent = ''
      const parts = controller.state.directory.split('/').filter(Boolean)
      crumbsList.dataset.hasSegments = String(parts.length > 0)
      let acc = ''
      parts.forEach((segment, idx) => {
        acc = acc ? acc + '/' + segment : segment
        const pathHere = acc
        const li = cloneCrumb()
        const trigger = clientTemplateSlot(li, 'trigger', 'button') as HTMLButtonElement
        clientTemplateSlot(li, 'label', 'bdi').textContent = segment
        trigger.dataset.crumbPath = pathHere
        if (idx === parts.length - 1) trigger.setAttribute('aria-current', 'page')
        trigger.addEventListener('click', () => { if (eligible() && pathHere !== controller.state.directory) void navigateTo(pathHere) })
        attachDropTarget(trigger, pathHere)
        crumbsList.appendChild(li)
      })
    }

    const renderTreeBranch = (parentPath: string, container: HTMLElement) => {
      if (!templates.cloneTree) return
      const entriesHere = treeChildren.get(parentPath)
      const dirs = entriesHere ? sortEntries(entriesHere.filter(e => e.kind === 'directory')) : []
      container.textContent = ''
      for (const dir of dirs) {
        const li = templates.cloneTree()
        li.dataset.treePath = dir.path
        const btn = clientTemplateSlot(li, 'trigger', 'button') as HTMLButtonElement
        const childUl = clientTemplateSlot(li, 'children', 'ul')
        clientTemplateSlot(li, 'label', 'bdi').textContent = dir.name
        const isCurrent = dir.path === controller.state.directory
        const isExpanded = treeExpanded.has(dir.path)
        const hasLoaded = treeChildren.has(dir.path)
        const subDirs = hasLoaded ? treeChildren.get(dir.path)!.filter(e => e.kind === 'directory') : []
        btn.setAttribute('aria-current', isCurrent ? 'location' : 'false')
        btn.setAttribute('aria-expanded', String(isExpanded && (!hasLoaded || subDirs.length > 0)))
        const chev = btn.querySelector<HTMLElement>('.v2-file-tree__chev')
        if (chev) chev.innerHTML = fileSvg(isExpanded && subDirs.length > 0 ? 'M6 9l6 6 6-6' : 'M9 6l6 6-6 6', 14)
        btn.addEventListener('click', () => {
          if (!eligible()) return
          if (dir.path === controller.state.directory) {
            if (treeExpanded.has(dir.path)) treeExpanded.delete(dir.path); else treeExpanded.add(dir.path)
            paintTree()
          } else {
            treeExpanded.add(dir.path)
            void navigateTo(dir.path)
          }
        })
        btn.addEventListener('contextmenu', event => {
          event.preventDefault(); event.stopPropagation()
          openContextForEntry(event.clientX, event.clientY, dir, btn)
        })
        attachDropTarget(btn, dir.path)
        if (isExpanded && subDirs.length > 0) {
          childUl.hidden = false
          renderTreeBranch(dir.path, childUl)
        } else {
          childUl.hidden = true
        }
        container.appendChild(li)
      }
    }

    const paintTree = () => {
      if (!treeList || !templates.cloneTree) return
      const homeRootLi = treeList.querySelector<HTMLElement>('[data-tree-path=""]')
      const homeBtn = homeRootLi?.querySelector<HTMLButtonElement>('[data-tree-trigger=""]')
      const homeBranch = homeRootLi?.querySelector<HTMLElement>('[data-tree-children=""]')
      if (!homeBtn || !homeBranch) return
      homeBtn.setAttribute('aria-current', controller.state.directory === '' ? 'location' : 'false')
      if (!homeBtn.dataset.treeBound) {
        homeBtn.dataset.treeBound = 'true'
        homeBtn.addEventListener('click', () => { if (eligible() && controller.state.directory !== '') void navigateTo('') })
        homeBtn.addEventListener('contextmenu', event => { event.preventDefault(); event.stopPropagation(); openCanvasContextMenu(event.clientX, event.clientY, '', homeBtn) })
        attachDropTarget(homeBtn, '')
      }
      renderTreeBranch('', homeBranch)
    }

    const attachInteractiveItem = (el: HTMLElement, entry: WorkspaceEntry, isRow: boolean) => {
      const isCut = clipboard?.op === 'move' && clipboard.items.some(i => i.path === entry.path)
      el.toggleAttribute('data-file-cut', !!isCut)
      el.addEventListener('click', event => {
        const target = event.target as HTMLElement | null
        if (target?.closest('button,input,label,a')) return
        if (renamingPath === entry.path) return
        const key = entry.path
        if (event.shiftKey) presentation.rangeSelect(key)
        else if (event.ctrlKey || event.metaKey) presentation.toggleSelect(key)
        else presentation.selectSingle(key)
      })
      el.addEventListener('dblclick', event => {
        const target = event.target as HTMLElement | null
        if (target?.closest('button,input,label,a') || renamingPath === entry.path) return
        if (!eligible() || controller.state.busy) return
        if (controller.state.uncertain) { void controller.review(); return }
        if (entry.kind === 'directory') void navigateTo(entry.path)
        else if (entry.kind === 'file') void controller.open(entry.path).then(ok => { if (ok) presentation.openEditor() })
      })
      el.addEventListener('contextmenu', event => {
        if (renamingPath === entry.path) return
        event.preventDefault(); event.stopPropagation()
        openContextForEntry(event.clientX, event.clientY, entry, el)
      })
      if (entry.kind !== 'symlink') {
        el.draggable = renamingPath !== entry.path
        el.addEventListener('dragstart', event => {
          if (renamingPath === entry.path) { event.preventDefault(); return }
          const sel = presentation.selectedKeys()
          draggedPaths = sel.has(entry.path) ? [...sel] : [entry.path]
          const draggingSet = new Set(draggedPaths)
          root.querySelectorAll<HTMLElement>('[data-file-key],[data-file-grid-key]').forEach(node => {
            const key = node.dataset.fileKey ?? node.dataset.fileGridKey ?? ''
            node.toggleAttribute('data-dragging', draggingSet.has(key))
          })
          if (event.dataTransfer) {
            event.dataTransfer.effectAllowed = 'move'
            event.dataTransfer.setData('text/plain', draggedPaths.join('\n'))
          }
        })
        el.addEventListener('dragend', () => {
          draggedPaths = []
          root.querySelectorAll('[data-dragging],[data-drop-target]').forEach(n => { n.removeAttribute('data-dragging'); n.removeAttribute('data-drop-target') })
        })
      }
      if (entry.kind === 'directory') attachDropTarget(el, entry.path)
      if (renamingPath === entry.path) {
        const nameSlot = el.querySelector<HTMLElement>('[data-xp-slot="name"]')
        if (nameSlot) {
          const inp = document.createElement('input')
          inp.type = 'text'
          inp.className = 'v2-file-rename-input'
          inp.dir = 'ltr'
          inp.value = entry.name
          inp.setAttribute('aria-label', copy('Rename {name}', { name: entry.name }))
          let settledRename = false
          const finish = (save: boolean) => {
            if (settledRename) return
            settledRename = true
            if (save) void commitInlineRename(entry, inp.value)
            else { renamingPath = null; paint(controller.state.entries, controller.state.hasListed) }
          }
          inp.addEventListener('keydown', e => {
            e.stopPropagation()
            if (e.key === 'Enter') { e.preventDefault(); finish(true) }
            else if (e.key === 'Escape') { e.preventDefault(); finish(false) }
          })
          inp.addEventListener('blur', () => finish(true))
          nameSlot.textContent = ''
          nameSlot.appendChild(inp)
          queueMicrotask(() => {
            inp.focus()
            const dot = entry.kind === 'file' ? entry.name.lastIndexOf('.') : -1
            inp.setSelectionRange(0, dot > 0 ? dot : entry.name.length)
          })
        }
      }
      if (isRow && hasEnhancedExplorer && entry.kind !== 'symlink') {
        const actionsTd = el.querySelector<HTMLElement>('[data-xp-slot="actions"]')
        if (actionsTd) {
          const moreBtn = document.createElement('button')
          moreBtn.type = 'button'
          moreBtn.className = 'v2-btn v2-btn--icon v2-file-row-menu'
          moreBtn.setAttribute('data-file-row-menu', '')
          moreBtn.setAttribute('aria-haspopup', 'menu')
          moreBtn.setAttribute('aria-label', copy('Actions for {name}', { name: entry.name }))
          moreBtn.innerHTML = fileSvg('M5 12h.01M12 12h.01M19 12h.01', 16)
          moreBtn.addEventListener('click', event => {
            event.stopPropagation()
            const rect = moreBtn.getBoundingClientRect()
            openContextForEntry(rect.right, rect.bottom + 4, entry, moreBtn)
          })
          actionsTd.appendChild(moreBtn)
        }
      }
    }

    const paintGrid = (ordered: WorkspaceEntry[], observed: boolean) => {
      if (!gridContainer || !templates.cloneGrid) return
      gridContainer.textContent = ''
      if (tableWrap) tableWrap.hidden = viewMode === 'grid'
      gridContainer.hidden = viewMode !== 'grid'
      if (!ordered.length) {
        const emptyMsg = document.createElement('p')
        emptyMsg.setAttribute('role', 'status')
        emptyMsg.textContent = observed ? copy('This directory is empty.') : copy('Directory contents have not been read.')
        gridContainer.appendChild(emptyMsg)
        return
      }
      for (const entry of ordered) {
        const card = templates.cloneGrid()
        card.dataset.fileGridKey = entry.path
        card.dataset.fileKind = entry.kind
        const desc = fileDescriptor(entry.name, entry.kind)
        const tile = card.querySelector<HTMLElement>('[data-file-tile]')
        if (tile) { tile.dataset.fileTile = desc.tile; tile.innerHTML = fileSvg(desc.icon, 22) }
        const sel = clientTemplateSlot(card, 'select', 'input') as HTMLInputElement
        sel.setAttribute('aria-label', entry.name)
        sel.addEventListener('change', event => {
          event.stopPropagation()
          if (controller.state.busy || !eligible()) { presentation.sync(true); return }
          if (sel.checked) presentation.toggleSelect(entry.path)
          else presentation.toggleSelect(entry.path)
        })
        clientTemplateSlot(card, 'name', 'bdi').textContent = entry.name
        clientTemplateSlot(card, 'kind', 'span').textContent = entry.kind === 'directory' ? copy(msgctxt('file-workspace-client', 'Folder')) : entry.kind === 'symlink' ? copy('Symbolic link') : copy(msgctxt('file-workspace-client', 'File'))
        clientTemplateSlot(card, 'size', 'bdi').textContent = entry.kind === 'directory' ? '—' : size(entry.sizeBytes)
        clientTemplateSlot(card, 'mode', 'bdi').textContent = entry.mode.toString(8).padStart(4, '0')
        const mod = clientTemplateSlot(card, 'modified', 'time') as HTMLTimeElement
        mod.dateTime = entry.mtime
        mod.textContent = when(entry.mtime)
        const menuBtn = clientTemplateSlot(card, 'menu', 'button') as HTMLButtonElement
        if (entry.kind === 'symlink') {
          menuBtn.remove()
        } else {
          menuBtn.setAttribute('aria-label', copy('Actions for {name}', { name: entry.name }))
          menuBtn.addEventListener('click', event => {
            event.stopPropagation()
            const rect = menuBtn.getBoundingClientRect()
            openContextForEntry(rect.right, rect.bottom + 4, entry, menuBtn)
          })
        }
        attachInteractiveItem(card, entry, false)
        gridContainer.appendChild(card)
      }
    }

    const paint = (entries: WorkspaceEntry[], observed: boolean, keepSelection = false) => {
      const ordered = hasEnhancedExplorer ? sortEntries(entries) : entries
      tbody.textContent = ''
      for (const entry of ordered) {
        const row = templates.cloneRow()
        row.dataset.filePath = entry.path; row.dataset.fileKind = entry.kind; row.dataset.fileKey = entry.path
        clientTemplateSlot(row, 'select', 'input').setAttribute('aria-label', entry.name)
        clientTemplateSlot(row, 'owner', 'span').textContent = copy('Unavailable')
        const desc = fileDescriptor(entry.name, entry.kind)
        const tile = row.querySelector<HTMLElement>('[data-file-tile]')
        if (tile) { tile.dataset.fileTile = desc.tile; tile.innerHTML = fileSvg(desc.icon, 16) }
        clientTemplateSlot(row, 'name').textContent = entry.name
        if (row.querySelector('[data-xp-slot="path"]')) clientTemplateSlot(row, 'path').textContent = entry.path
        clientTemplateSlot(row, 'kind').textContent = entry.kind === 'directory' ? copy(msgctxt('file-workspace-client', 'Folder')) : entry.kind === 'symlink' ? copy('Symbolic link') : copy(msgctxt('file-workspace-client', 'File'))
        clientTemplateSlot(row, 'size').textContent = size(entry.sizeBytes)
        clientTemplateSlot(row, 'mode').textContent = entry.mode.toString(8).padStart(4, '0')
        const modifiedTime = clientTemplateSlot(row, 'modified', 'time') as HTMLTimeElement
        modifiedTime.dateTime = entry.mtime; modifiedTime.textContent = when(entry.mtime)
        const actions = clientTemplateSlot(row, 'actions', 'td')
        if (entry.kind === 'symlink') {
          actions.textContent = copy('Link actions are unavailable.')
        } else {
          actionButton(actions, entry.kind === 'directory' ? copy(msgctxt('file-workspace-client', 'Open')) : copy(msgctxt('file-workspace-client', 'Edit')), entry.kind === 'directory' ? 'directory' : 'open', entry.path, () => {
            if (controller.state.uncertain) { void controller.review(); return }
            if (entry.kind === 'directory') void navigateTo(entry.path)
            else void controller.open(entry.path).then(ok => { if (ok) presentation.openEditor() })
          })
          if (entry.kind === 'file') actionButton(actions, copy('Download'), 'download', entry.path, () => performDownload(entry))
          actionButton(actions, copy('Permissions'), 'chmod', entry.path, () => performChmod(entry))
          actionButton(actions, copy(msgctxt('file-workspace-client', 'Move to trash')), 'trash', entry.path, () => performTrashList([{ path: entry.path, kind: entry.kind }]))
        }
        if (hasEnhancedExplorer) attachInteractiveItem(row, entry, true)
        tbody.appendChild(row)
      }
      if (!ordered.length) {
        const row = templates.cloneEmpty()
        clientTemplateSlot(row, 'message').textContent = observed ? copy('This directory is empty.') : copy('Directory contents have not been read.')
        tbody.appendChild(row)
      }
      if (hasEnhancedExplorer) paintGrid(ordered, observed)
      if (canvasSummary) {
        const dirCount = ordered.filter(e => e.kind === 'directory').length
        const totalBytes = ordered.reduce((acc, e) => acc + (e.kind === 'file' ? e.sizeBytes : 0), 0)
        canvasSummary.textContent = observed ? copy('{items} items · {dirs} folders · {size}', { items: String(ordered.length), dirs: String(dirCount), size: size(totalBytes) }) : copy('Pending')
      }
      presentation.reset(ordered.map(entry => ({ ...entry, key: entry.path })), observed, keepSelection)
    }

    const editorIde = setupCodeEditorIde(root, editor, () => { if (eligible()) void controller.save() }, copy, askDialog)

    const render = (state: WorkspaceState) => {
      latest = state
      root.setAttribute('aria-busy', String(state.busy))
      root.dataset.fileLoading = String(state.loading)
      root.dataset.fileUncertain = String(state.uncertain)
      root.dataset.fileRead = String(state.hasListed)
      if (editor.value !== state.draft) editor.value = state.draft
      editor.readOnly = state.busy || !eligible()
      editor.dataset.editorPath = state.opened?.path ?? ''
      if (charset) { charset.value = state.charset; charset.disabled = state.busy || !eligible() }
      if (fallback) { fallback.checked = state.fallback; fallback.disabled = state.busy || !eligible() || state.charset === 'UTF-8' }
      if (current) current.textContent = state.directory || '.'
      if (selectedPathEl) selectedPathEl.textContent = state.opened?.path ?? copy('No file selected')
      if (state.hasListed) {
        treeChildren.set(state.directory, state.entries)
        activeDirTracker = state.directory
      }
      if (renderedEntries !== state.entries || renderedRead !== state.hasListed) {
        renderedEntries = state.entries; renderedRead = state.hasListed
        paint(state.entries, state.hasListed)
        if (hasEnhancedExplorer) { paintBreadcrumbs(); paintTree() }
      }
      root.querySelectorAll<HTMLButtonElement>('button').forEach(button => {
        if (button.closest('[data-file-grid], [data-file-tree-nav], [data-file-crumbs]')) return
        const action = button.dataset.action || button.dataset.fileWorkspaceAction
        const review = action === 'refresh-files' || action === 'reload-file'
        if (button.dataset.fileSelectionAction || button.dataset.fileQuickAction || button.dataset.fileViewMode || button.dataset.action === 'nav-back' || button.hasAttribute('data-file-tree-toggle')) return
        button.disabled = !!button.closest(denied) || state.busy || !eligible() || (state.uncertain && !review && action !== 'download') || (action === 'save-file' && (!state.opened || !state.dirty)) || (action === 'reload-file' && !state.opened && !state.uncertain) || (action === 'parent-directory' && state.directory === '')
      })
      presentation.sync(state.busy || state.loading || state.uncertain || !eligible(), state)
      editorIde.syncState(state)
      syncRelocators()
      status.hidden = !state.notice; status.dataset.state = state.noticeKind
      status.setAttribute('role', state.noticeKind === 'failed' || state.noticeKind === 'uncertain' ? 'alert' : 'status')
      status.textContent = state.notice
    }

    const controller = createFileWorkspace({ send, confirm: askDialog, changed: render })
    editor.addEventListener('input', () => { if (eligible()) controller.edit(editor.value) })
    charset?.addEventListener('change', () => { if (!eligible()) return; controller.setCharset(charset.value, fallback?.checked === true); if (controller.state.opened && !controller.state.dirty) void controller.open(controller.state.opened.path) })
    fallback?.addEventListener('change', () => { if (eligible()) controller.setCharset(controller.state.charset, fallback.checked) })
    root.querySelector<HTMLButtonElement>('[data-action="save-file"]')?.addEventListener('click', () => { if (eligible()) void controller.save() })
    root.querySelector<HTMLButtonElement>('[data-action="refresh-files"]')?.addEventListener('click', () => { if (eligible()) void (controller.state.uncertain ? controller.review() : controller.refresh()) })
    root.querySelector<HTMLButtonElement>('[data-action="reload-file"]')?.addEventListener('click', () => { if (!eligible()) return; if (controller.state.uncertain) { void controller.review(); return } if (controller.state.opened) void controller.open(controller.state.opened.path) })
    const parentBtn = root.querySelector<HTMLButtonElement>('[data-action="parent-directory"]')
    parentBtn?.addEventListener('click', () => { if (eligible()) void navigateTo(controller.state.directory.split('/').slice(0, -1).join('/')) })
    if (parentBtn) attachDropTarget(parentBtn, () => controller.state.directory.split('/').slice(0, -1).join('/'), () => !!controller.state.directory)
    backBtn?.addEventListener('click', () => {
      if (!eligible() || !historyBack.length) return
      const target = historyBack.pop()!
      void navigateTo(target, false)
    })
    root.querySelector<HTMLButtonElement>('[data-action="home-directory"]')?.addEventListener('click', () => { if (eligible() && controller.state.directory !== '') void navigateTo('') })
    root.querySelector<HTMLButtonElement>('[data-action="copy-current-path"]')?.addEventListener('click', () => { if (eligible()) copyEntryPath(controller.state.directory) })
    root.querySelector<HTMLButtonElement>('[data-action="go-path"]')?.addEventListener('click', () => {
      if (!eligible() || controller.state.busy || controller.state.uncertain) return
      void (async () => {
        const home = homePrefix()
        const raw = await askDialog?.({ title: copy('Go to folder'), body: copy('Enter a folder path inside your home directory (leave empty for home).'), input: true, label: copy('Folder path'), value: controller.state.directory, preserveWhitespace: true, confirm: copy('Open') })
        if (typeof raw !== 'string') return
        const rel = home.startsWith('/') && (raw === home || raw.startsWith(home + '/')) ? raw.slice(home.length + 1) : raw.trim()
        void navigateTo(rel)
      })()
    })

    for (const btn of viewButtons) {
      btn.addEventListener('click', () => {
        if (!eligible() || controller.state.busy) return
        const mode = btn.dataset.fileViewMode === 'grid' ? 'grid' : 'list'
        if (viewMode === mode) return
        viewMode = mode
        if (gridContainer && tableWrap) {
          tableWrap.hidden = viewMode === 'grid'
          gridContainer.hidden = viewMode !== 'grid'
        }
        syncRelocators()
      })
    }
    for (const btn of sortButtons) {
      btn.addEventListener('click', () => {
        const key = btn.dataset.fileSort as 'name' | 'size' | 'modified' | 'mode'
        if (!['name', 'size', 'modified', 'mode'].includes(key)) return
        if (sortState.key === key) sortState.dir = sortState.dir === 'asc' ? 'desc' : 'asc'
        else { sortState.key = key; sortState.dir = 'asc' }
        paint(controller.state.entries, controller.state.hasListed, true)
      })
    }

    for (const btn of quickButtons) {
      btn.addEventListener('click', event => {
        event.stopPropagation()
        const chosen = presentation.selection()
        const action = btn.dataset.fileQuickAction
        if (btn.disabled || !eligible()) return
        if (action === 'rename' && chosen.length === 1) {
          const entry = controller.state.entries.find(e => e.path === chosen[0]!.path)
          if (entry) startInlineRename(entry)
        } else if (action === 'cut' && chosen.length) {
          setClipboard({ op: 'move', items: chosen }, true)
        } else if (action === 'clipboard-copy' && chosen.length) {
          setClipboard({ op: 'copy', items: chosen }, true)
        } else if (action === 'trash' && chosen.length) {
          performTrashList(chosen)
        }
      })
    }
    root.querySelector<HTMLButtonElement>('[data-action="clipboard-paste"]')?.addEventListener('click', () => {
      if (clipboard?.items.length && eligible()) void executeMoveOrCopyToFolder(clipboard.op, clipboard.items, controller.state.directory)
    })
    root.querySelector<HTMLButtonElement>('[data-action="clipboard-clear"]')?.addEventListener('click', () => setClipboard(null, true))

    if (explorerCanvas) {
      explorerCanvas.addEventListener('contextmenu', event => {
        if ((event.target as HTMLElement | null)?.closest('[data-file-key], [data-file-grid-key], button, input')) return
        event.preventDefault()
        openCanvasContextMenu(event.clientX, event.clientY, controller.state.directory, explorerCanvas)
      })
      explorerCanvas.addEventListener('dragover', event => {
        if (event.defaultPrevented || (event.target as HTMLElement | null)?.closest('[data-file-kind="directory"], [data-tree-trigger], [data-crumb-path]')) return
        if (!event.dataTransfer?.types || ![...event.dataTransfer.types].includes('Files')) return
        event.preventDefault()
        explorerCanvas.setAttribute('data-drop-target', 'true')
      })
      explorerCanvas.addEventListener('dragleave', event => {
        if (!explorerCanvas.contains(event.relatedTarget as Node)) explorerCanvas.removeAttribute('data-drop-target')
      })
      explorerCanvas.addEventListener('drop', event => {
        explorerCanvas.removeAttribute('data-drop-target')
        if (event.defaultPrevented || (event.target as HTMLElement | null)?.closest('[data-file-kind="directory"], [data-tree-trigger], [data-crumb-path]')) return
        const files = event.dataTransfer?.files
        if (files && files.length > 0) { event.preventDefault(); enqueueUploads([...files], controller.state.directory) }
      })
    }

    root.addEventListener('keydown', event => {
      const target = event.target as HTMLElement | null
      if (!target || target.matches('input,textarea,select') || target.closest('[data-in-browser-editor]')) return
      if (!eligible() || controller.state.busy || controller.state.uncertain) return
      if (event.key === 'F2') {
        const chosen = presentation.selection()
        if (chosen.length === 1) {
          const entry = controller.state.entries.find(e => e.path === chosen[0]!.path)
          if (entry && entry.kind !== 'symlink') { event.preventDefault(); startInlineRename(entry) }
        }
      } else if (event.key === 'Delete') {
        const chosen = presentation.selection()
        if (chosen.length) { event.preventDefault(); performTrashList(chosen) }
      } else if (event.key === 'Backspace' || (event.altKey && event.key === 'ArrowUp')) {
        if (controller.state.directory) { event.preventDefault(); void navigateTo(controller.state.directory.split('/').slice(0, -1).join('/')) }
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a') {
        event.preventDefault(); presentation.selectAllVisible()
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'c') {
        const chosen = presentation.selection().filter(i => i.kind !== 'symlink')
        if (chosen.length) { event.preventDefault(); setClipboard({ op: 'copy', items: chosen }, true) }
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'x') {
        const chosen = presentation.selection().filter(i => i.kind !== 'symlink')
        if (chosen.length) { event.preventDefault(); setClipboard({ op: 'move', items: chosen }, true) }
      } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'v') {
        if (clipboard?.items.length) { event.preventDefault(); void executeMoveOrCopyToFolder(clipboard.op, clipboard.items, controller.state.directory) }
      }
    })

    const create = async (kind: 'file' | 'directory', targetDirectory = controller.state.directory) => {
      if (!eligible() || controller.state.busy || controller.state.uncertain) return
      const directory = targetDirectory
      if (kind === 'file' && !await controller.confirmDiscard()) return
      let created: WorkspaceText | null = null
      await controller.perform(async () => {
        const name = await askDialog?.({ title: kind === 'file' ? copy('New file') : copy('New folder'), input: true, preserveWhitespace: true, label: copy('Name'), confirm: copy('Create') })
        if (typeof name !== 'string') return null
        const path = workspacePath((directory ? directory + '/' : '') + workspaceLeaf(name))
        return kind === 'file' ? { op: 'write', path, content: '', overwrite: false, mode: 0o640 } : { op: 'mkdir', path, mode: 0o750 }
      }, async (request, body, result) => {
        const path = body.path as string, entry = workspaceEntry(result, path)
        if (entry.kind !== kind || entry.mode !== (kind === 'file' ? 0o640 : 0o750) || entry.sizeBytes !== 0) throw new Error('invalid_create_ack')
        if (kind === 'file') { created = workspaceText(await request({ op: 'read', path }), path); if (created.content !== '') throw new Error('new_file_readback_mismatch') }
        else { const rows = workspaceListing(await request({ op: 'list', path: directory }), directory); if (!rows.some(row => row.path === path && row.kind === 'directory')) throw new Error('new_directory_not_observed'); treeChildren.set(directory, rows) }
      }, async (request, body) => {
        const path = body.path as string
        if (kind === 'file') workspaceText(await request({ op: 'read', path }), path); else workspaceListing(await request({ op: 'list', path: directory }), directory)
      }, () => { if (created) { controller.install(created); presentation.openEditor() } })
    }
    root.querySelector<HTMLButtonElement>('[data-action="new-file"]')?.addEventListener('click', event => { event.stopPropagation(); void create('file') })
    root.querySelector<HTMLButtonElement>('[data-action="new-folder"]')?.addEventListener('click', event => { event.stopPropagation(); void create('directory') })
    root.querySelector<HTMLButtonElement>('[data-action="empty-trash"]')?.addEventListener('click', event => {
      event.stopPropagation(); if (!eligible()) return
      void controller.perform(async () => {
        const ok = await askDialog?.({ title: copy('Empty trash'), body: copy('Trash items will be deleted permanently.'), confirm: copy('Delete permanently'), danger: true })
        return ok === true ? { op: 'empty-trash' } : null
      }, async (request, _body, result) => {
        if (!workspaceObject(result) || typeof result.removed !== 'number' || !Number.isSafeInteger(result.removed) || result.removed < 0 || result.removed > 10000) throw new Error('invalid_empty_trash_ack')
        if (workspaceTrashList(await request({ op: 'list-trash' })).length) throw new Error('trash_not_empty')
      }, async request => { workspaceTrashList(await request({ op: 'list-trash' })) })
    })

    const relocate = async (kind: 'copy' | 'move', explicit?: { path: string; kind: string }) => {
      const chosen = explicit ? [explicit] : presentation.selection()
      if (!eligible() || controller.state.busy || controller.state.uncertain || chosen.length !== 1 || chosen[0]!.kind === 'symlink') return
      const source = chosen[0]!.path, sourceKind = chosen[0]!.kind, home = (root.dataset.accountHome ?? '').replace(/\/+$/, '')
      const listed = async (request: WorkspaceSend, path: string) => { const parent = path.split('/').slice(0, -1).join('/'); return workspaceListing(await request({ op: 'list', path: parent }), parent) }
      await controller.perform(async () => {
        const raw = await askDialog?.({ title: kind === 'copy' ? copy('Copy') : copy('Move or rename'), body: source + ' — ' + (kind === 'copy' ? copy('Enter the full path for the copy inside your home. An existing item is never replaced.') : copy('Enter the new path inside your home; change only the name to rename. An existing item is never replaced.')), input: true, label: copy('Destination path'), value: source, preserveWhitespace: true, confirm: kind === 'copy' ? copy('Copy') : copy('Move') })
        if (typeof raw !== 'string') return null
        const destination = workspacePath(home.startsWith('/') && raw.startsWith(home + '/') ? raw.slice(home.length + 1) : raw)
        if (destination === source || destination.startsWith(source + '/')) throw new Error('destination_inside_source')
        return { op: kind, path: source, destination }
      }, async (request, body, reply) => {
        const destination = body.destination as string
        if (workspaceEntry(reply, destination).kind !== sourceKind) throw new Error('invalid_relocate_ack')
        if (!(await listed(request, destination)).some(row => row.path === destination && row.kind === sourceKind)) throw new Error('relocate_not_observed')
        if (kind === 'move' && (await listed(request, source)).some(row => row.path === source)) throw new Error('move_source_still_present')
      }, async (request, body) => { await listed(request, body.destination as string); await listed(request, source) }, undefined, {
        pending: kind === 'copy' ? copy('Copying. The result is shown only after it is read back.') : copy('Moving. The result is shown only after it is read back.'),
        success: body => kind === 'copy' ? copy('Copied to {path}. The folder was read back.', { path: String(body.destination) }) : copy('Moved to {path}. The folder was read back.', { path: String(body.destination) }),
        refused: workspaceRelocateRefusal,
      })
    }

    const archive = async (kind: 'compress' | 'extract', explicit?: { path: string; kind: string }[]) => {
      const chosen = explicit ?? presentation.selection()
      if (!eligible() || controller.state.busy || controller.state.uncertain || !chosen.length || (kind === 'extract' && chosen.length !== 1) || chosen.some(item => item.kind === 'symlink')) return
      const sources = chosen.map(item => item.path), source = sources[0]!, home = (root.dataset.accountHome ?? '').replace(/\/+$/, '')
      const named = sources.length > 3 ? sources.slice(0, 3).join(', ') + '…' : sources.join(', ')
      const folder = async (request: WorkspaceSend, path: string) => workspaceListing(await request({ op: 'list', path }), path)
      const parent = (path: string) => path.split('/').slice(0, -1).join('/')
      let extracted = 0
      const bar = root.querySelector<HTMLProgressElement>('[data-file-archive-progress]')
      await controller.perform(async () => {
        const raw = await askDialog?.(kind === 'compress'
          ? { title: copy('Compress'), body: named + ' — ' + copy('Enter the archive path inside your home. Its ending sets the format: .zip, .tar, .tar.gz, .tar.bz2 or .tar.zst. An existing item is never replaced.'), input: true, label: copy('Archive path'), value: source + '.zip', preserveWhitespace: true, confirm: copy('Compress') }
          : { title: copy('Extract'), body: source + ' — ' + copy('Enter the folder to extract into, inside your home. Leave it empty for your home folder. Existing items are never replaced.'), input: true, label: copy('Destination folder'), value: parent(source), preserveWhitespace: true, confirm: copy('Extract') })
        if (typeof raw !== 'string') return null
        const relative = home.startsWith('/') && (raw === home || raw.startsWith(home + '/')) ? raw.slice(home.length + 1) : raw
        const destination = workspacePath(relative, kind === 'extract')
        if (bar) bar.hidden = false
        if (kind === 'extract') return { op: kind, path: source, destination }
        if (sources.some(item => destination === item || destination.startsWith(item + '/'))) throw new Error('destination_inside_source')
        if (!/[.](?:zip|tar|tar[.]gz|tgz|tar[.]bz2|tbz2|tar[.]zst|tzst)$/i.test(destination)) throw new Error('unsupported_archive_name')
        return { op: kind, paths: sources, destination }
      }, async (request, body, reply) => {
        const destination = body.destination as string
        if (kind === 'compress') {
          if (workspaceEntry(reply, destination).kind !== 'file') throw new Error('invalid_archive_ack')
          if (!(await folder(request, parent(destination))).some(row => row.path === destination && row.kind === 'file')) throw new Error('archive_not_observed')
          return
        }
        if (!workspaceObject(reply) || reply.destination !== destination || typeof reply.entries !== 'number' || !Number.isSafeInteger(reply.entries) || reply.entries < 0 || typeof reply.bytes !== 'number' || !Number.isSafeInteger(reply.bytes) || reply.bytes < 0) throw new Error('invalid_extract_ack')
        extracted = reply.entries
        await folder(request, destination)
      }, async (request, body) => { const destination = body.destination as string; await folder(request, kind === 'compress' ? parent(destination) : destination) }, undefined, {
        pending: kind === 'compress' ? copy('Compressing. The archive is shown only after it is read back.') : copy('Extracting. The result is shown only after the folder is read back.'),
        success: body => kind === 'compress' ? copy('Compressed into {path}. The folder was read back.', { path: String(body.destination) }) : copy('Extracted {count, plural, one {# item} other {# items}} into {path}. The folder was read back.', { count: extracted, path: String(body.destination) || home }),
        refused: workspaceArchiveRefusal,
      }).finally(() => { if (bar) bar.hidden = true })
    }

    for (const button of relocators) {
      button.addEventListener('click', event => {
        event.stopPropagation()
        const action = button.dataset.fileSelectionAction
        if (button.disabled || button.closest(denied) || !eligible()) return
        if (action === 'compress' || action === 'extract') void archive(action)
        else void relocate(action === 'copy' ? 'copy' : 'move')
      })
    }

    const picker = root.querySelector<HTMLInputElement>('[data-file-upload]'); let uploadDirectory: string | null = null
    const enqueueUploadWithNext = (file: File, directory: string, after?: () => void) => {
      const upload = presentation.upload(file.name, file.size)
      presentation.uploadState(upload, 'Reading upload', true)
      void controller.perform(async () => {
        const path = workspacePath((directory ? directory + '/' : '') + workspaceLeaf(file.name))
        if (!Number.isSafeInteger(file.size) || file.size > WORKSPACE_BINARY_BYTES) throw new Error('binary_limit_exceeded')
        const buffer = await file.arrayBuffer()
        if (buffer.byteLength !== file.size) throw new Error('upload_size_changed')
        const bytes = new Uint8Array(buffer)
        let binary = ''
        for (let offset = 0; offset < bytes.length; offset += 0x8000) binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000))
        presentation.uploadState(upload, 'Sending upload', true)
        return { op: 'put-bytes', path, contentBase64: btoa(binary), overwrite: false, mode: 0o640 }
      }, async (request, body, result) => {
        presentation.uploadState(upload, 'Verifying upload', true)
        const path = body.path as string, entry = workspaceEntry(result, path), bytes = workspaceBinary(await request({ op: 'get-bytes', path }), path)
        if (entry.kind !== 'file' || entry.mode !== 0o640 || entry.sizeBytes !== file.size || bytes.length !== file.size) throw new Error('invalid_upload_ack')
        let binary = ''
        for (let offset = 0; offset < bytes.length; offset += 0x8000) binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000))
        if (btoa(binary) !== body.contentBase64) throw new Error('upload_readback_mismatch')
      }, async (request, body) => { workspaceBinary(await request({ op: 'get-bytes', path: body.path }), body.path as string) }).then(ok => {
        presentation.uploadState(upload, ok ? 'Upload confirmed' : controller.state.uncertain ? 'Upload outcome uncertain' : 'Upload failed')
        if (ok && after) after()
      })
    }

    root.querySelector<HTMLButtonElement>('[data-action="upload-file"]')?.addEventListener('click', () => {
      if (!eligible() || controller.state.busy || controller.state.uncertain || !picker) return
      uploadDirectory = controller.state.directory; picker.click()
    })
    picker?.addEventListener('change', () => {
      const files = picker.files ? [...picker.files] : [], directory = uploadDirectory
      picker.value = ''; uploadDirectory = null
      if (!files.length || directory === null || !eligible() || controller.state.busy || controller.state.uncertain) return
      enqueueUploads(files, directory)
    })
    root.addEventListener('xpanel:files-dropped', event => {
      const detail = (event as CustomEvent<{ files?: File[] }>).detail
      const files = Array.isArray(detail?.files) ? detail.files : []
      if (!files.length || !eligible() || controller.state.busy || controller.state.uncertain) return
      event.preventDefault()
      enqueueUploads(files, controller.state.directory)
    })
    window.addEventListener('beforeunload', event => { if (controller.state.dirty || controller.state.uncertain) { event.preventDefault(); event.returnValue = '' } })
    render(controller.state)
    void controller.refresh()
  })
}

function bindTrashWorkspace(askDialog?: WorkspaceConfirm): void {
  document.querySelectorAll<HTMLElement>('[data-file-manager="trash"]').forEach(root => {
    if (root.dataset.fileTrashBound === 'true') return
    root.dataset.fileTrashBound = 'true'
    const copy = (message: string, values?: MessageValues) => xpT(message, values)
    const denied = '[data-wiring="soon"],[data-wiring="unavailable"],[data-readonly="true"],[data-read-only="true"],[data-capability-unavailable],[aria-disabled="true"],fieldset:disabled'
    const username = root.dataset.accountUsername ?? ''
    const tbody = root.querySelector<HTMLTableSectionElement>('[data-file-manager-table] tbody'), status = root.querySelector<HTMLElement>('[data-file-status]')
    const transport = (window as Window & { xpanelSessionRequest?: (method: string, path: string, body: unknown) => Promise<unknown> }).xpanelSessionRequest
    if (!tbody || !status) return
    const eligible = () => root.isConnected && root.dataset.fileManager === 'trash' && !root.closest(denied) && root.dataset.accountUsername === username && /^[a-z][a-z0-9]{0,15}$/.test(username)
    const disable = () => root.querySelectorAll<HTMLButtonElement | HTMLInputElement | HTMLTextAreaElement>('button,input,textarea').forEach(node => { node.disabled = true })
    if (!eligible() || typeof transport !== 'function') { disable(); status.hidden = false; status.dataset.state = 'unavailable'; status.textContent = copy('Trash operations are unavailable.'); return }
    let templates: ReturnType<typeof fileWorkspaceTemplates>, presentation: ReturnType<typeof createFilePresentation>
    const table = tbody.closest<HTMLElement>('[data-file-table-wrap]')
    try { if (!table || !root.contains(table)) throw new Error('file_table_unavailable'); templates = fileWorkspaceTemplates(root, true) } catch { disable(); status.hidden = false; status.dataset.state = 'unavailable'; status.textContent = copy('Trash operations are unavailable.'); return }
    const send: WorkspaceSend = body => { if (!eligible()) return Promise.reject(Object.assign(new Error('workspace_context_changed'), { stateChanged: false })); return transport('POST', '/api/accounts/' + encodeURIComponent(username) + '/files', body) }
    const size = (bytes: number) => formatClientBytes(bytes)
    const when = (value: string) => formatDisplayDateTime(value)
    try { presentation = createFilePresentation(root, copy, size, when) } catch { disable(); status.hidden = false; status.dataset.state = 'unavailable'; status.textContent = copy('Trash operations are unavailable.'); return }
    let busy = false, uncertain = false
    const setStatus = (text: string, kind: string) => { status.hidden = !text; status.dataset.state = kind; status.setAttribute('role', kind === 'failed' || kind === 'uncertain' ? 'alert' : 'status'); status.textContent = text }
    const sync = () => { root.setAttribute('aria-busy', String(busy)); root.dataset.fileUncertain = String(uncertain); root.querySelectorAll<HTMLButtonElement>('button').forEach(button => { const review = button.dataset.action === 'refresh-files'; button.disabled = !!button.closest(denied) || busy || !eligible() || (uncertain && !review) }); presentation.sync(busy || uncertain || !eligible()) }
    const empty = root.querySelector<HTMLElement>('[data-trash-empty]')
    const paint = (items: { id: string; originalPath: string; name: string; sizeBytes: number; deletedAt: string }[]) => {
      tbody.textContent = ''
      if (empty) empty.hidden = items.length > 0
      if (table) table.hidden = !items.length
      for (const item of items) {
        const row = templates.cloneRow(); row.dataset.filePath = item.originalPath; row.dataset.trashId = item.id; row.dataset.fileKey = item.id; clientTemplateSlot(row, 'select', 'input').setAttribute('aria-label', item.originalPath); clientTemplateSlot(row, 'owner', 'span').textContent = copy('Unavailable')
        clientTemplateSlot(row, 'name').textContent = item.originalPath; clientTemplateSlot(row, 'kind').textContent = copy('Trashed item'); clientTemplateSlot(row, 'size').textContent = size(item.sizeBytes); clientTemplateSlot(row, 'mode').textContent = copy('Not recorded')
        const deletedTime = clientTemplateSlot(row, 'modified', 'time') as HTMLTimeElement; deletedTime.dateTime = item.deletedAt; deletedTime.textContent = when(item.deletedAt)
        const actions = clientTemplateSlot(row, 'actions', 'td')
        const restore = templates.cloneAction(); restore.dataset.fileWorkspaceAction = 'restore'; restore.dataset.path = item.originalPath; clientTemplateSlot(restore, 'label').textContent = copy('Restore')
        restore.addEventListener('click', event => { event.stopPropagation(); if (restore.disabled || !eligible()) return; void restoreItem(item) })
        const purge = templates.cloneAction(true); purge.dataset.fileWorkspaceAction = 'purge'; purge.dataset.path = item.originalPath; clientTemplateSlot(purge, 'label').textContent = copy('Delete for good…'); purge.setAttribute('aria-label', copy('Delete {path} for good', { path: item.originalPath }))
        purge.addEventListener('click', event => { event.stopPropagation(); if (purge.disabled || !eligible()) return; void purgeItem(item) })
        actions.append(restore, purge); tbody.appendChild(row)
      }
      presentation.reset(items.map(item => ({ key: item.id, name: item.name, path: item.originalPath, kind: 'trash', sizeBytes: item.sizeBytes, mtime: item.deletedAt })), true)
    }
    const read = async () => { paint(workspaceTrashList(await send({ op: 'list-trash' })) as { id: string; originalPath: string; name: string; sizeBytes: number; deletedAt: string }[]) }
    const load = async () => {
      if (busy) return
      busy = true; root.dataset.fileLoading = 'true'; setStatus(copy('Reading trash items…'), 'loading'); sync()
      try { await read(); setStatus(copy('Trash metadata read. Deletion is metadata only until the native helper confirms removal.'), 'read') }
      catch { setStatus(copy('Trash metadata could not be read.'), 'failed') }
      finally { busy = false; root.dataset.fileLoading = 'false'; sync() }
    }
    const run = async (prepare: () => Promise<WorkspaceRequest | null>, verify: (request: WorkspaceSend, reply: unknown) => Promise<void>, _review: (request: WorkspaceSend) => Promise<void>) => {
      if (busy || uncertain || !eligible()) return false
      busy = true; sync(); let dispatched = false
      try {
        const body = await prepare(); if (!body) return false
        dispatched = true; const reply = await send(body); await verify(send, reply)
        await read().catch(() => undefined)
        setStatus(copy('Operation acknowledged and current state verified.'), 'saved')
        return true
      } catch (error) {
        uncertain = dispatched && workspaceWriteUncertain(error)
        setStatus(uncertain ? copy('The outcome is uncertain. Your draft is kept; review the current state before another change.') : copy('The operation was refused. Nothing was retried.'), uncertain ? 'uncertain' : 'failed')
        return false
      } finally { busy = false; sync() }
    }
    const restoreItem = async (item: { id: string; originalPath: string; name: string; sizeBytes: number; deletedAt: string }) => {
      const confirmed = await askDialog?.({ title: copy('Restore from trash'), body: item.originalPath, confirm: copy('Restore file') })
      if (confirmed !== true) return
      await run(async () => ({ op: 'restore', trashId: item.id, overwrite: false }), async (request, reply) => {
        const entry = workspaceEntry(reply)
        const ceiling = entry.kind === 'directory' ? 0o750 : 0o640
        if (entry.kind === 'symlink' || entry.mode <= 0 || (entry.mode & ~ceiling) !== 0) throw new Error('invalid_restore_ack')
        const remaining = workspaceTrashList(await request({ op: 'list-trash' })) as { id: string }[]
        if (remaining.some(value => value.id === item.id)) throw new Error('restore_not_observed')
      }, async request => { workspaceTrashList(await request({ op: 'list-trash' })) })
    }
    const purgeItem = async (item: { id: string; originalPath: string; name: string; sizeBytes: number; deletedAt: string }) => {
      const confirmed = await askDialog?.({ title: copy('Delete for good'), body: item.originalPath + ' — ' + copy('This item will be deleted permanently and cannot be restored.'), confirm: copy('Delete for good'), danger: true })
      if (confirmed !== true) return
      await run(async () => ({ op: 'purge-trash', trashId: item.id, originalPath: item.originalPath, deletedAt: item.deletedAt }), async (request, reply) => {
        const removed = workspaceTrash(reply, item.originalPath)
        if (removed.id !== item.id || removed.deletedAt !== item.deletedAt) throw new Error('invalid_purge_ack')
        if ((workspaceTrashList(await request({ op: 'list-trash' })) as { id: string }[]).some(value => value.id === item.id)) throw new Error('purge_not_observed')
      }, async request => { workspaceTrashList(await request({ op: 'list-trash' })) })
    }
    root.querySelector<HTMLButtonElement>('[data-action="refresh-files"]')?.addEventListener('click', () => { if (eligible() && !busy) void load() })
    root.querySelector<HTMLButtonElement>('[data-action="empty-trash"]')?.addEventListener('click', event => {
      event.stopPropagation()
      if (!eligible() || busy || uncertain) return
      void (async () => {
        const confirmed = await askDialog?.({ title: copy('Empty trash'), body: copy('Trash items will be deleted permanently.'), confirm: copy('Delete permanently'), danger: true })
        if (confirmed !== true) return
        await run(async () => ({ op: 'empty-trash' }), async (request, reply) => {
          if (!workspaceObject(reply) || typeof reply.removed !== 'number' || !Number.isSafeInteger(reply.removed) || reply.removed < 0 || reply.removed > 10000) throw new Error('invalid_empty_trash_ack')
          if ((workspaceTrashList(await request({ op: 'list-trash' })) as { id: string }[]).length) throw new Error('trash_not_empty')
        }, async request => { workspaceTrashList(await request({ op: 'list-trash' })) })
      })()
    })
    sync(); void load()
  })
}

export const FILE_WORKSPACE_CLIENT_BINDING = `(function(askDialog) { const formatClientBytes=${ASCII_BYTES_BINDING};const formatDisplayDateTime=${DISPLAY_DATETIME_BINDING};const WORKSPACE_EDIT_BYTES=${WORKSPACE_EDIT_BYTES};const WORKSPACE_BINARY_BYTES=${WORKSPACE_BINARY_BYTES};${clientTemplate.toString()};${clientTemplateSlot.toString()};${cloneClientTemplate.toString()};${fileSvg.toString()};${fileDescriptor.toString()};${createFileContextMenu.toString()};${createFilePresentation.toString()};${fileWorkspaceTemplates.toString()};${setupCodeEditorIde.toString()};${workspaceObject.toString()};${workspacePath.toString()};${workspaceLeaf.toString()};${workspaceMode.toString()};${workspaceTextBytes.toString()};${workspaceTime.toString()};${workspaceEntry.toString()};${workspaceListing.toString()};${workspaceText.toString()};${workspaceBinary.toString()};${workspaceCharsetLimit.toString()};${workspaceDecoded.toString()};${workspaceWriteUncertain.toString()};${createFileWorkspace.toString()};${workspaceTrash.toString()};${workspaceTrashList.toString()};${workspaceRelocateRefusal.toString()};${workspaceArchiveRefusal.toString()};(${bindFileWorkspace.toString()})(askDialog);(${bindTrashWorkspace.toString()})(askDialog); })`
