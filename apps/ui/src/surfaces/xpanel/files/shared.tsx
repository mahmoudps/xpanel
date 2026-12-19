import { Check, Copy } from 'lucide-react'
import { useMemo, useState, type ReactNode } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Card } from '../../../components/Card.tsx'
import { ErrorState } from '../../../components/ErrorState.tsx'
import { Skeleton, TableSkeleton } from '../../../components/Skeleton.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export type LimitValue = number | 'unlimited'

export interface AccountContextPayload {
  readonly account: {
    readonly id: string
    readonly username: string
    readonly home: string
    readonly primaryDomain: string
    readonly status: string
    readonly shell: string
    readonly contactEmail: string
  }
  readonly plan: {
    readonly id: string
    readonly name: string
    readonly resources: {
      readonly diskMb: LimitValue
    }
  }
  readonly usage: {
    readonly diskBytes: number | null
  } | null
  readonly domains: readonly {
    readonly id: string
    readonly name: string
    readonly kind: string
    readonly docRoot: string
    readonly suspended: boolean
  }[]
}

export const FILE_MAX_EDIT_BYTES = 1024 * 1024
export const FILE_MAX_BINARY_BYTES = 2 * 1024 * 1024
export const FILE_MAX_MODE = 0o640
export const DIR_MAX_MODE = 0o750

export const ARCHIVE_FILE_RE = /\.(?:zip|tar|tar\.gz|tgz|tar\.bz2|tbz2|tar\.zst|tzst)$/i
export const SINGLE_COMPRESSED_RE = /\.(?:zip|tar|tar\.gz|tgz|tar\.bz2|tbz2|tar\.zst|tzst|gz|bz2|zst)$/i
export const IMAGE_FILE_RE = /\.(?:png|jpe?g|gif|webp|ico|bmp|avif)$/i

export function bi(locale: LocaleCode, en: string, ar: string): string {
  return toAsciiDigits(locale === 'ar' ? ar : en)
}

export function useFilePageMeta({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)
  const homeRoute = getDefaultHomeRoute(surface)
  const capabilityState = page.disposition ?? 'verified'

  const breadcrumbs = useMemo(() => {
    if (page.route === homeRoute) {
      return [{ label: pageTitle }]
    }
    return [
      { label: sectionTitle },
      { label: pageTitle },
    ]
  }, [page.route, homeRoute, sectionTitle, pageTitle])

  return { locale, t, pageTitle, sectionTitle, capabilityState, breadcrumbs }
}

export function formatApiError(err: unknown, locale: LocaleCode): {
  readonly message: string
  readonly unknownOutcome: boolean
  readonly hostGated: boolean
  readonly code: string
} {
  if (err instanceof ApiError) {
    return {
      message: toAsciiDigits(err.message),
      unknownOutcome: err.unknownOutcome || err.verificationRequired,
      hostGated: err.hostGated,
      code: err.code,
    }
  }
  if (err instanceof Error && err.message) {
    return {
      message: toAsciiDigits(err.message),
      unknownOutcome: false,
      hostGated: false,
      code: 'ERROR',
    }
  }
  return {
    message: bi(locale, 'The request could not be completed.', 'تعذر إكمال الطلب.'),
    unknownOutcome: false,
    hostGated: false,
    code: 'ERROR',
  }
}

export function normalizeAccountPath(raw: string): string {
  const cleaned = raw.trim().replace(/^\/+/, '').replace(/\/+$/, '')
  if (!cleaned) return ''
  const parts = cleaned.split('/').filter(Boolean)
  if (parts.some(part => part === '.' || part === '..' || part === '.trash') && parts[0] === '.trash') {
    throw new Error('invalid_path')
  }
  if (parts.some(part => part === '.' || part === '..')) {
    throw new Error('invalid_path')
  }
  if (parts[0] === '.trash') {
    throw new Error('invalid_path')
  }
  return parts.join('/')
}

export function parentAccountPath(path: string): string {
  const idx = path.lastIndexOf('/')
  return idx < 0 ? '' : path.slice(0, idx)
}

export function joinAccountPath(dir: string, leaf: string): string {
  const cleanLeaf = leaf.trim().replace(/^\/+/, '').replace(/\/+$/, '')
  return dir ? `${dir}/${cleanLeaf}` : cleanLeaf
}

export function leafName(path: string): string {
  const idx = path.lastIndexOf('/')
  return idx < 0 ? path : path.slice(idx + 1)
}

export function formatOctalMode(mode: number): string {
  return toAsciiDigits(mode.toString(8).padStart(4, '0'))
}

export function parseOctalMode(raw: string, ceiling: number): number | null {
  const trimmed = raw.trim()
  if (!/^0?[0-7]{3}$/.test(trimmed)) return null
  const parsed = Number.parseInt(trimmed, 8)
  if (!Number.isSafeInteger(parsed) || parsed <= 0 || (parsed & ~ceiling) !== 0) return null
  return parsed
}

export function utf8ByteLength(text: string): number {
  return new TextEncoder().encode(text).length
}

/** The editor text as single-byte `charset` bytes, or null when a character falls outside it. */
export function encodeSingleByteText(text: string, charset: 'ISO-8859-1' | 'US-ASCII'): Uint8Array | null {
  const max = charset === 'US-ASCII' ? 0x7f : 0xff
  const out = new Uint8Array(text.length)
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i)
    if (code > max) return null
    out[i] = code
  }
  return out
}

export function bytesToBase64(bytes: Uint8Array): string {
  const chunkSize = 0x8000
  let binary = ''
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, Math.min(i + chunkSize, bytes.length))
    binary += String.fromCharCode(...slice)
  }
  return btoa(binary)
}

export function base64ToBytes(base64: string): Uint8Array {
  const binary = atob(base64)
  const out = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) {
    out[i] = binary.charCodeAt(i)
  }
  return out
}

export function downloadBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = filename
  document.body.append(link)
  link.click()
  link.remove()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export function downloadTextFile(text: string, filename: string, mime = 'text/plain;charset=utf-8'): void {
  downloadBlob(new Blob([text], { type: mime }), filename)
}

const CODE_LANG_MAP: Readonly<Record<string, string>> = {
  '.htaccess': 'APACHE',
  '.htpasswd': 'CONFIG',
  '.env': 'ENV',
  '.gitignore': 'GIT',
  '.user.ini': 'INI',
  '.cpanel.yml': 'YAML',
  php: 'PHP',
  phtml: 'PHP',
  ts: 'TS',
  tsx: 'TSX',
  js: 'JS',
  jsx: 'JSX',
  mjs: 'MJS',
  cjs: 'CJS',
  css: 'CSS',
  scss: 'SCSS',
  html: 'HTML',
  htm: 'HTML',
  svg: 'SVG',
  xml: 'XML',
  json: 'JSON',
  yaml: 'YAML',
  yml: 'YAML',
  sql: 'SQL',
  sh: 'SHELL',
  bash: 'SHELL',
  py: 'PYTHON',
  rb: 'RUBY',
  go: 'GO',
  rs: 'RUST',
  ini: 'INI',
  conf: 'CONF',
  md: 'MARKDOWN',
  txt: 'TEXT',
  log: 'LOG',
  csv: 'CSV',
}

export function detectEditorLanguage(name: string): { readonly lang: string; readonly editable: boolean } {
  const lower = name.toLowerCase()
  if (Object.hasOwn(CODE_LANG_MAP, lower)) {
    return { lang: CODE_LANG_MAP[lower]!, editable: true }
  }
  const dot = lower.lastIndexOf('.')
  const ext = dot > 0 ? lower.slice(dot + 1) : ''
  if (ext && Object.hasOwn(CODE_LANG_MAP, ext)) {
    return { lang: CODE_LANG_MAP[ext]!, editable: true }
  }
  if (ARCHIVE_FILE_RE.test(lower) || SINGLE_COMPRESSED_RE.test(lower)) {
    return { lang: 'ARCHIVE', editable: false }
  }
  if (IMAGE_FILE_RE.test(lower)) {
    return { lang: 'IMAGE', editable: false }
  }
  return { lang: 'TEXT', editable: true }
}

export function CopyValueButton({
  value,
  label,
  locale,
}: {
  readonly value: string
  readonly label?: string
  readonly locale: LocaleCode
}) {
  const [copied, setCopied] = useState(false)

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1800)
    } catch {
      // Clipboard may be unavailable in restricted contexts.
    }
  }

  return (
    <Button
      variant="secondary"
      size="sm"
      leadingIcon={copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
      onClick={() => {
        void handleCopy()
      }}
      aria-label={label ?? bi(locale, 'Copy', 'نسخ')}
    >
      {copied ? bi(locale, 'Copied', 'تم النسخ') : bi(locale, 'Copy', 'نسخ')}
    </Button>
  )
}

export function FilesTableLoading({ rows = 5, columns = 5 }: { readonly rows?: number; readonly columns?: number }) {
  return <TableSkeleton rows={rows} columns={columns} />
}

export function FilesCardLoading({ lines = 4 }: { readonly lines?: number }) {
  return (
    <Card>
      <div className="space-y-4" aria-busy="true">
        <Skeleton heightClass="h-6" widthClass="w-48" />
        <div className="space-y-3">
          {Array.from({ length: lines }, (_, idx) => (
            <Skeleton key={idx} heightClass="h-10" />
          ))}
        </div>
      </div>
    </Card>
  )
}

export function FilesLoadError({
  error,
  onRetry,
}: {
  readonly error: { readonly message: string; readonly unknownOutcome: boolean; readonly hostGated: boolean }
  readonly onRetry: () => void
}) {
  return (
    <ErrorState
      message={error.message}
      unknownOutcome={error.unknownOutcome}
      hostGated={error.hostGated}
      onRetry={onRetry}
    />
  )
}

export function FactRow({
  label,
  value,
  actions,
}: {
  readonly label: string
  readonly value: ReactNode
  readonly actions?: ReactNode
}) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-4 py-3 border-b border-line last:border-b-0">
      <div className="min-w-0 grow basis-40 space-y-2 wrap-anywhere">
        <div className="text-[13px] leading-(--ds-lh-13) font-medium text-text-2">{label}</div>
        <div className="text-[14px] leading-(--ds-lh-14) text-text">{value}</div>
      </div>
      {actions && <div className="flex min-w-0 max-w-full flex-wrap gap-2">{actions}</div>}
    </div>
  )
}
