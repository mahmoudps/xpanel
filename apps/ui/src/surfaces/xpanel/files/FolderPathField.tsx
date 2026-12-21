import { AlertCircle, CheckCircle2, CornerLeftUp, Folder, FolderPlus, FolderSearch, Info, Loader2 } from 'lucide-react'
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { Field } from '../../../components/Field.tsx'
import { Input } from '../../../components/Input.tsx'
import { ApiError, apiPost } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import type { FileEntry } from './FileManagerPage.tsx'
import { bi, DIR_MAX_MODE, formatApiError, leafName, normalizeAccountPath, parentAccountPath } from './shared.tsx'

const MAX_ROWS = 100

export type FolderState = 'checking' | 'folder' | 'missing' | 'no-parent' | 'file' | 'link' | 'invalid' | 'unknown'

/** What the account holds at `path`. `children` is filled for a folder, `siblings` for every path but the home. */
export interface FolderCheck {
  readonly path: string
  readonly state: FolderState
  readonly children: readonly FileEntry[]
  readonly siblings: readonly FileEntry[]
}

/** `folder`: it must exist. `new`: the name must be free. `any`: missing folders on the path are created. */
export type FolderExpectation = 'folder' | 'new' | 'any'

type ReadFolder = (path: string) => Promise<readonly FileEntry[] | null>

const nothing = { children: [], siblings: [] } as const

export async function checkFolder(path: string, read: ReadFolder): Promise<FolderCheck> {
  let siblings: readonly FileEntry[] = []
  if (path) {
    const above = await read(parentAccountPath(path))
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

export function folderAccepted(state: FolderState, expect: FolderExpectation): boolean {
  // An unanswered check never blocks: the server repeats it when the change is sent.
  if (state === 'checking' || state === 'unknown') return true
  return expect === 'any' ? ['folder', 'missing', 'no-parent'].includes(state) : state === (expect === 'new' ? 'missing' : 'folder')
}

/** The folders inside an existing path, then the folders beside it that the typed name matches. */
export function folderSuggestions(check: FolderCheck): readonly string[] {
  const typed = leafName(check.path).toLowerCase()
  const rank = (name: string) => (name.toLowerCase().startsWith(typed) ? 0 : 1)
  const hidden = (name: string) => (name.startsWith('.') ? 1 : 0)
  const folders = (list: readonly FileEntry[]) =>
    list.filter(item => item.kind === 'directory').sort((a, b) => hidden(a.name) - hidden(b.name) || a.name.localeCompare(b.name))
  const beside = folders(check.siblings)
    .filter(item => item.path !== check.path && (check.state === 'folder' ? rank(item.name) === 0 : item.name.toLowerCase().includes(typed)))
    .sort((a, b) => rank(a.name) - rank(b.name))
  return [...folders(check.children), ...beside].map(item => item.path)
}

/** A pasted absolute path inside the account home becomes the path the server takes. */
export function withoutHome(raw: string, home: string): string {
  const base = home.replace(/\/+$/, '')
  if (!base) return raw
  const text = raw.trimStart()
  return text === base ? '' : text.startsWith(`${base}/`) ? text.slice(base.length + 1) : raw
}

function statusText(locale: LocaleCode, state: FolderState, path: string, expect: FolderExpectation): string {
  if (state === 'checking') return bi(locale, 'Checking the folder', 'جارٍ التحقق من المجلد')
  if (state === 'unknown') return bi(locale, 'The folder could not be checked now', 'تعذّر التحقق من المجلد الآن')
  if (state === 'invalid') return bi(locale, 'Enter a path inside the account, without . or ..', 'أدخل مساراً داخل الحساب من دون . أو ..')
  if (state === 'no-parent') {
    return expect === 'any'
      ? bi(locale, 'These folders will be created', 'ستُنشأ هذه المجلدات')
      : bi(locale, 'The folder above this one does not exist', 'المجلد الذي فوقه غير موجود')
  }
  if (expect === 'new') {
    return state === 'missing'
      ? bi(locale, 'This name is free', 'هذا الاسم متاح')
      : path
        ? bi(locale, 'This name is already used; add a new one', 'هذا الاسم مستخدم؛ أضف اسماً جديداً')
        : bi(locale, 'Choose a folder, then add a new name', 'اختر مجلداً ثم أضف اسماً جديداً')
  }
  if (state === 'missing') {
    return expect === 'any'
      ? bi(locale, 'This folder will be created', 'سيُنشأ هذا المجلد')
      : bi(locale, 'This folder does not exist', 'هذا المجلد غير موجود')
  }
  if (state === 'file') return bi(locale, 'This is a file, not a folder', 'هذا ملف وليس مجلداً')
  if (state === 'link') return bi(locale, 'This is a link; choose the folder it points to', 'هذا رابط؛ اختر المجلد الذي يشير إليه')
  return path ? bi(locale, 'This folder exists', 'هذا المجلد موجود') : bi(locale, 'Account home folder', 'المجلد الرئيسي للحساب')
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
  /** Shows the folders from the start instead of after typing or Browse. */
  readonly browsing?: boolean
  /** Why this existing folder cannot be used here; it replaces the confirmation. */
  readonly problem?: string | null
  readonly onCheck?: (check: FolderCheck) => void
}

/** An account folder: typed with live suggestions, or picked from the folders that exist, and checked on the server. */
export function FolderPathField({
  label, value, onChange, expect = 'folder', hint, required, disabled = false, home, account, autoFocus, placeholder = 'public_html',
  browsing = false, problem, onCheck,
}: FolderPathFieldProps) {
  const { locale } = useI18n()
  const { principal, me } = useAuth()
  const username = account ?? principal?.username ?? ''
  const endpoint = `/api/accounts/${encodeURIComponent(username)}/files`
  // Without the file manager the server refuses every listing; the field is then a plain path.
  // An administrator's own feature list does not apply to the account it acts for.
  const readable = Boolean(username) && (account !== undefined || !me?.disabledFeatures?.includes('file-manager'))
  const [open, setOpen] = useState(browsing)
  const [active, setActive] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)
  const listId = useId()
  const statusId = useId()
  const activeRow = useRef<HTMLButtonElement>(null)

  let path: string | null = null
  try {
    path = normalizeAccountPath(value)
  } catch {
    // Shown as the `invalid` state.
  }
  const [settled, setSettled] = useState(path)
  useEffect(() => {
    const timer = window.setTimeout(() => setSettled(path), 200)
    return () => window.clearTimeout(timer)
  }, [path])

  const { data, loading, error, reload } = useLiveResource(
    async signal => readable && settled !== null
      ? checkFolder(settled, async dir => {
          try {
            return (await apiPost<{ entries: readonly FileEntry[] }>(endpoint, { op: 'list', path: dir, showHidden: true }, { signal })).entries
          } catch (err) {
            if (err instanceof ApiError && err.code === 'NOT_FOUND') return null
            throw err
          }
        })
      : null,
    { topics: ['state', 'job'], deps: [readable, endpoint, settled] },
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
  const known = current ? folderSuggestions(current)
    : data && path ? folderSuggestions(data).filter(item => item.toLowerCase().includes(path.toLowerCase()))
    : []
  const rows = known.slice(0, MAX_ROWS)
  const up = path ? parentAccountPath(path) : null
  const options = up === null ? rows : [up, ...rows]
  // Only where the folder must exist: elsewhere Enter would replace a new name with an existing folder.
  const first = expect === 'folder' && state === 'missing' ? rows[0] ?? null : null
  const chosen = active !== null && options.includes(active) ? active : first
  const shown = open && readable && !disabled

  useLayoutEffect(() => {
    if (shown) activeRow.current?.scrollIntoView({ block: 'nearest' })
  }, [shown, chosen])

  const edit = (next: string) => {
    setActive(null)
    setCreateError(null)
    onChange(withoutHome(next, home || `/home/${username}`))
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

  const message = createError ?? (problem && state === 'folder' ? problem : statusText(locale, state, path ?? '', expect))
  const neutral = state === 'checking' || state === 'unknown' || (expect === 'new' && !path)
  const Icon = state === 'checking' ? Loader2 : neutral ? Info : accepted && !createError ? CheckCircle2 : AlertCircle
  const tone = neutral ? 'text-muted' : accepted && !createError ? 'text-ok' : 'text-bad'

  return (
    <Field label={label} hint={hint} required={required}>
      {({ id, describedBy }) => (
        <>
          <div className="flex min-w-0 items-stretch gap-2">
            <Input
              id={id}
              value={value}
              disabled={disabled}
              onChange={event => {
                edit(event.target.value)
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
                  edit(chosen)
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
              placeholder={placeholder}
              technicalLtr
              autoFocus={autoFocus}
              data-dialog-initial={autoFocus || undefined}
              className="flex-1"
            />
            {readable && (
              <Button
                iconOnly
                disabled={disabled}
                aria-label={bi(locale, 'Browse folders', 'تصفّح المجلدات')}
                title={bi(locale, 'Browse folders', 'تصفّح المجلدات')}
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
                <Icon className={`mt-0.5 size-4 shrink-0 ${state === 'checking' ? 'motion-safe:animate-spin' : ''}`} aria-hidden="true" />
                <span className="min-w-0 wrap-anywhere">{message}</span>
              </p>
              {state === 'missing' && expect === 'folder' && !disabled && (
                <Button size="sm" loading={creating} leadingIcon={<FolderPlus className="size-3.5" />} onClick={() => { void createFolder() }}>
                  {bi(locale, 'Create folder', 'إنشاء المجلد')}
                </Button>
              )}
            </div>
          )}
          {readable && (
            <div hidden={!shown} className="min-w-0 rounded-control border border-line">
              <ul
                id={listId}
                role="listbox"
                aria-label={bi(locale, 'Folders', 'المجلدات')}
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
                      onClick={() => edit(option)}
                      className={`flex min-h-11 w-full min-w-0 cursor-pointer items-center gap-2 rounded-control px-3 py-2 text-start text-[13px] leading-(--ds-lh-13) sm:min-h-9 ${
                        option === chosen ? 'bg-accent-soft text-accent ring-2 ring-inset ring-focus' : 'text-text hover:bg-subtle'
                      }`}
                    >
                      {index === 0 && up !== null ? (
                        <>
                          <CornerLeftUp className="size-4 shrink-0 rtl:-scale-x-100" aria-hidden="true" />
                          <span>{bi(locale, 'Parent folder', 'المجلد الأعلى')}</span>
                        </>
                      ) : (
                        <>
                          <Folder className="size-4 shrink-0 text-accent" aria-hidden="true" />
                          <Bdi className="min-w-0 font-mono wrap-anywhere">{option}</Bdi>
                        </>
                      )}
                    </button>
                  </li>
                ))}
              </ul>
              {(rows.length === 0 && current) || known.length > rows.length ? (
                <p className="px-3 pb-3 text-[13px] leading-(--ds-lh-13) text-muted">
                  {known.length > rows.length
                    ? bi(
                        locale,
                        `${formatNumber(known.length - rows.length, locale)} more folders; type to narrow the list`,
                        `مجلدات أخرى: ${formatNumber(known.length - rows.length, locale)}؛ اكتب لتضييق القائمة`,
                      )
                    : bi(locale, 'No folders here', 'لا توجد مجلدات هنا')}
                </p>
              ) : null}
            </div>
          )}
        </>
      )}
    </Field>
  )
}
