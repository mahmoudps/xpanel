import { forwardRef, type TextareaHTMLAttributes } from 'react'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime } from '../../../lib/formatters.ts'
import type { LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'
import type { StatusTone } from '../../../components/StatusBadge.tsx'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
}

export function bi(locale: LocaleCode, en: string, ar: string): string {
  return locale === 'ar' ? ar : en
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

export function extractErrorMessage(err: unknown, locale: LocaleCode): {
  readonly message: string
  readonly unknownOutcome: boolean
  readonly code: string | null
} {
  if (err instanceof ApiError) {
    return {
      message: err.message,
      unknownOutcome: err.unknownOutcome || err.verificationRequired,
      code: err.code,
    }
  }
  if (err instanceof Error && err.message) {
    return { message: err.message, unknownOutcome: false, code: null }
  }
  return {
    message: bi(locale, 'The request could not be completed.', 'تعذر إكمال الطلب.'),
    unknownOutcome: false,
    code: null,
  }
}

export function formatTimestamp(value: string | null | undefined, locale: LocaleCode): string {
  if (!value) return '—'
  return formatDateTime(value, locale)
}

export interface TextareaProps extends TextareaHTMLAttributes<HTMLTextAreaElement> {
  readonly technicalLtr?: boolean
}

export const Textarea = forwardRef<HTMLTextAreaElement, TextareaProps>(function Textarea(
  { technicalLtr = false, className = '', dir, ...rest },
  ref,
) {
  const resolvedDir = dir ?? (technicalLtr ? 'ltr' : undefined)
  const baseClass = [
    'ds-input min-h-[112px] py-2',
    technicalLtr ? 'rtl:text-end font-mono text-[13px] leading-[20px]' : '',
    className,
  ]
    .filter(Boolean)
    .join(' ')

  return <textarea ref={ref} dir={resolvedDir} className={baseClass} {...rest} />
})

export type MailxSectionState = 'not-saved' | 'applied' | 'pending' | 'unavailable'
export type MailxHostState = 'connected' | 'not-connected' | 'unverified'

export interface MailxApplicationResult {
  readonly outcome: 'applied' | 'rolled-back' | 'nothing' | 'refused' | 'unknown' | 'not-connected'
  readonly reason?: string
  readonly verificationRequired: boolean
  readonly spam: 'applied' | 'unavailable' | 'not-saved' | 'rolled-back' | null
  readonly mailboxes?: 'applied' | 'unavailable' | 'not-saved' | 'rolled-back' | null
  readonly reconcile?: 'applied' | 'unchanged' | 'failed' | 'unknown' | 'unavailable' | null
  readonly failedCheck?: 'postfix' | 'dovecot' | null
}

export interface MailxSectionResponse<TPolicy> {
  readonly section: string
  readonly saved: boolean
  readonly revision: string
  readonly compositeRevision?: string
  readonly policy: TPolicy
  readonly defaults: TPolicy
  readonly updatedAt: string | null
  readonly updatedBy: string | null
  readonly host: MailxHostState
  readonly observedAt: string | null
  readonly state: MailxSectionState
  readonly engine?: {
    readonly engine: 'rspamd' | 'spamassassin' | null
    readonly units: Record<string, string>
    readonly wiring: 'wired' | 'not-wired' | 'unknown'
  } | null
  readonly geoip?: { readonly installed: boolean; readonly month: string | null }
  readonly choices?: {
    readonly certificates: readonly {
      readonly id: string
      readonly names: readonly string[]
      readonly notAfter: string
    }[]
  }
  readonly application: MailxApplicationResult | null
  readonly stateChanged?: boolean
}

export function mailxStateTone(state: MailxSectionState): StatusTone {
  if (state === 'applied') return 'ok'
  if (state === 'pending') return 'warn'
  if (state === 'not-saved') return 'info'
  return 'neutral'
}

export function mailxStateLabel(state: MailxSectionState, locale: LocaleCode): string {
  switch (state) {
    case 'applied':
      return bi(locale, 'Applied on host', 'مطبّق على الخادم')
    case 'pending':
      return bi(locale, 'Pending apply', 'بانتظار التطبيق')
    case 'not-saved':
      return bi(locale, 'Default (not saved)', 'افتراضي (غير محفوظ)')
    case 'unavailable':
      return bi(locale, 'Host unavailable', 'الخادم غير متاح')
  }
}

export function describeMailxApplication(
  app: MailxApplicationResult | null | undefined,
  locale: LocaleCode,
): { readonly tone: 'ok' | 'warn' | 'bad' | 'info'; readonly title: string; readonly description?: string } {
  if (!app) {
    return {
      tone: 'ok',
      title: bi(locale, 'Policy saved', 'تم حفظ السياسة'),
    }
  }
  switch (app.outcome) {
    case 'applied':
      return {
        tone: 'ok',
        title: bi(locale, 'Saved and applied on host', 'تم الحفظ والتطبيق على الخادم'),
      }
    case 'nothing':
      return {
        tone: 'info',
        title: bi(locale, 'Policy saved (no host changes required)', 'تم حفظ السياسة (لا توجد تغييرات على الخادم)'),
      }
    case 'not-connected':
      return {
        tone: 'warn',
        title: bi(locale, 'Policy saved; host agent not connected', 'تم حفظ السياسة؛ وكيل الخادم غير متصل'),
        description: bi(locale, 'Changes will apply once the host agent reconnects.', 'سيتم تطبيق التغييرات عند اتصال وكيل الخادم.'),
      }
    case 'rolled-back':
      return {
        tone: 'bad',
        title: bi(locale, 'Configuration test failed and was rolled back', 'فشل اختبار الإعدادات وتم التراجع تلقائياً'),
        description: app.failedCheck
          ? bi(locale, `Check failed: ${app.failedCheck}`, `فشل الفحص: ${app.failedCheck}`)
          : undefined,
      }
    case 'refused':
      return {
        tone: 'bad',
        title: bi(locale, 'Host refused mail policy apply', 'رفض الخادم تطبيق سياسة البريد'),
        description: app.reason ?? undefined,
      }
    case 'unknown':
      return {
        tone: 'warn',
        title: bi(locale, 'Apply outcome requires verification', 'تتطلب نتيجة التطبيق التحقق'),
        description: bi(locale, 'Review the mail service state before retrying.', 'راجع حالة خدمة البريد قبل إعادة المحاولة.'),
      }
  }
}
