import { useMemo } from 'react'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { CapabilityState, LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export function bi(locale: LocaleCode, en: string, ar: string): string {
  return toAsciiDigits(locale === 'ar' ? ar : en)
}

/** A built-in theme has no package name; installed packages carry their own. */
export function builtInThemeLabel(id: string, locale: LocaleCode): string {
  if (id === 'standard') return bi(locale, 'Standard interface', 'الواجهة القياسية')
  if (id === 'tools-grid') return bi(locale, 'Tools interface', 'واجهة الأدوات')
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
    message: bi(locale, 'The request could not be completed.', 'تعذر إكمال الطلب.'),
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
  if (status === 'applied') return bi(locale, 'Configuration applied to host.', 'تم تطبيق الإعدادات على الخادم.')
  if (status === 'noop') return bi(locale, 'Host configuration is already in sync.', 'إعدادات الخادم متطابقة بالفعل.')
  if (status === 'failed') return bi(locale, 'Host configuration check failed.', 'فشل التحقق من إعدادات الخادم.')
  return toAsciiDigits(status)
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
    case 'tweak-settings': return bi(locale, 'Panel settings', 'إعدادات اللوحة')
    case 'update-preferences': return bi(locale, 'Update preferences', 'تفضيلات التحديث')
    case 'maintenance-schedule': return bi(locale, 'Maintenance schedule', 'جدول الصيانة')
    case 'sign-in-policy': return bi(locale, 'Sign-in policy', 'سياسة تسجيل الدخول')
    case 'feature-lists': return bi(locale, 'Feature lists', 'قوائم الميزات')
    case 'plans': return bi(locale, 'Hosting plans', 'خطط الاستضافة')
    case 'php-defaults': return bi(locale, 'PHP defaults', 'إعدادات PHP الافتراضية')
    case 'web-defaults': return bi(locale, 'Web server defaults', 'إعدادات خادم الويب الافتراضية')
    case 'mail-policy': return bi(locale, 'Mail and spam settings', 'إعدادات البريد والبريد المزعج')
    case 'backup-schedule': return bi(locale, 'Backup schedule and retention', 'جدول النسخ الاحتياطي ومدة الاحتفاظ')
    case 'branding': return bi(locale, 'Branding and default theme', 'الهوية البصرية والسمة الافتراضية')
    default: return id
  }
}
