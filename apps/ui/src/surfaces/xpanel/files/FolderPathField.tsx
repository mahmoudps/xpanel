import { AlertCircle, CheckCircle2, CornerLeftUp, File, Folder, FolderPlus, FolderSearch, Info, Loader2 } from 'lucide-react'
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { ApiError, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import type { FileEntry, FolderView } from './FileManagerPage.tsx'
import { DIR_MAX_MODE, formatApiError, joinAccountPath, leafName, normalizeAccountPath, parentAccountPath } from './shared.tsx'
import { readableName } from '../../../lib/file-names.ts'
import './messages.ts'

const MAX_ROWS = 100

export type FolderState = 'checking' | 'folder' | 'missing' | 'no-parent' | 'file' | 'link' | 'invalid' | 'unknown'

/** One listed item: what a folder check reads of each entry. */
export type PathEntry = Pick<FileEntry, 'name' | 'path' | 'kind'>

/** What the account holds at `path`. `children` is filled for a folder, `siblings` for every path but the home. */
export interface FolderCheck {
  readonly path: string
  readonly state: FolderState
  readonly children: readonly PathEntry[]
  readonly siblings: readonly PathEntry[]
}

/** `folder`: it must exist. `new`: the name must be free. `any`: missing folders on the path are created.
 *  `file`: an existing file. */
export type FolderExpectation = 'folder' | 'new' | 'any' | 'file'

/** The items of a folder; of one with more than an answer carries, its first ones or those that hold `name`. */
type ReadFolder = (path: string, name?: string) => Promise<readonly PathEntry[] | null>

/** The entries for `name` in a folder of any size: whole when it fits one answer, a search for the name otherwise. */
export async function readFolder(
  browse: (search: string) => Promise<Omit<FolderView, 'entries'> & { readonly entries: readonly PathEntry[] }>, name?: string,
): Promise<readonly PathEntry[]> {
  const view = await browse('')
  if (!view.paged || !name) return view.entries
  const found = await browse(name)
  if (found.total > found.entries.length && !found.entries.some(item => item.name === name)) {
    throw new Error('too many names in this folder hold the one asked for')
  }
  return found.entries
}

const nothing = { children: [], siblings: [] } as const

export async function checkFolder(path: string, read: ReadFolder): Promise<FolderCheck> {
  let siblings: readonly PathEntry[] = []
  if (path) {
    const above = await read(parentAccountPath(path), leafName(path))
    if (!above) return { path, state: 'no-parent', ...nothing }
    siblings = above
    const entry = above.find(item => item.name === leafName(path))
    if (entry?.kind !== 'directory') {
      return { path, state: !entry ? 'missing' : entry.kind === 'file' ? 'file' : 'link', children: [], siblings }
    }
  }
  const children = await read(path)
  return children ? { path, state: 'folder', children, siblings } : { path, state: 'missing', children: [], siblings }
}

/** What the folder of an FTP login does with links; `null` when the server does not say. */
export function ftpFolderHint(locale: LocaleCode, followsLinks: boolean | null): string {
  if (followsLinks === null) return translate(locale, 'xpanelFiles.common.relativeAccountHome')
  return followsLinks
    ? translate(locale, 'xpanelFiles.common.ftpFolderFollowsLinks')
    : translate(locale, 'xpanelFiles.common.ftpFolderRefusesLinks')
}

export function folderAccepted(state: FolderState, expect: FolderExpectation): boolean {
  // An unanswered check never blocks: the server repeats it when the change is sent.
  if (state === 'checking' || state === 'unknown') return true
  if (expect === 'any') return ['folder', 'missing', 'no-parent'].includes(state)
  return state === (expect === 'new' ? 'missing' : expect === 'file' ? 'file' : 'folder')
}

/** The folders inside an existing path, then the folders beside it that the typed name matches;
 *  with `files`, the files among them after the folders. */
export function folderSuggestions(check: FolderCheck, files = false): readonly string[] {
  const typed = leafName(check.path).toLowerCase()
  const rank = (name: string) => (name.toLowerCase().startsWith(typed) ? 0 : 1)
  const hidden = (name: string) => (name.startsWith('.') ? 1 : 0)
  const order = (item: PathEntry) => (item.kind === 'directory' ? 0 : 1)
  const folders = (list: readonly PathEntry[]) =>
    list.filter(item => item.kind === 'directory' || (files && item.kind === 'file'))
      .sort((a, b) => order(a) - order(b) || hidden(a.name) - hidden(b.name) || a.name.localeCompare(b.name))
  const beside = folders(check.siblings)
    .filter(item => item.path !== check.path && (check.state === 'folder' ? rank(item.name) === 0 : item.name.toLowerCase().includes(typed)))
    .sort((a, b) => order(a) - order(b) || rank(a.name) - rank(b.name))
  return [...folders(check.children), ...beside].map(item => item.path)
}

/** A pasted absolute path inside the account home becomes the path the server takes. */
export function withoutHome(raw: string, home: string): string {
  const base = home.replace(/\/+$/, '')
  if (!base) return raw
  const text = raw.trimStart()
  return text === base ? '' : text.startsWith(`${base}/`) ? text.slice(base.length + 1) : raw
}

/** What a field's value is relative to: an account folder (`base`, '' for the home) or, for a server
 *  path, the server root. A rooted value starts with `/`. */
export interface PathScope {
  readonly base: string
  readonly rooted: boolean
}

/** The account path, or the server path without its leading `/`, that a value names; null when the
 *  value is not a path of this scope. */
export function scopedPath(value: string, scope: PathScope): string | null {
  if (scope.rooted && value.trim() && !value.trimStart().startsWith('/')) return null
  try {
    const rel = normalizeAccountPath(value)
    return rel ? joinAccountPath(scope.base, rel) : scope.base
  } catch {
    return null
  }
}

/** The value a scoped path is written as. */
export function scopedValue(path: string, scope: PathScope): string {
  const rel = !scope.base ? path : path === scope.base ? '' : path.slice(scope.base.length + 1)
  return scope.rooted ? `/${rel}` : rel
}

type Translate = (key: string, vars?: Record<string, string | number>) => string

function statusText(
  locale: LocaleCode, t: Translate, state: FolderState, path: string, expect: FolderExpectation, server: boolean, top: boolean,
): string {
  const file = expect === 'file'
  if (state === 'checking') return file ? t('xpanelFiles.pathField.checkingFile') : translate(locale, 'xpanelFiles.folderPathField.checkingFolder')
  if (state === 'unknown') return translate(locale, 'xpanelFiles.folderPathField.folderCouldNotCheckedNow')
  if (state === 'invalid') {
    return server ? t('xpanelFiles.pathField.serverInvalid') : translate(locale, 'xpanelFiles.folderPathField.enterPathInsideAccountWithout')
  }
  if (state === 'no-parent') {
    return expect === 'any'
      ? translate(locale, 'xpanelFiles.folderPathField.foldersCreated')
      : translate(locale, 'xpanelFiles.folderPathField.folderAboveOneDoesNot')
  }
  if (file) {
    if (state === 'file') return t('xpanelFiles.pathField.fileExists')
    if (state === 'missing') return t('xpanelFiles.pathField.fileMissing')
    if (state === 'link') return t('xpanelFiles.pathField.linkToFile')
    return t('xpanelFiles.pathField.folderNotFile')
  }
  if (expect === 'new') {
    return state === 'missing'
      ? translate(locale, 'xpanelFiles.folderPathField.nameFree')
      : !top
        ? translate(locale, 'xpanelFiles.folderPathField.nameAlreadyUsedAddNew')
        : translate(locale, 'xpanelFiles.folderPathField.chooseFolderAddNewName')
  }
  if (state === 'missing') {
    return expect === 'any'
      ? translate(locale, 'xpanelFiles.folderPathField.folderCreated')
      : translate(locale, 'xpanelFiles.folderPathField.folderDoesNotExist')
  }
  if (state === 'file') return translate(locale, 'xpanelFiles.folderPathField.fileNotFolder')
  if (state === 'link') return translate(locale, 'xpanelFiles.folderPathField.linkChooseFolderPoints')
  if (!top) return translate(locale, 'xpanelFiles.folderPathField.folderExists')
  return server ? t('xpanelFiles.pathField.serverRoot') : path ? t('xpanelFiles.pathField.siteRoot') : translate(locale, 'xpanelFiles.folderPathField.accountHomeFolder')
}

export interface FolderPathFieldProps {
  readonly label: string
  readonly value: string
  readonly onChange: (value: string) => void
  readonly expect?: FolderExpectation
  readonly hint?: string
  readonly required?: boolean
  readonly disabled?: boolean
  /** The account home when it is known, so a pasted absolute path is understood. */
  readonly home?: string
  /** The username whose folders are read, when an administrator acts for that account; the signed-in account otherwise. */
  readonly account?: string
  readonly autoFocus?: boolean
  readonly placeholder?: string
  /** What an empty value stands for, when that is not the top folder. */
  readonly emptyNote?: string
  /** Shows the folders from the start instead of after typing or Browse. */
  readonly browsing?: boolean
  /** Why this existing folder cannot be used here; it replaces the confirmation. */
  readonly problem?: string | null
  readonly onCheck?: (check: FolderCheck) => void
  /** The account folder a site serves, when the value is relative to it rather than to the home. */
  readonly siteRoot?: string
  /** The value is written with a leading `/`, as a site's own URL paths are. */
  readonly rooted?: boolean
  /** An absolute path on the server, listed through root's directory reads. */
  readonly server?: boolean
}

/** An account folder or file, or a server path for root: typed with live suggestions, or picked from
 *  what exists, and checked on the server. */
export function FolderPathField({
  label, value, onChange, expect = 'folder', hint, required, disabled = false, home, account, autoFocus, placeholder, emptyNote,
  browsing = false, problem, onCheck, siteRoot, rooted = false, server = false,
}: FolderPathFieldProps) {
  const { locale, t } = useI18n()
  const { principal, me } = useAuth()
  const username = account ?? principal?.username ?? ''
  const endpoint = `/api/accounts/${encodeURIComponent(username)}/files`
  const scope: PathScope = {
    base: server || !siteRoot ? '' : scopedPath(withoutHome(siteRoot, home || `/home/${username}`), { base: '', rooted: false }) ?? '',
    rooted: server || rooted,
  }
  // Without the file manager the server refuses every listing; the field is then a plain path.
  // An administrator's own feature list does not apply to the account it acts for.
  const readable = server
    ? principal?.kind === 'root'
    : Boolean(username) && (account !== undefined || !me?.disabledFeatures?.includes('file-manager'))
  const files = expect === 'file'
  const [open, setOpen] = useState(browsing)
  const [active, setActive] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)
  const listId = useId()
  const statusId = useId()
  const activeRow = useRef<HTMLButtonElement>(null)

  // null is shown as the `invalid` state.
  const path = scopedPath(value, scope)
  const top = path === scope.base
  const [settled, setSettled] = useState(path)
  useEffect(() => {
    const timer = window.setTimeout(() => setSettled(path), 200)
    return () => window.clearTimeout(timer)
  }, [path])

  const { data, loading, error, reload } = useLiveResource(
    async signal => readable && settled !== null
      ? checkFolder(settled, async (dir, name) => {
          try {
            if (!server) {
              return await readFolder(search => apiPost<FolderView>(
                endpoint, { op: 'browse', path: dir, showHidden: true, search, page: 1, pageSize: 100 }, { signal },
              ), name)
            }
            const listed = await apiGet<{ entries: readonly PathEntry[] }>(
              `/api/server/host-tools/directories?path=${encodeURIComponent(`/${dir}`)}`, { signal },
            )
            return listed.entries.map(entry => ({ ...entry, path: entry.path.slice(1) }))
          } catch (err) {
            if (err instanceof ApiError && err.code === 'NOT_FOUND') return null
            throw err
          }
        })
      : null,
    { topics: ['state', 'job'], deps: [readable, server, endpoint, settled] },
  )
  const current = data?.path === path ? data : null
  const state: FolderState = path === null ? 'invalid'
    : current ? current.state
    : path !== settled || loading || !error ? 'checking'
    : 'unknown'
  const accepted = folderAccepted(state, expect) && !problem

  const reported = useRef(onCheck)
  reported.current = onCheck
  useEffect(() => {
    if (readable) reported.current?.(current ?? { path: path ?? '', state, ...nothing })
  }, [readable, current, path, state])

  // While a new path is checked, the last folders stay and narrow to what is typed.
  const inScope = (item: string) => !scope.base || item.startsWith(`${scope.base}/`)
  const known = (current ? folderSuggestions(current, files)
    : data && path ? folderSuggestions(data, files).filter(item => item.toLowerCase().includes(path.toLowerCase()))
    : []).filter(inScope)
  const fileRows = new Set([...(data?.children ?? []), ...(data?.siblings ?? [])].filter(item => item.kind === 'file').map(item => item.path))
  const rows = known.slice(0, MAX_ROWS)
  const up = path !== null && !top ? parentAccountPath(path) : null
  const options = up === null ? rows : [up, ...rows]
  // Only where the folder must exist: elsewhere Enter would replace a new name with an existing folder.
  const first = expect === 'folder' && state === 'missing' ? rows[0] ?? null : null
  const chosen = active !== null && options.includes(active) ? active : first
  const shown = open && readable && !disabled

  useLayoutEffect(() => {
    if (shown) activeRow.current?.scrollIntoView({ block: 'nearest' })
  }, [shown, chosen])

  const choose = (next: string) => {
    setActive(null)
    setCreateError(null)
    onChange(scopedValue(next, scope))
  }
  // A pasted absolute path inside the account becomes the value this field takes.
  const type = (raw: string) => {
    setActive(null)
    setCreateError(null)
    if (server) return onChange(raw)
    const inner = withoutHome(raw, home || `/home/${username}`)
    const pasted = inner !== raw ? scopedPath(inner, { base: '', rooted: false }) : null
    onChange(pasted !== null && (pasted === scope.base || inScope(pasted)) ? scopedValue(pasted, scope) : inner)
  }

  const createFolder = async () => {
    if (creating || !path) return
    setCreating(true)
    setCreateError(null)
    try {
      await apiPost(endpoint, { op: 'mkdir', path, mode: DIR_MAX_MODE })
      await reload()
    } catch (err) {
      setCreateError(formatApiError(err, locale).message)
    } finally {
      setCreating(false)
    }
  }

  const empty = emptyNote !== undefined && !value.trim()
  const message = createError
    ?? (empty ? emptyNote : null)
    ?? (problem && state === (files ? 'file' : 'folder') ? problem : statusText(locale, t, state, path ?? '', expect, server, top))
  const neutral = empty || state === 'checking' || state === 'unknown' || (expect === 'new' && top)
  const Icon = state === 'checking' && !empty ? Loader2 : neutral ? Info : accepted && !createError ? CheckCircle2 : AlertCircle
  const tone = neutral ? 'text-muted' : accepted && !createError ? 'text-ok' : 'text-bad'

  return (
    <Field label={label} hint={hint} required={required}
      problem={!readable ? problem : neutral || (accepted && !createError) ? null : message}>
      {({ id, describedBy, invalid }) => (
        <>
          <div className="flex min-w-0 items-stretch gap-2">
            <Input
              id={id}
              value={value}
              disabled={disabled}
              onChange={event => {
                type(event.target.value)
                setOpen(true)
              }}
              onKeyDown={event => {
                if (!readable || event.nativeEvent.isComposing || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
                if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                  event.preventDefault()
                  if (!shown) return setOpen(true)
                  if (options.length === 0) return
                  const step = event.key === 'ArrowDown' ? 1 : -1
                  const from = chosen === null ? (step === 1 ? -1 : 0) : options.indexOf(chosen)
                  setActive(options[(from + step + options.length) % options.length]!)
                } else if ((event.key === 'Enter' || event.key === 'Tab') && shown && chosen !== null) {
                  event.preventDefault()
                  choose(chosen)
                } else if (event.key === 'Escape' && shown) {
                  setOpen(false)
                }
              }}
              aria-describedby={[describedBy, readable && statusId].filter(Boolean).join(' ') || undefined}
              aria-invalid={readable && !neutral && !accepted ? true : undefined}
              {...(readable && {
                role: 'combobox',
                'aria-autocomplete': 'list' as const,
                'aria-expanded': shown,
                'aria-controls': listId,
                'aria-activedescendant': shown && chosen !== null ? `${listId}-${options.indexOf(chosen)}` : undefined,
              })}
              autoComplete="off"
              placeholder={placeholder ?? (server ? '/srv' : 'public_html')}
              technicalLtr
              autoFocus={autoFocus}
              data-dialog-initial={autoFocus || undefined}
              className="flex-1"
            />
            {readable && (
              <Button
                iconOnly
                disabled={disabled}
                aria-label={files ? t('xpanelFiles.pathField.browseFiles') : translate(locale, 'xpanelFiles.folderPathField.browseFolders')}
                title={files ? t('xpanelFiles.pathField.browseFiles') : translate(locale, 'xpanelFiles.folderPathField.browseFolders')}
                aria-expanded={shown}
                aria-controls={listId}
                onClick={() => setOpen(!shown)}
              >
                <FolderSearch className="size-4" aria-hidden="true" />
              </Button>
            )}
          </div>
          {readable && (
            <div className="flex min-h-9 min-w-0 flex-wrap items-center gap-2">
              <p id={statusId} role="status" className={`flex min-w-0 flex-1 items-start gap-2 text-[13px] leading-(--ds-lh-13) ${tone}`}>
                {/* The field shows the refusal itself once it was left or sent. */}
                {!invalid && <>
                  <Icon className={`mt-0.5 size-4 shrink-0 ${Icon === Loader2 ? 'motion-safe:animate-spin' : ''}`} aria-hidden="true" />
                  <span className="min-w-0 wrap-anywhere">{message}</span>
                </>}
              </p>
              {state === 'missing' && expect === 'folder' && !server && !disabled && (
                <Button size="sm" loading={creating} leadingIcon={<FolderPlus className="size-3.5" />} onClick={() => { void createFolder() }}>
                  {translate(locale, 'xpanelFiles.folderPathField.createFolder')}
                </Button>
              )}
            </div>
          )}
          {readable && (
            <div hidden={!shown} className="min-w-0 rounded-control border border-line">
              <ul
                id={listId}
                role="listbox"
                aria-label={files ? t('xpanelFiles.pathField.filesAndFolders') : translate(locale, 'xpanelFiles.common.folders')}
                className="max-h-56 list-none space-y-1 overflow-y-auto overscroll-contain p-2"
              >
                {options.map((option, index) => (
                  <li key={index === 0 && up !== null ? 'up' : option} role="none">
                    <button
                      ref={option === chosen ? activeRow : undefined}
                      id={`${listId}-${index}`}
                      type="button"
                      role="option"
                      tabIndex={-1}
                      aria-selected={option === chosen}
                      onMouseDown={event => event.preventDefault()}
                      onClick={() => choose(option)}
                      className={`flex min-h-11 w-full min-w-0 cursor-pointer items-center gap-2 rounded-control px-3 py-2 text-start text-[13px] leading-(--ds-lh-13) sm:min-h-9 ${
                        option === chosen ? 'bg-accent-soft text-accent ring-2 ring-inset ring-focus' : 'text-text hover:bg-subtle'
                      }`}
                    >
                      {index === 0 && up !== null ? (
                        <>
                          <CornerLeftUp className="size-4 shrink-0 rtl:-scale-x-100" aria-hidden="true" />
                          <span>{translate(locale, 'xpanelFiles.folderPathField.parentFolder')}</span>
                        </>
                      ) : (
                        <>
                          {fileRows.has(option)
                            ? <File className="size-4 shrink-0 text-text-2" aria-hidden="true" />
                            : <Folder className="size-4 shrink-0 text-accent" aria-hidden="true" />}
                          <Bdi className="min-w-0 font-mono wrap-anywhere">{readableName(scopedValue(option, scope) || option)}</Bdi>
                        </>
                      )}
                    </button>
                  </li>
                ))}
              </ul>
              {(rows.length === 0 && current) || known.length > rows.length ? (
                <p className="px-3 pb-3 text-[13px] leading-(--ds-lh-13) text-muted">
                  {known.length > rows.length
                    ? files
                      ? t('xpanelFiles.pathField.moreItems', { count: formatNumber(known.length - rows.length, locale) })
                      : translate(locale, 'xpanelFiles.folderPathField.knowncountMoreFoldersTypeNarrow', { knownCount: formatNumber(known.length - rows.length, locale) })
                    : files ? t('xpanelFiles.pathField.nothingHere') : translate(locale, 'xpanelFiles.folderPathField.noFoldersHere')}
                </p>
              ) : null}
            </div>
          )}
        </>
      )}
    </Field>
  )
}
