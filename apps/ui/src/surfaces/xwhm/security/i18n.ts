import { useCallback } from 'react'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime, formatDuration, formatNumber, toAsciiDigits } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import type { LocaleCode } from '../../../lib/types.ts'
import './messages.ts'

export function useSecurityText() {
  const { locale, dir, t, tPage, tSection } = useI18n()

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

  return { locale, dir, t, tPage, tSection, formatTs, formatNum, formatDur }
}

export function describeApiError(error: unknown, locale: LocaleCode): {
  readonly message: string
  readonly unknownOutcome: boolean
  readonly verificationRequired: boolean
} {
  if (error instanceof ApiError) {
    if (error.unknownOutcome || error.status === 503) {
      return {
        message: error.message
          ? toAsciiDigits(error.message)
          : translate(locale, 'xwhmSecurity.i18n.outcomeVerificationDidNotComplete'),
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
    message: translate(locale, 'xwhmSecurity.i18n.requestCouldNotCompleted'),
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
      label: translate(locale, status === 'noop'
        ? 'xwhmSecurity.i18n.alreadyConverged'
        : 'xwhmSecurity.i18n.hostReconciliationRequested'),
    }
  }
  if (status === 'not_connected') {
    return {
      tone: 'warn',
      label: translate(locale, 'xwhmSecurity.i18n.savedHostAgentDisconnected'),
    }
  }
  if (status === 'failed') {
    return {
      tone: 'bad',
      label: translate(locale, 'xwhmSecurity.i18n.hostReconciliationFailed'),
    }
  }
  return {
    tone: 'warn',
    label: translate(locale, 'xwhmSecurity.i18n.reconciliationVerificationRequired'),
  }
}
