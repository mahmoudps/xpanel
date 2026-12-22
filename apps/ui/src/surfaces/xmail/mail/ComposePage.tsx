import {
  CheckCircle2,
  CircleAlert,
  FileText,
  ListChecks,
  Paperclip,
  RotateCcw,
  Save,
  Send,
  Trash2,
  X,
} from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from 'react'
import { useLocation, useNavigate } from 'react-router'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  Column,
  Columns,
  ConfirmDialog,
  ErrorState,
  Field,
  Input,
  PageHeader,
  ScrollRegion,
  Select,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { formatMailBytes, formatMailCount } from './i18n-mail.ts'
import {
  encodeAttachmentFile,
  fetchComposeDraft,
  fetchMailIdentities,
  fetchWebmailContext,
  isUncertainApiError,
  MAIL_ATTACHMENT_LIMITS,
  resolveIdentityRevision,
  saveMailDraft,
  sendMailMessage,
  type SendMessagePayload,
} from './mail-api.ts'
import type {
  ComposeAttachmentPayload,
  DraftIdentity,
  MailIdentityRecord,
  MailRuleSummary,
  WebmailContextPayload,
  WorkspacePageProps,
} from './types.ts'
import './messages.ts'

const EMAIL_RE = /^(?!-)[a-z0-9._+-]{1,64}@[a-z0-9][a-z0-9.-]*\.[a-z]{2,}$/i
const MAILBOX_OPTION_VALUE = '__mailbox__'

/** The first condition of a filter in the words the server keeps. */
function ruleSummary({ conditions: [first] }: MailRuleSummary): string {
  return first ? [first.headerName || first.field, first.comparator, first.value].join(' ') : ''
}

interface RecipientChip {
  readonly id: string
  readonly name: string
  readonly address: string
  readonly valid: boolean
}

type Address = Pick<RecipientChip, 'address' | 'valid'>

interface ComposeFields {
  readonly to: readonly Address[]
  readonly cc: readonly Address[]
  readonly bcc: readonly Address[]
  readonly subject: string
  readonly text: string
  readonly attachments: readonly ComposeAttachmentPayload[]
  readonly identity: { readonly id: string; readonly computedRevision: string } | null
  readonly requestReadReceipt: boolean
}

function requestBytes(payload: SendMessagePayload): number {
  return new TextEncoder().encode(JSON.stringify(payload)).byteLength
}

// Use the same envelope and text for the checklist, size meter, draft and submission.
export function prepareMessage(fields: ComposeFields, limit: number) {
  const { to, cc, bcc, identity, attachments } = fields
  const addresses = (items: readonly Address[]) => items.map(item => item.address).join(', ')
  const payload: SendMessagePayload = {
    to: addresses(to),
    cc: addresses(cc),
    bcc: addresses(bcc),
    subject: fields.subject.trim(),
    text: fields.text,
    ...(identity ? { identityId: identity.id, expectedIdentityRevision: identity.computedRevision } : {}),
    ...(attachments.length ? { attachments } : {}),
    ...(fields.requestReadReceipt ? { requestReadReceipt: true } : {}),
  }
  const bytes = requestBytes(payload)
  const recipients = [...to, ...cc, ...bcc]
  const checks = [
    { label: 'checkRecipients', error: !recipients.length ? 'validationNoRecipient'
      : recipients.some(item => !item.valid) ? 'validationInvalidRecipient'
        : recipients.length > 100 ? 'validationTooManyRecipients' : null },
    { label: 'checkSubject', error: payload.subject ? null : 'validationNoSubject' },
    { label: 'checkBody', error: payload.text.trim() ? null : 'validationNoBody' },
    { label: 'checkSize', error: bytes <= limit ? null : 'attachmentRequestTooLarge' },
  ] as const
  const visible = new Set([...to, ...cc].map(item => item.address))
  const privacy = bcc.some(item => visible.has(item.address)) ? 'checkDuplicate'
    : visible.size > 1 || (visible.size === 1 && bcc.length > 0) ? 'checkVisibility' : null
  return { payload, bytes, checks, privacy } as const
}

function parseAddressToken(raw: string): { name: string; address: string; valid: boolean } | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  const angleMatch = /^(.*)<([^>]+)>$/.exec(trimmed)
  const name = angleMatch ? angleMatch[1]!.trim().replace(/^"|"$/g, '') : ''
  const address = (angleMatch ? angleMatch[2]! : trimmed).trim().toLowerCase()
  return {
    name,
    address,
    valid: address.length <= 254 && EMAIL_RE.test(address),
  }
}

function splitRecipientString(raw: string): RecipientChip[] {
  const parts: string[] = []
  let current = ''
  let inQuotes = false
  let inAngle = false
  for (const ch of raw) {
    if (ch === '"') inQuotes = !inQuotes
    else if (!inQuotes && ch === '<') inAngle = true
    else if (!inQuotes && ch === '>') inAngle = false
    if ((ch === ',' || ch === ';') && !inQuotes && !inAngle) {
      if (current.trim()) parts.push(current.trim())
      current = ''
      continue
    }
    current += ch
  }
  if (current.trim()) parts.push(current.trim())

  const chips: RecipientChip[] = []
  for (const part of parts) {
    const parsed = parseAddressToken(part)
    if (!parsed) continue
    chips.push({
      id: `${parsed.address}-${Math.random().toString(36).slice(2, 8)}`,
      ...parsed,
    })
  }
  return chips
}

interface RecipientFieldProps {
  readonly id: string
  readonly label: string
  readonly chips: readonly RecipientChip[]
  readonly inputValue: string
  readonly onInputChange: (next: string) => void
  readonly onAddTokens: (raw: string) => void
  readonly onRemoveChip: (id: string) => void
  readonly onRemoveLast: () => void
  readonly placeholder: string
  readonly invalidMark: string
  readonly removeLabelFor: (addr: string) => string
  readonly disabled?: boolean
}

function RecipientField({
  id,
  label,
  chips,
  inputValue,
  onInputChange,
  onAddTokens,
  onRemoveChip,
  onRemoveLast,
  placeholder,
  invalidMark,
  removeLabelFor,
  disabled = false,
}: RecipientFieldProps) {
  const { locale } = useI18n()
  const invalid = chips.some(chip => !chip.valid)
  const addTyped = () => {
    if (!inputValue.trim()) return
    onAddTokens(inputValue)
    onInputChange('')
  }
  return (
    <div className="ds-field">
      <label htmlFor={id} className="text-[14px] leading-[22px] font-medium text-text">
        {label}
      </label>
      <div className={`rounded-control border ${invalid ? 'border-bad' : 'border-line-strong'} bg-surface px-3 py-1 flex flex-wrap items-center gap-2 min-h-11 focus-within:outline-2 focus-within:outline-focus`}>
        {chips.map(chip => (
          <span
            key={chip.id}
            className={`inline-flex flex-wrap max-w-full wrap-anywhere items-center gap-1.5 rounded-control border px-2.5 py-0.5 text-[13px] leading-[20px] ${
              chip.valid
                ? 'border-line bg-subtle text-text'
                : 'border-bad-line bg-bad-soft text-bad'
            }`}
          >
            {chip.name && <span className="font-medium">{chip.name}</span>}
            <span className="font-mono text-[12px]">
              <Bdi>{chip.name ? `<${chip.address}>` : chip.address}</Bdi>
            </span>
            {!chip.valid && <span className="text-[12px] font-semibold">({invalidMark})</span>}
            <button
              type="button"
              disabled={disabled}
              onClick={() => onRemoveChip(chip.id)}
              aria-label={removeLabelFor(chip.address)}
              className="inline-flex items-center justify-center size-11 sm:size-6 rounded-pill text-muted hover:text-text cursor-pointer"
            >
              <X className="size-3.5" aria-hidden="true" />
            </button>
          </span>
        ))}
        <input
          id={id}
          type="text"
          dir="ltr"
          inputMode="email"
          autoComplete="off"
          autoCorrect="off"
          autoCapitalize="off"
          spellCheck={false}
          aria-invalid={invalid || undefined}
          aria-describedby={id === 'compose-to' ? 'compose-address-help' : undefined}
          disabled={disabled}
          value={inputValue}
          placeholder={placeholder}
          onChange={(e) => {
            const val = e.target.value
            if (/[,;]/.test(val)) {
              onAddTokens(val)
              onInputChange('')
            } else {
              onInputChange(val)
            }
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return
            if (e.key === 'Enter') {
              e.preventDefault()
              addTyped()
            } else if (e.key === 'Backspace' && !inputValue) {
              onRemoveLast()
            }
          }}
          onBlur={() => {
            // The new address makes the field taller, and a button pressed right now would move away before the press ends.
            if (document.querySelector('button:active, a:active')) window.addEventListener('mouseup', () => window.setTimeout(addTyped), { once: true })
            else addTyped()
          }}
          className="min-w-0 grow basis-44 self-stretch min-h-9 sm:min-h-8 bg-transparent text-[16px] sm:text-[14px] text-text outline-none font-mono placeholder:text-muted"
        />
      </div>
      {id === 'compose-to' && (
        <p id="compose-address-help" className="text-[13px] leading-(--ds-lh-13) text-text-2">{translate(locale, 'xmailMail.recipientsHint')}</p>
      )}
    </div>
  )
}

export function ComposePage(props: WorkspacePageProps) {
  const location = useLocation()
  // A new compose navigation must never inherit recipients or opt-in from another message.
  return <MessageEditor key={location.key} {...props} />
}

function MessageEditor({ surface, section, page }: WorkspacePageProps) {
  const { locale, t, tPage, tSection } = useI18n()
  const { mailbox: authMailbox } = useAuth()
  const { pushToast } = useToast()
  const location = useLocation()
  const navigate = useNavigate()

  const pageTitle = tPage(surface, page.id, page.name)
  const sectionTitle = tSection(surface, section.id, section.name)

  const searchParams = useMemo(() => new URLSearchParams(location.search), [location.search])
  const replyMode = useMemo(() => {
    const mode = searchParams.get('mode')
    if (mode === 'reply' || mode === 'reply-all' || mode === 'forward') return mode
    return null
  }, [searchParams])
  const replyUid = useMemo(() => {
    const raw = searchParams.get('uid')
    return raw && /^[1-9]\d*$/.test(raw) ? Number(raw) : null
  }, [searchParams])
  const replyFolder = searchParams.get('folder') || 'INBOX'
  const queryTo = searchParams.get('to') || ''

  const [loadingInit, setLoadingInit] = useState<boolean>(true)
  const [initError, setInitError] = useState<string | null>(null)
  const [contextData, setContextData] = useState<WebmailContextPayload | null>(null)
  const [identities, setIdentities] = useState<readonly (MailIdentityRecord & { computedRevision: string })[]>([])
  const [selectedIdentityId, setSelectedIdentityId] = useState<string>(MAILBOX_OPTION_VALUE)
  const [ruleQuery, setRuleQuery] = useState('')
  const shownRules = (contextData?.sieveRules ?? []).filter(rule =>
    `${rule.name ?? ''} ${ruleSummary(rule)}`.toLowerCase().includes(ruleQuery.trim().toLowerCase()))

  const [toChips, setToChips] = useState<RecipientChip[]>(() => (queryTo ? splitRecipientString(queryTo) : []))
  const [ccChips, setCcChips] = useState<RecipientChip[]>([])
  const [bccChips, setBccChips] = useState<RecipientChip[]>([])
  const [toInput, setToInput] = useState('')
  const [ccInput, setCcInput] = useState('')
  const [bccInput, setBccInput] = useState('')
  const [showCcBcc, setShowCcBcc] = useState(false)

  const [subject, setSubject] = useState('')
  const [bodyText, setBodyText] = useState('')
  const [requestReadReceipt, setRequestReadReceipt] = useState(false)
  const [showChecks, setShowChecks] = useState(false)
  const [readingFiles, setReadingFiles] = useState(false)
  const [attachments, setAttachments] = useState<readonly ComposeAttachmentPayload[]>([])
  const [attachmentNotice, setAttachmentNotice] = useState<string | null>(null)

  const [validationError, setValidationError] = useState<string | null>(null)
  const [sending, setSending] = useState(false)
  const [savingDraft, setSavingDraft] = useState(false)
  const [sendUncertain, setSendUncertain] = useState(false)
  const [savedDraft, setSavedDraft] = useState<DraftIdentity | null>(null)
  const [draftNote, setDraftNote] = useState<string | null>(null)
  const [discardOpen, setDiscardOpen] = useState(false)
  const busy = sending || savingDraft || readingFiles

  const fileInputRef = useRef<HTMLInputElement | null>(null)
  const validationRef = useRef<HTMLDivElement>(null)
  const subjectRef = useRef<HTMLInputElement>(null)
  const bodyRef = useRef<HTMLTextAreaElement>(null)
  const activeMailbox = contextData?.mailbox || authMailbox || ''

  const loadComposeContext = useCallback(async () => {
    setLoadingInit(true)
    setInitError(null)
    try {
      const [ctx, idRes, draftRes] = await Promise.all([
        fetchWebmailContext(locale),
        // Writing goes on from the mailbox's own address without the identities.
        fetchMailIdentities().catch((err: unknown) => {
          pushToast({ title: translate(locale, 'xmailMail.identitiesUnread'), description: err instanceof Error ? err.message : undefined, tone: 'warn' })
          return { identities: [] }
        }),
        replyMode && replyUid
          ? fetchComposeDraft({ mode: replyMode, uid: replyUid, folder: replyFolder })
          : Promise.resolve(null),
      ])

      setContextData(ctx)
      const enriched = await Promise.all(
        (idRes.identities ?? []).map(async (item) => ({
          ...item,
          computedRevision: await resolveIdentityRevision(item),
        })),
      )
      setIdentities(enriched)

      const preferredId = ctx.preferences?.replyIdentityId
      const defaultIdentity =
        (preferredId ? enriched.find(item => item.id === preferredId) : undefined) ??
        enriched.find(item => item.isDefault)
      if (defaultIdentity) {
        setSelectedIdentityId(defaultIdentity.id)
      }

      if (draftRes) {
        const d = draftRes.composeDraft
        setToChips(splitRecipientString(d.to))
        const ccList = splitRecipientString(d.cc)
        setCcChips(ccList)
        if (ccList.length > 0) setShowCcBcc(true)
        setSubject(d.subject)
        const signatureSuffix =
          defaultIdentity?.textSignature ? `\n\n-- \n${defaultIdentity.textSignature}` : ''
        setBodyText(signatureSuffix ? `${signatureSuffix}${d.body}` : d.body)
      } else if (defaultIdentity?.textSignature && !bodyText) {
        setBodyText(`\n\n-- \n${defaultIdentity.textSignature}`)
      }
    } catch (err) {
      setInitError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
    } finally {
      setLoadingInit(false)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [locale, pushToast, replyFolder, replyMode, replyUid, t])

  useEffect(() => {
    // MessageEditor is keyed by navigation. A language change must not reinitialize a reply.
    void loadComposeContext()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const selectedIdentity = useMemo(
    () => identities.find(item => item.id === selectedIdentityId) ?? null,
    [identities, selectedIdentityId],
  )

  const appendChips = (
    setter: Dispatch<SetStateAction<RecipientChip[]>>,
    raw: string,
  ) => {
    const added = splitRecipientString(raw)
    if (added.length === 0) return
    setter((prev) => {
      const existing = new Set(prev.map(item => item.address))
      const unique = added.filter(item => !existing.has(item.address))
      return [...prev, ...unique]
    })
  }

  const attachmentDecodedBytes = useMemo(
    () => attachments.reduce((sum, item) => sum + Math.floor((item.contentBase64.length * 3) / 4), 0),
    [attachments],
  )

  const effectiveRequestLimit = useMemo(() => {
    const serverBytes = contextData?.identitySizeBytes
    if (typeof serverBytes === 'number' && Number.isSafeInteger(serverBytes) && serverBytes > 0) {
      return Math.min(MAIL_ATTACHMENT_LIMITS.maxRequestBytes, serverBytes)
    }
    return MAIL_ATTACHMENT_LIMITS.maxRequestBytes
  }, [contextData?.identitySizeBytes])

  const { payload, bytes: estimatedPayloadBytes, checks, privacy } = useMemo(() => prepareMessage({
    to: [...toChips, ...splitRecipientString(toInput)],
    cc: [...ccChips, ...splitRecipientString(ccInput)],
    bcc: [...bccChips, ...splitRecipientString(bccInput)],
    subject,
    text: bodyText,
    attachments,
    identity: selectedIdentity,
    requestReadReceipt,
  }, effectiveRequestLimit), [
    toChips, toInput, ccChips, ccInput, bccChips, bccInput, subject, bodyText,
    attachments, selectedIdentity, requestReadReceipt, effectiveRequestLimit,
  ])

  const payloadPct = Math.min(100, Math.round((estimatedPayloadBytes / effectiveRequestLimit) * 100))

  const handleFilesSelected = async (files: FileList | null) => {
    if (busy || !files || files.length === 0) return
    setAttachmentNotice(null)
    const list = Array.from(files)
    if (attachments.length + list.length > MAIL_ATTACHMENT_LIMITS.maxFiles) {
      setAttachmentNotice(translate(locale, 'xmailMail.attachmentTooMany'))
      return
    }
    let pendingBytes = attachmentDecodedBytes
    for (const file of list) {
      pendingBytes += file.size
      if (pendingBytes > MAIL_ATTACHMENT_LIMITS.maxDecodedBytes) {
        setAttachmentNotice(translate(locale, 'xmailMail.attachmentTooLarge'))
        return
      }
    }
    setReadingFiles(true)
    try {
      const encoded = await Promise.all(list.map(encodeAttachmentFile))
      const nextList = [...attachments, ...encoded]
      const totalRequest = requestBytes({ ...payload, attachments: nextList })
      if (totalRequest > MAIL_ATTACHMENT_LIMITS.maxRequestBytes) {
        setAttachmentNotice(translate(locale, 'xmailMail.attachmentRequestTooLarge'))
        return
      }
      setAttachments(nextList)
    } catch {
      setAttachmentNotice(translate(locale, 'xmailMail.attachmentReadError'))
    } finally {
      setReadingFiles(false)
    }
  }

  const handleInsertSignature = () => {
    if (!selectedIdentity?.textSignature) return
    const sig = `-- \n${selectedIdentity.textSignature}`
    setBodyText((prev) => (prev.trimEnd() ? `${prev.trimEnd()}\n\n${sig}` : sig))
    pushToast({ title: translate(locale, 'xmailMail.signatureInserted'), tone: 'info' })
  }

  const handleSaveDraft = async () => {
    if (busy || loadingInit || initError) return
    const draft = {
      ...payload,
      ...(savedDraft
        ? {
            expectedDraft: {
              uid: savedDraft.uid,
              uidValidity: savedDraft.uidValidity,
              revision: savedDraft.revision,
            },
          }
        : {}),
    }

    if (
      !payload.to &&
      !payload.cc &&
      !payload.bcc &&
      !payload.subject &&
      !payload.text.trim() &&
      attachments.length === 0
    ) {
      setValidationError(translate(locale, 'xmailMail.validationNoBody'))
      return
    }
    if (requestBytes(draft) > MAIL_ATTACHMENT_LIMITS.maxRequestBytes) {
      setValidationError(translate(locale, 'xmailMail.attachmentRequestTooLarge'))
      return
    }

    setValidationError(null)
    setSavingDraft(true)
    try {
      const res = await saveMailDraft(draft)
      setSavedDraft(res.draft)
      const msg = res.reviewRequired
        ? translate(locale, 'xmailMail.draftSavedPartial')
        : translate(locale, 'xmailMail.draftSavedOk')
      setDraftNote(msg)
      pushToast({
        title: translate(locale, 'xmailMail.draftSavedStatus'),
        description: msg,
        tone: res.reviewRequired ? 'warn' : 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('states.actionFailed', { action: t('xmailMail.saveDraft') }),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setSavingDraft(false)
    }
  }

  const handleSend = async () => {
    if (busy || loadingInit || initError || sendUncertain) return
    const error = checks.find(check => check.error)?.error
    if (error) {
      setValidationError(translate(locale, `xmailMail.${error}`))
      const target = error === 'validationNoSubject' ? subjectRef.current
        : error === 'validationNoBody' ? bodyRef.current
          : error === 'attachmentRequestTooLarge' ? null
            : document.querySelector<HTMLInputElement>('.ds-form input[inputmode="email"][aria-invalid="true"]')
              ?? document.getElementById('compose-to')
      window.requestAnimationFrame(() => (target ?? validationRef.current)?.focus())
      return
    }

    setValidationError(null)
    setSending(true)
    try {
      const res = await sendMailMessage(payload)
      if (!res?.messageId || typeof res.savedToSent !== 'boolean') {
        setSendUncertain(true)
        setValidationError(translate(locale, 'xmailMail.sendUncertainWarning'))
        return
      }
      pushToast({
        title: translate(locale, 'xmailMail.sendAcceptedTitle'),
        description: res.savedToSent
          ? translate(locale, 'xmailMail.sendAcceptedSaved')
          : translate(locale, 'xmailMail.sendAcceptedNoSent'),
        tone: 'ok',
      })
      setToChips([])
      setCcChips([])
      setBccChips([])
      setToInput('')
      setCcInput('')
      setBccInput('')
      setSubject('')
      setBodyText('')
      setRequestReadReceipt(false)
      setShowChecks(false)
      setAttachments([])
      setSavedDraft(null)
      setDraftNote(null)
      void navigate('/mail/inbox')
    } catch (err) {
      if (isUncertainApiError(err)) {
        setSendUncertain(true)
        setValidationError(translate(locale, 'xmailMail.sendUncertainWarning'))
      } else {
        setValidationError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
      }
    } finally {
      setSending(false)
    }
  }

  const hasUnsavedChanges =
    Boolean(payload.to || payload.cc || payload.bcc) ||
    Boolean(subject.trim()) ||
    Boolean(bodyText.trim()) ||
    attachments.length > 0

  const leaveEditor = () => {
    if (hasUnsavedChanges) setDiscardOpen(true)
    else void navigate('/mail/inbox')
  }

  const modeBadgeLabel =
    replyMode === 'reply'
      ? translate(locale, 'xmailMail.composeTitleReply')
      : replyMode === 'reply-all'
        ? translate(locale, 'xmailMail.composeTitleReplyAll')
        : replyMode === 'forward'
          ? translate(locale, 'xmailMail.composeTitleForward')
          : savedDraft
            ? translate(locale, 'xmailMail.draftSavedStatus')
            : undefined

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={[{ label: sectionTitle }, { label: pageTitle }]}
        statusPill={
          sendUncertain ? (
            <StatusBadge tone="warn" label={t('states.unknownOutcomeTitle')} />
          ) : modeBadgeLabel ? (
            <StatusBadge tone={savedDraft ? 'ok' : 'info'} label={modeBadgeLabel} />
          ) : undefined
        }
        primaryAction={{
          label: sending ? translate(locale, 'xmailMail.sending') : translate(locale, 'xmailMail.send'),
          icon: <Send className="size-4" />,
          disabled: loadingInit || Boolean(initError) || busy || sendUncertain,
          onClick: () => void handleSend(),
        }}
        secondaryActions={[
          {
            id: 'save-draft',
            label: translate(locale, 'xmailMail.saveDraft'),
            icon: <Save className="size-4" />,
            disabled: loadingInit || Boolean(initError) || busy,
            onSelect: () => void handleSaveDraft(),
          },
          {
            id: 'discard',
            label: translate(locale, 'xmailMail.discard'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            disabled: busy,
            onSelect: leaveEditor,
          },
          {
            id: 'back-inbox',
            label: translate(locale, 'xmailMail.backToInbox'),
            icon: <RotateCcw className="size-4" />,
            disabled: busy,
            onSelect: leaveEditor,
          },
        ]}
      />

      {initError ? <ErrorState message={initError} onRetry={loadComposeContext} /> : loadingInit ? (
        <div aria-busy="true">
          <Columns split="8:4">
            <Card className="space-y-4">
              <Skeleton heightClass="h-10" />
              <Skeleton heightClass="h-10" />
              <Skeleton heightClass="h-64" />
            </Card>
            <Card className="space-y-4">
              <Skeleton heightClass="h-6" widthClass="w-1/2" />
              <Skeleton heightClass="h-32" />
            </Card>
          </Columns>
        </div>
      ) : (
        <Columns split="8:4">
          {/* Primary Composer Card */}
          <Card>
            <CardHeader
              title={
                replyMode === 'reply'
                  ? translate(locale, 'xmailMail.composeTitleReply')
                  : replyMode === 'reply-all'
                    ? translate(locale, 'xmailMail.composeTitleReplyAll')
                    : replyMode === 'forward'
                      ? translate(locale, 'xmailMail.composeTitleForward')
                      : translate(locale, 'xmailMail.composeTitleNew')
              }
              subtitle={draftNote ?? undefined}
              actions={
                !showCcBcc ? (
                  <Button variant="ghost" size="sm" onClick={() => {
                    setShowCcBcc(true)
                    window.requestAnimationFrame(() => document.getElementById('compose-cc')?.focus())
                  }}>
                    {translate(locale, 'xmailMail.showCcBcc')}
                  </Button>
                ) : undefined
              }
            />
            <CardBody>
              <form
                className="ds-form"
                onSubmit={(e) => {
                  e.preventDefault()
                  void handleSend()
                }}
              >
                {(validationError || sendUncertain) && (
                  <div ref={validationRef} tabIndex={-1} className="rounded-card">
                    <ErrorState
                      unknownOutcome={sendUncertain}
                      message={validationError ?? translate(locale, 'xmailMail.sendUncertainWarning')}
                    />
                  </div>
                )}

                <div className="grid grid-cols-1 sm:grid-cols-[minmax(0,1fr)_auto] gap-4 items-end">
                  <Field label={translate(locale, 'xmailMail.composeFrom')}>
                    {({ id, describedBy }) => (
                      <Select
                        id={id}
                        disabled={busy}
                        ariaDescribedBy={describedBy}
                        value={selectedIdentityId}
                        onValueChange={setSelectedIdentityId}
                        options={[
                          {
                            value: MAILBOX_OPTION_VALUE,
                            label: translate(locale, 'xmailMail.mailboxAddressOption', {
                              address: activeMailbox || '—',
                            }),
                          },
                          ...identities.map(item => ({
                            value: item.id,
                            label: `${item.displayName} <${item.email}>`,
                          })),
                        ]}
                      />
                    )}
                  </Field>
                  {selectedIdentity?.textSignature && (
                    <Button
                      variant="secondary"
                      size="md"
                      leadingIcon={<FileText className="size-4" />}
                      disabled={busy}
                      onClick={handleInsertSignature}
                    >
                      {translate(locale, 'xmailMail.insertSignature')}
                    </Button>
                  )}
                </div>

                <RecipientField
                  id="compose-to"
                  label={translate(locale, 'xmailMail.recipientsTo')}
                  chips={toChips}
                  inputValue={toInput}
                  onInputChange={setToInput}
                  onAddTokens={(raw) => appendChips(setToChips, raw)}
                  onRemoveChip={(chipId) => setToChips(prev => prev.filter(c => c.id !== chipId))}
                  onRemoveLast={() => setToChips(prev => prev.slice(0, -1))}
                  placeholder={translate(locale, 'xmailMail.recipientPlaceholder')}
                  invalidMark={translate(locale, 'xmailMail.invalidAddressMark')}
                  removeLabelFor={(addr) => translate(locale, 'xmailMail.removeRecipient', { address: addr })}
                  disabled={busy}
                />

                {showCcBcc && (
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    <RecipientField
                      id="compose-cc"
                      label={translate(locale, 'xmailMail.recipientsCc')}
                      chips={ccChips}
                      inputValue={ccInput}
                      onInputChange={setCcInput}
                      onAddTokens={(raw) => appendChips(setCcChips, raw)}
                      onRemoveChip={(chipId) => setCcChips(prev => prev.filter(c => c.id !== chipId))}
                      onRemoveLast={() => setCcChips(prev => prev.slice(0, -1))}
                      placeholder={translate(locale, 'xmailMail.recipientPlaceholder')}
                      invalidMark={translate(locale, 'xmailMail.invalidAddressMark')}
                      removeLabelFor={(addr) => translate(locale, 'xmailMail.removeRecipient', { address: addr })}
                      disabled={busy}
                    />
                    <RecipientField
                      id="compose-bcc"
                      label={translate(locale, 'xmailMail.recipientsBcc')}
                      chips={bccChips}
                      inputValue={bccInput}
                      onInputChange={setBccInput}
                      onAddTokens={(raw) => appendChips(setBccChips, raw)}
                      onRemoveChip={(chipId) => setBccChips(prev => prev.filter(c => c.id !== chipId))}
                      onRemoveLast={() => setBccChips(prev => prev.slice(0, -1))}
                      placeholder={translate(locale, 'xmailMail.recipientPlaceholder')}
                      invalidMark={translate(locale, 'xmailMail.invalidAddressMark')}
                      removeLabelFor={(addr) => translate(locale, 'xmailMail.removeRecipient', { address: addr })}
                      disabled={busy}
                    />
                  </div>
                )}

                <Field label={translate(locale, 'xmailMail.subjectLabel')} required>
                  {({ id, describedBy, invalid }) => (
                    <Input
                      ref={subjectRef}
                      id={id}
                      aria-describedby={describedBy}
                      aria-invalid={invalid || undefined}
                      aria-required="true"
                      dir={subject ? 'auto' : undefined}
                      value={subject}
                      onChange={(e) => setSubject(e.target.value)}
                      placeholder={translate(locale, 'xmailMail.subjectPlaceholder')}
                      disabled={busy}
                      maxLength={200}
                    />
                  )}
                </Field>

                <Field label={translate(locale, 'xmailMail.bodyLabel')} required>
                  {({ id, describedBy }) => (
                    <textarea
                      ref={bodyRef}
                      aria-required="true"
                      id={id}
                      aria-describedby={describedBy}
                      rows={10}
                      dir={bodyText ? 'auto' : undefined}
                      value={bodyText}
                      onChange={(e) => setBodyText(e.target.value)}
                      placeholder={translate(locale, 'xmailMail.bodyPlaceholder')}
                      disabled={busy}
                      className="ds-input resize-y py-3"
                    />
                  )}
                </Field>

                <div className="space-y-3">
                  <div className="flex flex-wrap items-start gap-x-4 gap-y-2">
                    <div className="min-w-0 flex-1 basis-64">
                      <label className="inline-flex min-h-11 items-center gap-2 text-[14px] font-medium">
                        <input
                          id="compose-request-read-receipt"
                          type="checkbox"
                          checked={requestReadReceipt}
                          onChange={event => setRequestReadReceipt(event.target.checked)}
                          disabled={busy}
                          aria-describedby="compose-receipt-help"
                          className="size-4 shrink-0 accent-accent"
                        />
                        {translate(locale, 'xmailMail.requestReadReceipt')}
                      </label>
                      <p id="compose-receipt-help" className="text-[13px] leading-[20px] text-text-2">
                        {translate(locale, 'xmailMail.receiptExplanation')}
                      </p>
                    </div>
                    <Button
                      id="compose-check-message"
                      type="button"
                      leadingIcon={<ListChecks className="size-4" aria-hidden="true" />}
                      aria-expanded={showChecks}
                      aria-controls={showChecks ? 'compose-checks' : undefined}
                      disabled={busy}
                      onClick={() => setShowChecks(previous => !previous)}
                    >
                      {translate(locale, 'xmailMail.checkMessage')}
                    </Button>
                  </div>
                  {showChecks && (
                    <section
                      id="compose-checks"
                      aria-labelledby="compose-check-message"
                      className="rounded-control border border-line p-4 space-y-3 text-[13px] leading-[20px]"
                    >
                      <p className="text-text-2">{translate(locale, 'xmailMail.checkScope')}</p>
                      <ul className="grid gap-3 sm:grid-cols-2 list-none p-0">
                        {checks.map(check => (
                          <li key={check.label} className="flex items-start gap-2">
                            {check.error
                              ? <CircleAlert className="mt-0.5 size-4 shrink-0 text-bad" aria-hidden="true" />
                              : <CheckCircle2 className="mt-0.5 size-4 shrink-0 text-ok" aria-hidden="true" />}
                            <span>{translate(locale, `xmailMail.${check.error ?? check.label}`)}</span>
                          </li>
                        ))}
                      </ul>
                      {privacy && (
                        <div className="flex flex-wrap items-center gap-3 border-t border-line pt-3">
                          <p className="min-w-0 flex-1 basis-64">{translate(locale, `xmailMail.${privacy}`)}</p>
                          <Button
                            id="compose-review-recipients"
                            type="button"
                            disabled={busy}
                            onClick={() => {
                              setShowCcBcc(true)
                              window.requestAnimationFrame(() => document.getElementById('compose-bcc')?.focus())
                            }}
                          >
                            {translate(locale, 'xmailMail.reviewBcc')}
                          </Button>
                        </div>
                      )}
                    </section>
                  )}
                </div>

                <div className="space-y-1">
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[13px] leading-(--ds-lh-13) text-text-2 tabular-nums">
                    <span>{translate(locale, 'xmailMail.sizeLimitLabel')}</span>
                    <Bdi>
                      {`${formatMailBytes(estimatedPayloadBytes, locale)} / ${formatMailBytes(effectiveRequestLimit, locale)}`}
                    </Bdi>
                  </div>
                  <progress
                    value={payloadPct}
                    max={100}
                    aria-label={translate(locale, 'xmailMail.sizeLimitLabel')}
                    className="w-full h-1.5 rounded-pill overflow-hidden accent-accent"
                  />
                </div>

                {/* Form Actions */}
                <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-line">
                  <Button
                    variant="ghost"
                    size="md"
                    leadingIcon={<Trash2 className="size-4" />}
                    disabled={busy}
                    onClick={leaveEditor}
                  >
                    {translate(locale, 'xmailMail.discard')}
                  </Button>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      variant="secondary"
                      size="md"
                      loading={savingDraft}
                      disabled={busy}
                      leadingIcon={<Save className="size-4" />}
                      onClick={() => void handleSaveDraft()}
                    >
                      {savingDraft ? translate(locale, 'xmailMail.savingDraft') : translate(locale, 'xmailMail.saveDraft')}
                    </Button>
                    <Button
                      type="submit"
                      variant="primary"
                      size="md"
                      loading={sending}
                      disabled={busy || sendUncertain}
                      leadingIcon={<Send className="size-4" />}
                    >
                      {sending ? translate(locale, 'xmailMail.sending') : translate(locale, 'xmailMail.send')}
                    </Button>
                  </div>
                </div>
              </form>
            </CardBody>
          </Card>

          {/* Right Context Rail */}
          <Column>
            <Card>
              <CardHeader
                title={translate(locale, 'xmailMail.composeAttachments')}
                subtitle={translate(locale, 'xmailMail.attachmentsLimitHelp', {
                  maxFiles: formatMailCount(MAIL_ATTACHMENT_LIMITS.maxFiles, locale),
                  maxBytes: formatMailBytes(MAIL_ATTACHMENT_LIMITS.maxDecodedBytes, locale),
                  maxRequest: formatMailBytes(effectiveRequestLimit, locale),
                })}
              />
              <CardBody className="space-y-3">
                <input
                  ref={fileInputRef}
                  type="file"
                  multiple
                  hidden
                  aria-label={translate(locale, 'xmailMail.attachFiles')}
                  onChange={(e) => {
                    void handleFilesSelected(e.target.files)
                    e.target.value = ''
                  }}
                />
                <Button
                  variant="secondary"
                  size="sm"
                  leadingIcon={<Paperclip className="size-4" />}
                  loading={readingFiles}
                  disabled={busy || attachments.length >= MAIL_ATTACHMENT_LIMITS.maxFiles}
                  onClick={() => fileInputRef.current?.click()}
                >
                  {translate(locale, 'xmailMail.attachFiles')}
                </Button>
                {attachmentNotice && <ErrorState message={attachmentNotice} />}

                {attachments.length > 0 && (
                  <ul className="p-0 list-none space-y-2">
                    {attachments.map((file, idx) => (
                      <li
                        key={`${file.filename}-${idx}`}
                        className="flex items-center justify-between gap-2 rounded-control border border-line bg-surface px-3 py-2 text-[13px] leading-[20px]"
                      >
                        <span className="inline-flex items-center gap-2 min-w-0">
                          <Paperclip className="size-4 text-muted shrink-0" aria-hidden="true" />
                          <span className="truncate font-medium text-text">
                            <Bdi>{file.filename}</Bdi>
                          </span>
                          <span className="text-muted tabular-nums shrink-0">
                            <Bdi>{formatMailBytes(Math.floor((file.contentBase64.length * 3) / 4), locale)}</Bdi>
                          </span>
                        </span>
                        <Button
                          variant="ghost"
                          size="sm"
                          iconOnly
                          disabled={busy}
                          aria-label={translate(locale, 'xmailMail.removeAttachment', { filename: file.filename })}
                          onClick={() => {
                            setAttachments(prev => prev.filter((_, i) => i !== idx))
                          }}
                        >
                          <X className="size-4" aria-hidden="true" />
                        </Button>
                      </li>
                    ))}
                  </ul>
                )}
              </CardBody>
            </Card>

            <aside aria-label={translate(locale, 'xmailMail.composeIdentityCard')} className="grid gap-6">
              <Card>
                <CardHeader
                  title={translate(locale, 'xmailMail.composeIdentityCard')}
                  actions={
                    <Button variant="secondary" size="sm" onClick={() => void navigate('/mail/settings/identities')}>
                      {translate(locale, 'xmailMail.manageIdentities')}
                    </Button>
                  }
                />
                <CardBody>
                  <dl className="grid grid-cols-2 @min-[36rem]/page:grid-cols-4 @min-[50rem]/page:grid-cols-2 gap-x-4 gap-y-3 text-[13px] leading-(--ds-lh-13) wrap-anywhere">
                    <div className="col-span-2 space-y-1">
                      <dt className="text-muted">{translate(locale, 'xmailMail.composeFrom')}</dt>
                      <dd className="font-mono text-text">
                        <Bdi>{selectedIdentity?.email || activeMailbox || '—'}</Bdi>
                      </dd>
                    </div>
                    <div className="col-span-2 space-y-1">
                      <dt className="text-muted">{translate(locale, 'xmailMail.reply')}</dt>
                      <dd className="font-mono text-text-2">
                        <Bdi>{selectedIdentity?.replyTo || activeMailbox || '—'}</Bdi>
                      </dd>
                    </div>
                    <div className="space-y-1">
                      <dt className="text-muted">{translate(locale, 'xmailMail.dkimLabel')}</dt>
                      <dd className="text-text-2">
                        {contextData?.identityDkim == null ? t('common.unavailable') : translate(locale, contextData.identityDkim ? 'xmailMail.dkimSigned' : 'xmailMail.dkimUnsigned')}
                      </dd>
                    </div>
                    <div className="space-y-1">
                      <dt className="text-muted">{translate(locale, 'xmailMail.spfDmarcLabel')}</dt>
                      <dd className="text-text-2">
                        {contextData?.identitySpf == null ? t('common.unavailable') : translate(locale, contextData.identitySpf ? 'xmailMail.dnsPublished' : 'xmailMail.dnsMissing')}
                      </dd>
                    </div>
                    <div className="space-y-1">
                      <dt className="text-muted">{translate(locale, 'xmailMail.sizeLimitLabel')}</dt>
                      <dd className="text-text-2 tabular-nums">
                        {contextData?.identitySizeBytes == null ? t('common.unavailable') : <Bdi>{formatMailBytes(contextData.identitySizeBytes, locale)}</Bdi>}
                      </dd>
                    </div>
                  </dl>
                </CardBody>
              </Card>

              <Card>
                <CardHeader
                  title={translate(locale, 'xmailMail.sieveRulesLabel')}
                  actions={
                    <>
                      <StatusBadge
                        tone={contextData?.vacationEnabled ? 'warn' : 'neutral'}
                        label={
                          contextData?.vacationEnabled === true
                            ? `${translate(locale, 'xmailMail.autoresponderLabel')}: ${t('common.enabled')}`
                            : contextData?.vacationEnabled === false
                              ? `${translate(locale, 'xmailMail.autoresponderLabel')}: ${t('common.disabled')}`
                              : t('common.unavailable')
                        }
                      />
                      <Button variant="secondary" size="sm" onClick={() => void navigate('/mail/settings/filters')}>
                        {translate(locale, 'xmailMail.manageFilters')}
                      </Button>
                    </>
                  }
                />
                <CardBody>
                  {contextData?.sieveRules && contextData.sieveRules.length > 0 ? (
                    <ScrollRegion
                      label={translate(locale, 'xmailMail.sieveRulesLabel')}
                      count={shownRules.length}
                      query={ruleQuery}
                      onQuery={setRuleQuery}
                    >
                      <ul className="p-0 list-none grid gap-2 @min-[36rem]/page:grid-cols-2 @min-[50rem]/page:grid-cols-1 text-[13px] leading-[20px]">
                        {shownRules.map(rule => (
                          <li key={rule.id} className="rounded-control border border-line bg-subtle p-2.5 space-y-1">
                            <div className="flex items-center justify-between gap-2">
                              <span className="font-semibold text-text truncate">{rule.name ?? '—'}</span>
                              <StatusBadge
                                tone={rule.enabled ? 'ok' : 'neutral'}
                                label={rule.enabled ? t('common.enabled') : t('common.disabled')}
                              />
                            </div>
                            {rule.conditions.length > 0 && (
                              <p className="text-[12px] text-muted truncate">
                                <Bdi>{ruleSummary(rule)}</Bdi>
                              </p>
                            )}
                          </li>
                        ))}
                      </ul>
                    </ScrollRegion>
                  ) : (
                    <p className="text-[13px] leading-[20px] text-muted">
                      {contextData?.sieveRules == null
                        ? t('common.unavailable')
                        : t('states.emptyDefaultTitle')}
                    </p>
                  )}
                </CardBody>
              </Card>
            </aside>
          </Column>
        </Columns>
      )}

      <ConfirmDialog
        targetLabel={subject.trim() || translate(locale, 'xmailMail.noSubject')}
        reversible={false}
        open={discardOpen}
        onOpenChange={setDiscardOpen}
        title={translate(locale, 'xmailMail.discardTitle')}
        description={translate(locale, 'xmailMail.discardBody')}
        confirmLabel={translate(locale, 'xmailMail.discard')}
        destructive
        onConfirm={() => {
          void navigate('/mail/inbox')
        }}
      />
    </div>
  )
}
