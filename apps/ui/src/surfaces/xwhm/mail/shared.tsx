import { forwardRef, type TextareaHTMLAttributes } from 'react'
import { ApiError } from '../../../lib/api-client.ts'
import { formatDateTime, formatNumber } from '../../../lib/formatters.ts'
import type { LocaleCode, RoutePageDef, RouteSectionDef, Surface } from '../../../lib/types.ts'
import { getDefaultHomeRoute } from '../../manifests.ts'
import { StatusBadge, type StatusTone } from '../../../components/StatusBadge.tsx'
import { translate } from '../../../lib/i18n.tsx'
import { reasonLabel } from '../../../lib/state-labels.ts'
import './messages.ts'

export interface WorkspacePageProps {
  readonly surface: Surface
  readonly section: RouteSectionDef
  readonly page: RoutePageDef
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
    message: translate(locale, 'common.requestNotCompleted'),
    unknownOutcome: false,
    code: null,
  }
}

export function formatTimestamp(value: string | null | undefined, locale: LocaleCode): string {
  if (!value) return '—'
  return formatDateTime(value, locale)
}

/** The server sent only the first part of a list. Stands in the toolbar of its table. */
export function CutNotice({ shown, locale }: { readonly shown: number; readonly locale: LocaleCode }) {
  return <StatusBadge tone="warn" label={translate(locale, 'xwhmMail.shared.onlyFirstShown', { count: formatNumber(shown, locale) })} />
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
      return translate(locale, 'xwhmMail.shared.appliedHost')
    case 'pending':
      return translate(locale, 'xwhmMail.shared.pendingApply')
    case 'not-saved':
      return translate(locale, 'xwhmMail.shared.defaultNotSaved')
    case 'unavailable':
      return translate(locale, 'xwhmMail.common.hostUnavailable')
  }
}

export function describeMailxApplication(
  app: MailxApplicationResult | null | undefined,
  locale: LocaleCode,
): { readonly tone: 'ok' | 'warn' | 'bad' | 'info'; readonly title: string; readonly description?: string } {
  if (!app) {
    return {
      tone: 'ok',
      title: translate(locale, 'xwhmMail.shared.policySaved'),
    }
  }
  switch (app.outcome) {
    case 'applied':
      return {
        tone: 'ok',
        title: translate(locale, 'xwhmMail.shared.savedAppliedHost'),
      }
    case 'nothing':
      return {
        tone: 'info',
        title: translate(locale, 'xwhmMail.shared.policySavedNoHostChanges'),
      }
    case 'not-connected':
      return {
        tone: 'warn',
        title: translate(locale, 'xwhmMail.shared.policySavedHostAgentNot'),
        description: translate(locale, 'xwhmMail.shared.changesApplyOnceHostAgent'),
      }
    case 'rolled-back':
      return {
        tone: 'bad',
        title: translate(locale, 'xwhmMail.shared.configurationTestFailedRolledBack'),
        description: app.failedCheck
          ? translate(locale, 'xwhmMail.shared.checkFailedFailedcheck', { failedCheck: app.failedCheck })
          : undefined,
      }
    case 'refused':
      return {
        tone: 'bad',
        title: translate(locale, 'xwhmMail.shared.hostRefusedMailPolicyApply'),
        description: reasonLabel(locale, app.reason),
      }
    case 'unknown':
      return {
        tone: 'warn',
        title: translate(locale, 'xwhmMail.shared.applyOutcomeRequiresVerification'),
        description: translate(locale, 'xwhmMail.shared.reviewMailServiceStateBefore'),
      }
  }
}
