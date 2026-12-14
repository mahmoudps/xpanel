import { useCallback } from 'react'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime, formatDuration, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'

export interface BilingualText {
  readonly en: string
  readonly ar: string
}

export function interpolateMsg(template: string, vars?: Record<string, string | number>): string {
  if (!vars) return toAsciiDigits(template)
  const replaced = template.replace(/\{([a-zA-Z0-9_]+)\}/g, (_match, key: string) => {
    const val = vars[key]
    return val === undefined ? `{${key}}` : String(val)
  })
  return toAsciiDigits(replaced)
}

export function useSecurityText() {
  const { locale, dir, t, tPage, tSection } = useI18n()

  const text = useCallback(
    (en: string, ar: string, vars?: Record<string, string | number>): string => {
      const template = locale === 'ar' ? ar : en
      return interpolateMsg(template, vars)
    },
    [locale],
  )

  const formatTs = useCallback(
    (value: string | number | Date | null | undefined): string => {
      if (value === null || value === undefined || value === '') return '—'
      return formatDateTime(value, locale)
    },
    [locale],
  )

  const formatNum = useCallback(
    (value: number, options?: Intl.NumberFormatOptions): string => formatNumber(value, locale, options),
    [locale],
  )

  const formatDur = useCallback(
    (seconds: number): string => formatDuration(seconds, locale),
    [locale],
  )

  return { locale, dir, t, tPage, tSection, text, formatTs, formatNum, formatDur }
}

export function describeApiError(error: unknown, locale: LocaleCode): {
  readonly message: string
  readonly unknownOutcome: boolean
  readonly verificationRequired: boolean
} {
  if (error instanceof ApiError) {
    if (error.unknownOutcome || error.status === 503) {
      return {
        message: toAsciiDigits(
          error.message ||
            (locale === 'ar'
              ? 'لم يكتمل التحقق من النتيجة. راجع حالة الخادم قبل إعادة المحاولة.'
              : 'Outcome verification did not complete. Review current server state before retrying.'),
        ),
        unknownOutcome: true,
        verificationRequired: true,
      }
    }
    return {
      message: toAsciiDigits(error.message),
      unknownOutcome: error.unknownOutcome,
      verificationRequired: error.verificationRequired,
    }
  }
  if (error instanceof Error) {
    return {
      message: toAsciiDigits(error.message),
      unknownOutcome: false,
      verificationRequired: false,
    }
  }
  return {
    message: locale === 'ar' ? 'تعذر إكمال الطلب.' : 'Request could not be completed.',
    unknownOutcome: false,
    verificationRequired: false,
  }
}

export function describeReconcile(status: unknown, locale: LocaleCode): {
  readonly tone: 'ok' | 'warn' | 'bad' | 'info' | 'neutral'
  readonly label: string
} {
  if (status === 'applied' || status === 'requested' || status === 'noop') {
    return {
      tone: 'ok',
      label:
        locale === 'ar'
          ? status === 'noop'
            ? 'متطابق دون تغييرات'
            : 'تم إرسال المزامنة إلى الخادم'
          : status === 'noop'
            ? 'Already converged'
            : 'Host reconciliation requested',
    }
  }
  if (status === 'not_connected') {
    return {
      tone: 'warn',
      label: locale === 'ar' ? 'محفوظ محليًا (وكيل المضيف غير متصل)' : 'Saved (host agent disconnected)',
    }
  }
  if (status === 'failed') {
    return {
      tone: 'bad',
      label: locale === 'ar' ? 'رفض المضيف التطبيق' : 'Host reconciliation failed',
    }
  }
  return {
    tone: 'warn',
    label: locale === 'ar' ? 'يتطلب التحقق من المزامنة' : 'Reconciliation verification required',
  }
}
