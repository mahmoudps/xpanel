import type { ReactNode } from 'react'
import { useMemo } from 'react'
import type { ToastInput } from '../../../components/Toast.tsx'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { partialResult } from '../../../lib/partial-result.ts'
import type { CapabilityState, LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'
import './messages.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

/** A built-in theme has no package name; installed packages carry their own. */
export function builtInThemeLabel(id: string, locale: LocaleCode): string {
  if (id === 'standard') return translate(locale, 'xwhmServer.shared.standardInterface')
  if (id === 'tools-grid') return translate(locale, 'xwhmServer.shared.toolsInterface')
  return id
}

export function buildBreadcrumbs(
  surface: Surface,
  sectionTitle: string,
  pageTitle: string,
  route: string,
): { readonly label: string; readonly to?: string }[] {
  const homeRoute = getDefaultHomeRoute(surface)
  if (route === homeRoute) {
    return [{ label: pageTitle }]
  }
  return [
    { label: sectionTitle },
    { label: pageTitle },
  ]
}

export function usePageIdentity(props: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const pageTitle = tPage(props.surface, props.page.id, props.page.name)
  const sectionTitle = tSection(props.surface, props.section.id, props.section.name)
  const breadcrumbs = useMemo(
    () => buildBreadcrumbs(props.surface, sectionTitle, pageTitle, props.page.route),
    [props.surface, sectionTitle, pageTitle, props.page.route],
  )
  const capabilityState: CapabilityState = props.page.disposition ?? 'verified'
  return { locale, t, pageTitle, sectionTitle, breadcrumbs, capabilityState }
}

export interface ParsedErrorInfo {
  readonly message: string
  readonly unknownOutcome: boolean
  readonly code: string | null
  readonly reason: string | null
}

export function extractErrorInfo(err: unknown, locale: LocaleCode): ParsedErrorInfo {
  if (err instanceof ApiError) {
    return {
      message: toAsciiDigits(err.message),
      unknownOutcome: err.unknownOutcome || err.verificationRequired,
      code: err.code,
      reason: err.reason,
    }
  }
  if (err instanceof Error && err.message) {
    return {
      message: toAsciiDigits(err.message),
      unknownOutcome: false,
      code: null,
      reason: null,
    }
  }
  return {
    message: translate(locale, 'common.requestNotCompleted'),
    unknownOutcome: false,
    code: null,
    reason: null,
  }
}

export function formatTimestamp(value: string | null | undefined, locale: LocaleCode): string {
  if (!value) return '—'
  return formatDateTime(value, locale)
}

export function formatCount(value: number | null | undefined, locale: LocaleCode): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—'
  return formatNumber(value, locale)
}

export function formatReconcileSummary(
  reconcile: Record<string, unknown> | null | undefined,
  locale: LocaleCode,
): string | null {
  if (!reconcile) return null
  const status = typeof reconcile.status === 'string' ? reconcile.status : null
  if (!status) return null
  if (status === 'applied') return translate(locale, 'xwhmServer.shared.configurationAppliedHost')
  if (status === 'noop') return translate(locale, 'xwhmServer.shared.hostConfigurationAlreadySync')
  if (status === 'failed') return translate(locale, 'xwhmServer.shared.hostConfigurationCheckFailed')
  return toAsciiDigits(status)
}

/** What the host made of its saved configuration. */
export interface ReconcileOutcome {
  readonly status: string
  /** The services and folders of single accounts that were passed over. */
  readonly accountUnitFailures?: readonly { readonly unit: string }[]
}

/** The toast of a finished reconciliation or rollback: amber when the host left something out. */
export function reconcileResult(title: string, outcome: ReconcileOutcome, locale: LocaleCode): ToastInput {
  return partialResult(locale, {
    title,
    description: formatReconcileSummary({ status: outcome.status }, locale) ?? undefined,
    failed: (outcome.accountUnitFailures ?? []).map(({ unit }) => unit),
  })
}

export function parseCommaOrLineList(raw: string): string[] {
  return raw
    .split(/[\n,]+/)
    .map(item => item.trim())
    .filter(Boolean)
}

export function readFileAsBase64Chunk(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => {
      const res = reader.result
      if (typeof res !== 'string') {
        reject(new Error('Failed to read chunk'))
        return
      }
      const comma = res.indexOf(',')
      resolve(comma >= 0 ? res.slice(comma + 1) : res)
    }
    reader.onerror = () => reject(reader.error ?? new Error('File read error'))
    reader.readAsDataURL(blob)
  })
}

/** The name of one portable section of the server settings. */
export function sectionLabel(locale: LocaleCode, id: string): string {
  switch (id) {
    case 'tweak-settings': return translate(locale, 'xwhmServer.shared.panelSettings')
    case 'update-preferences': return translate(locale, 'xwhmServer.shared.updatePreferences')
    case 'maintenance-schedule': return translate(locale, 'xwhmServer.common.maintenanceSchedule')
    case 'sign-in-policy': return translate(locale, 'xwhmServer.shared.signinPolicy')
    case 'feature-lists': return translate(locale, 'xwhmServer.shared.featureLists')
    case 'plans': return translate(locale, 'xwhmServer.shared.hostingPlans')
    case 'php-defaults': return translate(locale, 'xwhmServer.shared.phpDefaults')
    case 'web-defaults': return translate(locale, 'xwhmServer.shared.webServerDefaults')
    case 'mail-policy': return translate(locale, 'xwhmServer.shared.mailSpamSettings')
    case 'backup-schedule': return translate(locale, 'xwhmServer.shared.backupScheduleRetention')
    case 'branding': return translate(locale, 'xwhmServer.shared.brandingDefaultTheme')
    default: return id
  }
}

/** The server's recovery key, which opens every encrypted archive; never the key itself. */
export interface RecoveryKeyState {
  readonly fingerprint: string | null
  readonly createdAt: string | null
  readonly savedAt: string | null
}

export const RECOVERY_KEY_PATH = '/api/server/host-tools/backup-recovery'

/** Where an archive, or a panel snapshot in `_control`, is downloaded encrypted. */
export const encryptedArchive = (folder: string, file: string): string =>
  `/api/backups/archives/${encodeURIComponent(folder)}/${encodeURIComponent(file)}`

/** One fact of a `<dl>`: its value under its label. */
export function Fact({ label, value }: { readonly label: string; readonly value: ReactNode }) {
  return (
    <div className="grid content-start gap-2">
      <dt className="text-[13px] text-text-2">{label}</dt>
      <dd className="min-w-0 break-words font-medium">{value}</dd>
    </div>
  )
}
