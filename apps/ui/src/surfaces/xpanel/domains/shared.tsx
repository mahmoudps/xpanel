import { Check, Copy } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button, Field, useToast, type BreadcrumbItem, type ButtonSize, type ButtonVariant } from '../../../components/index.ts'
import { ApiError } from '../../../lib/api-client.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import type { DomainKind, SiteType, WorkspacePageProps } from './types.ts'
import './messages.ts'

export function useDomainHeader({ surface, section, page }: WorkspacePageProps) {
  const { tPage, tSection } = useI18n()
  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const breadcrumbs = useMemo<readonly BreadcrumbItem[]>(() => [
    { label: sectionTitle },
    { label: pageTitle },
  ], [sectionTitle, pageTitle])

  return {
    pageTitle,
    sectionTitle,
    breadcrumbs,
  }
}

export const DOMAIN_KIND_LABELS: Readonly<Record<DomainKind, string>> = {
  primary: 'xpanelDomains.domains.kindPrimary',
  addon: 'xpanelDomains.domains.kindAddon',
  subdomain: 'xpanelDomains.domains.kindSubdomain',
  alias: 'xpanelDomains.domains.kindAlias',
}

export const SITE_TYPE_LABELS: Readonly<Record<SiteType, string>> = {
  php: 'xpanelDomains.domains.siteTypePhp',
  static: 'xpanelDomains.domains.siteTypeStatic',
  proxy: 'xpanelDomains.reverseProxy.modeProxy',
  node: 'xpanelDomains.domains.siteTypeNode',
  python: 'xpanelDomains.domains.siteTypePython',
}

export interface ParsedApiError {
  readonly message: string
  readonly unknownOutcome: boolean
  readonly fieldErrors: Readonly<Record<string, string>>
}

export function parseApiError(error: unknown, fallbackMessage: string): ParsedApiError {
  if (error instanceof ApiError) {
    const fieldErrors: Record<string, string> = {}
    for (const item of error.fields) {
      if (item.field) {
        fieldErrors[item.field] = item.message || error.message
      }
    }
    return {
      message: error.message || fallbackMessage,
      unknownOutcome: error.unknownOutcome || error.verificationRequired,
      fieldErrors,
    }
  }
  if (error instanceof Error) {
    return {
      message: error.message || fallbackMessage,
      unknownOutcome: false,
      fieldErrors: {},
    }
  }
  return {
    message: fallbackMessage,
    unknownOutcome: false,
    fieldErrors: {},
  }
}

export function CopyTextButton({ value, label, what, variant = 'secondary', size = 'sm' }: {
  readonly value: string
  readonly label?: string
  /** What is copied, for a screen reader, where several such buttons stand together. */
  readonly what?: string
  readonly variant?: ButtonVariant
  readonly size?: ButtonSize
}) {
  const { t } = useI18n()
  const { pushToast } = useToast()
  const [copied, setCopied] = useState(false)

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(true)
      pushToast({ title: t('xpanelDomains.common.copied'), tone: 'ok', durationMs: 2500 })
      window.setTimeout(() => setCopied(false), 1800)
    } catch {
      pushToast({ title: t('xpanelDomains.common.saveFailed'), tone: 'warn' })
    }
  }

  return (
    <Button
      variant={variant}
      size={size}
      aria-label={what && `${t(copied ? 'xpanelDomains.common.copied' : 'xpanelDomains.common.copy')} ${what}`}
      leadingIcon={copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
      onClick={() => {
        void handleCopy()
      }}
    >
      {label ?? (copied ? t('xpanelDomains.common.copied') : t('xpanelDomains.common.copy'))}
    </Button>
  )
}

export interface TextareaFieldProps {
  readonly label: string
  readonly value: string
  readonly onChange: (next: string) => void
  readonly hint?: string
  readonly error?: string | null
  readonly rows?: number
  readonly placeholder?: string
  readonly disabled?: boolean
  readonly required?: boolean
  readonly technicalLtr?: boolean
  readonly maxLength?: number
}

export function TextareaField({
  label,
  value,
  onChange,
  hint,
  error,
  rows = 4,
  placeholder,
  disabled = false,
  required = false,
  technicalLtr = false,
  maxLength,
}: TextareaFieldProps) {
  return (
    <Field label={label} hint={hint} error={error} required={required}>
      {({ id, describedBy, invalid }) => (
        <textarea
          id={id}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          rows={rows}
          placeholder={placeholder}
          disabled={disabled}
          required={required}
          maxLength={maxLength}
          dir={technicalLtr ? 'ltr' : undefined}
          spellCheck={technicalLtr ? false : undefined}
          aria-describedby={describedBy}
          aria-invalid={invalid || undefined}
          className={`ds-input min-h-[88px] resize-y ${technicalLtr ? 'font-mono rtl:text-end' : ''}`.trim()}
        />
      )}
    </Field>
  )
}
