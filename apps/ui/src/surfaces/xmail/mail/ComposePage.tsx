import {
  FileText,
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
  ConfirmDialog,
  ErrorState,
  Field,
  Input,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import { useI18n } from '../../../lib/i18n.tsx'
import { formatMailBytes, formatMailCount, mailText } from './i18n-mail.ts'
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
} from './mail-api.ts'
import type {
  ComposeAttachmentPayload,
  DraftIdentity,
  MailIdentityRecord,
  WebmailContextPayload,
  WorkspacePageProps,
} from './types.ts'

const EMAIL_RE = /^[a-z0-9._+-]+@[a-z0-9.-]+\.[a-z]{2,}$/i
const MAILBOX_OPTION_VALUE = '__mailbox__'

interface RecipientChip {
  readonly id: string
  readonly name: string
  readonly address: string
  readonly valid: boolean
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
  return (
    <div className="ds-field">
      <label htmlFor={id} className="text-[14px] leading-[22px] font-medium text-text">
        {label}
      </label>
      <div className="rounded-control border border-line-strong bg-surface p-2 flex flex-wrap items-center gap-1.5 min-h-[44px] focus-within:outline-2 focus-within:outline-focus">
        {chips.map(chip => (
          <span
            key={chip.id}
            className={`inline-flex items-center gap-1.5 rounded-pill border px-2.5 py-0.5 text-[13px] leading-[20px] ${
              chip.valid
                ? 'border-line bg-subtle text-text'
                : 'border-bad-line bg-bad-soft text-bad'
            }`}
          >
            {chip.name && <span className="font-medium">{chip.name}</span>}
            <span className="font-mono text-[12px]">
              <Bdi>{chip.name ? `<${chip.address}>` : chip.address}</Bdi>
            </span>
            {!chip.valid && <span className="text-[11px] font-semibold">({invalidMark})</span>}
            <button
              type="button"
              disabled={disabled}
              onClick={() => onRemoveChip(chip.id)}
              aria-label={removeLabelFor(chip.address)}
              className="inline-flex items-center justify-center min-w-[44px] min-h-[44px] sm:min-w-[20px] sm:min-h-[20px] rounded-pill text-muted hover:text-text cursor-pointer"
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
          autoComplete="email"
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
            if (e.key === 'Enter') {
              e.preventDefault()
              if (inputValue.trim()) {
                onAddTokens(inputValue)
                onInputChange('')
              }
            } else if (e.key === 'Backspace' && !inputValue) {
              onRemoveLast()
            }
          }}
          onBlur={() => {
            if (inputValue.trim()) {
              onAddTokens(inputValue)
              onInputChange('')
            }
          }}
          className="flex-1 min-w-[180px] bg-transparent text-[14px] leading-[22px] text-text outline-none font-mono"
        />
      </div>
    </div>
  )
}

export function ComposePage({ surface, section, page }: WorkspacePageProps) {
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

  const [toChips, setToChips] = useState<RecipientChip[]>(() => (queryTo ? splitRecipientString(queryTo) : []))
  const [ccChips, setCcChips] = useState<RecipientChip[]>([])
  const [bccChips, setBccChips] = useState<RecipientChip[]>([])
  const [toInput, setToInput] = useState('')
  const [ccInput, setCcInput] = useState('')
  const [bccInput, setBccInput] = useState('')
  const [showCcBcc, setShowCcBcc] = useState(false)

  const [subject, setSubject] = useState('')
  const [bodyText, setBodyText] = useState('')
  const [attachments, setAttachments] = useState<readonly ComposeAttachmentPayload[]>([])
  const [attachmentNotice, setAttachmentNotice] = useState<string | null>(null)

  const [validationError, setValidationError] = useState<string | null>(null)
  const [sending, setSending] = useState(false)
  const [savingDraft, setSavingDraft] = useState(false)
  const [sendUncertain, setSendUncertain] = useState(false)
  const [savedDraft, setSavedDraft] = useState<DraftIdentity | null>(null)
  const [draftNote, setDraftNote] = useState<string | null>(null)
  const [discardOpen, setDiscardOpen] = useState(false)

  const fileInputRef = useRef<HTMLInputElement | null>(null)
  const activeMailbox = contextData?.mailbox || authMailbox || ''

  const loadComposeContext = useCallback(async () => {
    setLoadingInit(true)
    setInitError(null)
    try {
      const [ctx, idRes, draftRes] = await Promise.all([
        fetchWebmailContext(locale),
        fetchMailIdentities().catch(() => ({ identities: [] })),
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
  }, [locale, replyFolder, replyMode, replyUid, t])

  useEffect(() => {
    void loadComposeContext()
  }, [loadComposeContext])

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

  const collectAddressStrings = () => {
    const merge = (chips: readonly RecipientChip[], pending: string) => {
      const extra = pending.trim() ? splitRecipientString(pending) : []
      return [...chips, ...extra]
    }
    const allTo = merge(toChips, toInput)
    const allCc = merge(ccChips, ccInput)
    const allBcc = merge(bccChips, bccInput)
    return { allTo, allCc, allBcc }
  }

  const attachmentDecodedBytes = useMemo(
    () => attachments.reduce((sum, item) => sum + Math.floor((item.contentBase64.length * 3) / 4), 0),
    [attachments],
  )

  const estimatedPayloadBytes = useMemo(() => {
    const { allTo, allCc, allBcc } = collectAddressStrings()
    return new TextEncoder().encode(
      JSON.stringify({
        to: allTo.map(i => i.address).join(', '),
        cc: allCc.map(i => i.address).join(', '),
        bcc: allBcc.map(i => i.address).join(', '),
        subject,
        text: bodyText,
        attachments,
      }),
    ).byteLength
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [attachments, bccChips, bccInput, bodyText, ccChips, ccInput, subject, toChips, toInput])

  const effectiveRequestLimit = useMemo(() => {
    const serverBytes = contextData?.identitySizeBytes
    if (typeof serverBytes === 'number' && Number.isSafeInteger(serverBytes) && serverBytes > 0) {
      return Math.min(MAIL_ATTACHMENT_LIMITS.maxRequestBytes, serverBytes)
    }
    return MAIL_ATTACHMENT_LIMITS.maxRequestBytes
  }, [contextData?.identitySizeBytes])

  const payloadPct = Math.min(100, Math.round((estimatedPayloadBytes / effectiveRequestLimit) * 100))

  const handleFilesSelected = async (files: FileList | null) => {
    if (!files || files.length === 0) return
    setAttachmentNotice(null)
    const list = Array.from(files)
    if (attachments.length + list.length > MAIL_ATTACHMENT_LIMITS.maxFiles) {
      setAttachmentNotice(mailText(locale, 'attachmentTooMany'))
      return
    }
    let pendingBytes = attachmentDecodedBytes
    for (const file of list) {
      pendingBytes += file.size
      if (pendingBytes > MAIL_ATTACHMENT_LIMITS.maxDecodedBytes) {
        setAttachmentNotice(mailText(locale, 'attachmentTooLarge'))
        return
      }
    }
    try {
      const encoded = await Promise.all(list.map(encodeAttachmentFile))
      const nextList = [...attachments, ...encoded]
      const totalRequest = new TextEncoder().encode(
        JSON.stringify({
          to: toChips.map(c => c.address).join(', '),
          cc: ccChips.map(c => c.address).join(', '),
          bcc: bccChips.map(c => c.address).join(', '),
          subject,
          text: bodyText,
          attachments: nextList,
        }),
      ).byteLength
      if (totalRequest > MAIL_ATTACHMENT_LIMITS.maxRequestBytes) {
        setAttachmentNotice(mailText(locale, 'attachmentRequestTooLarge'))
        return
      }
      setAttachments(nextList)
    } catch {
      setAttachmentNotice(mailText(locale, 'attachmentReadError'))
    }
  }

  const handleInsertSignature = () => {
    if (!selectedIdentity?.textSignature) return
    const sig = `-- \n${selectedIdentity.textSignature}`
    setBodyText((prev) => (prev.trimEnd() ? `${prev.trimEnd()}\n\n${sig}` : sig))
    pushToast({ title: mailText(locale, 'signatureInserted'), tone: 'info' })
  }

  const handleSaveDraft = async () => {
    if (savingDraft || sending) return
    const { allTo, allCc, allBcc } = collectAddressStrings()
    const payload = {
      to: allTo.map(i => i.address).join(', '),
      cc: allCc.map(i => i.address).join(', '),
      bcc: allBcc.map(i => i.address).join(', '),
      subject: subject.trim(),
      text: bodyText,
      ...(selectedIdentity
        ? {
            identityId: selectedIdentity.id,
            expectedIdentityRevision: selectedIdentity.computedRevision,
          }
        : {}),
      ...(attachments.length > 0 ? { attachments } : {}),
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
      setValidationError(mailText(locale, 'validationNoBody'))
      return
    }

    setValidationError(null)
    setSavingDraft(true)
    try {
      const res = await saveMailDraft(payload)
      setSavedDraft(res.draft)
      const msg = res.reviewRequired
        ? mailText(locale, 'draftSavedPartial')
        : mailText(locale, 'draftSavedOk')
      setDraftNote(msg)
      pushToast({
        title: mailText(locale, 'draftSavedStatus'),
        description: msg,
        tone: res.reviewRequired ? 'warn' : 'ok',
      })
    } catch (err) {
      pushToast({
        title: t('states.errorDefaultTitle'),
        description: err instanceof Error ? err.message : undefined,
        tone: isUncertainApiError(err) ? 'warn' : 'bad',
      })
    } finally {
      setSavingDraft(false)
    }
  }

  const handleSend = async () => {
    if (sending || savingDraft || sendUncertain) return
    const { allTo, allCc, allBcc } = collectAddressStrings()
    const allRecips = [...allTo, ...allCc, ...allBcc]
    if (allRecips.length === 0) {
      setValidationError(mailText(locale, 'validationNoRecipient'))
      return
    }
    if (allRecips.some(r => !r.valid)) {
      setValidationError(mailText(locale, 'validationInvalidRecipient'))
      return
    }
    if (!subject.trim()) {
      setValidationError(mailText(locale, 'validationNoSubject'))
      return
    }
    if (!bodyText.trim()) {
      setValidationError(mailText(locale, 'validationNoBody'))
      return
    }
    if (estimatedPayloadBytes > effectiveRequestLimit) {
      setValidationError(mailText(locale, 'attachmentRequestTooLarge'))
      return
    }

    setValidationError(null)
    setSending(true)
    try {
      const res = await sendMailMessage({
        to: allTo.map(i => i.address).join(', '),
        cc: allCc.map(i => i.address).join(', '),
        bcc: allBcc.map(i => i.address).join(', '),
        subject: subject.trim(),
        text: bodyText,
        ...(selectedIdentity
          ? {
              identityId: selectedIdentity.id,
              expectedIdentityRevision: selectedIdentity.computedRevision,
            }
          : {}),
        ...(attachments.length > 0 ? { attachments } : {}),
      })
      pushToast({
        title: mailText(locale, 'sendAcceptedTitle'),
        description: res.savedToSent
          ? mailText(locale, 'sendAcceptedSaved')
          : mailText(locale, 'sendAcceptedNoSent'),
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
      setAttachments([])
      setSavedDraft(null)
      setDraftNote(null)
      void navigate('/mail/inbox')
    } catch (err) {
      if (isUncertainApiError(err)) {
        setSendUncertain(true)
        setValidationError(mailText(locale, 'sendUncertainWarning'))
      } else {
        setValidationError(err instanceof Error ? err.message : t('states.errorDefaultBody'))
      }
    } finally {
      setSending(false)
    }
  }

  const hasUnsavedChanges =
    toChips.length > 0 ||
    ccChips.length > 0 ||
    bccChips.length > 0 ||
    Boolean(subject.trim()) ||
    Boolean(bodyText.trim()) ||
    attachments.length > 0

  const modeBadgeLabel =
    replyMode === 'reply'
      ? mailText(locale, 'composeTitleReply')
      : replyMode === 'reply-all'
        ? mailText(locale, 'composeTitleReplyAll')
        : replyMode === 'forward'
          ? mailText(locale, 'composeTitleForward')
          : savedDraft
            ? mailText(locale, 'draftSavedStatus')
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
          label: sending ? mailText(locale, 'sending') : mailText(locale, 'send'),
          icon: <Send className="size-4" />,
          disabled: loadingInit || sending || savingDraft || sendUncertain,
          onClick: () => void handleSend(),
        }}
        secondaryActions={[
          {
            id: 'save-draft',
            label: mailText(locale, 'saveDraft'),
            icon: <Save className="size-4" />,
            disabled: loadingInit || sending || savingDraft,
            onSelect: () => void handleSaveDraft(),
          },
          {
            id: 'discard',
            label: mailText(locale, 'discard'),
            icon: <Trash2 className="size-4" />,
            destructive: true,
            onSelect: () => {
              if (hasUnsavedChanges) setDiscardOpen(true)
              else void navigate('/mail/inbox')
            },
          },
          {
            id: 'back-inbox',
            label: mailText(locale, 'backToInbox'),
            icon: <RotateCcw className="size-4" />,
            onSelect: () => void navigate('/mail/inbox'),
          },
        ]}
      />

      {initError && <ErrorState message={initError} onRetry={() => void loadComposeContext()} />}

      {loadingInit ? (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6" aria-busy="true">
          <div className="lg:col-span-8 ds-card space-y-4">
            <Skeleton heightClass="h-10" />
            <Skeleton heightClass="h-10" />
            <Skeleton heightClass="h-64" />
          </div>
          <div className="lg:col-span-4 ds-card space-y-4">
            <Skeleton heightClass="h-6" widthClass="w-1/2" />
            <Skeleton heightClass="h-32" />
          </div>
        </div>
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
          {/* Primary Composer Card */}
          <Card className="lg:col-span-8">
            <CardHeader
              title={
                replyMode === 'reply'
                  ? mailText(locale, 'composeTitleReply')
                  : replyMode === 'reply-all'
                    ? mailText(locale, 'composeTitleReplyAll')
                    : replyMode === 'forward'
                      ? mailText(locale, 'composeTitleForward')
                      : mailText(locale, 'composeTitleNew')
              }
              subtitle={draftNote ?? undefined}
              actions={
                !showCcBcc ? (
                  <Button variant="ghost" size="sm" onClick={() => setShowCcBcc(true)}>
                    {mailText(locale, 'showCcBcc')}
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
                {validationError && (
                  <ErrorState
                    unknownOutcome={sendUncertain}
                    message={validationError}
                  />
                )}

                <div className="grid grid-cols-1 sm:grid-cols-[minmax(0,1fr)_auto] gap-4 items-end">
                  <Field label={mailText(locale, 'composeFrom')}>
                    {({ id, describedBy }) => (
                      <Select
                        id={id}
                        ariaDescribedBy={describedBy}
                        value={selectedIdentityId}
                        onValueChange={setSelectedIdentityId}
                        options={[
                          {
                            value: MAILBOX_OPTION_VALUE,
                            label: mailText(locale, 'mailboxAddressOption', {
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
                      onClick={handleInsertSignature}
                    >
                      {mailText(locale, 'insertSignature')}
                    </Button>
                  )}
                </div>

                <RecipientField
                  id="compose-to"
                  label={mailText(locale, 'recipientsTo')}
                  chips={toChips}
                  inputValue={toInput}
                  onInputChange={setToInput}
                  onAddTokens={(raw) => appendChips(setToChips, raw)}
                  onRemoveChip={(chipId) => setToChips(prev => prev.filter(c => c.id !== chipId))}
                  onRemoveLast={() => setToChips(prev => prev.slice(0, -1))}
                  placeholder={mailText(locale, 'recipientPlaceholder')}
                  invalidMark={mailText(locale, 'invalidAddressMark')}
                  removeLabelFor={(addr) => mailText(locale, 'removeRecipient', { address: addr })}
                  disabled={sending}
                />

                {showCcBcc && (
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                    <RecipientField
                      id="compose-cc"
                      label={mailText(locale, 'recipientsCc')}
                      chips={ccChips}
                      inputValue={ccInput}
                      onInputChange={setCcInput}
                      onAddTokens={(raw) => appendChips(setCcChips, raw)}
                      onRemoveChip={(chipId) => setCcChips(prev => prev.filter(c => c.id !== chipId))}
                      onRemoveLast={() => setCcChips(prev => prev.slice(0, -1))}
                      placeholder={mailText(locale, 'recipientPlaceholder')}
                      invalidMark={mailText(locale, 'invalidAddressMark')}
                      removeLabelFor={(addr) => mailText(locale, 'removeRecipient', { address: addr })}
                      disabled={sending}
                    />
                    <RecipientField
                      id="compose-bcc"
                      label={mailText(locale, 'recipientsBcc')}
                      chips={bccChips}
                      inputValue={bccInput}
                      onInputChange={setBccInput}
                      onAddTokens={(raw) => appendChips(setBccChips, raw)}
                      onRemoveChip={(chipId) => setBccChips(prev => prev.filter(c => c.id !== chipId))}
                      onRemoveLast={() => setBccChips(prev => prev.slice(0, -1))}
                      placeholder={mailText(locale, 'recipientPlaceholder')}
                      invalidMark={mailText(locale, 'invalidAddressMark')}
                      removeLabelFor={(addr) => mailText(locale, 'removeRecipient', { address: addr })}
                      disabled={sending}
                    />
                  </div>
                )}

                <Field label={mailText(locale, 'subjectLabel')} required>
                  {({ id, describedBy, invalid }) => (
                    <Input
                      id={id}
                      aria-describedby={describedBy}
                      aria-invalid={invalid || undefined}
                      dir="auto"
                      value={subject}
                      onChange={(e) => setSubject(e.target.value)}
                      placeholder={mailText(locale, 'subjectPlaceholder')}
                      disabled={sending}
                      maxLength={200}
                    />
                  )}
                </Field>

                <Field label={mailText(locale, 'bodyLabel')} required>
                  {({ id, describedBy }) => (
                    <textarea
                      id={id}
                      aria-describedby={describedBy}
                      rows={12}
                      dir="auto"
                      value={bodyText}
                      onChange={(e) => setBodyText(e.target.value)}
                      placeholder={mailText(locale, 'bodyPlaceholder')}
                      disabled={sending}
                      className="ds-input min-h-[260px] py-3"
                    />
                  )}
                </Field>

                {/* Attachments section */}
                <div className="rounded-card border border-line bg-subtle p-4 space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="space-y-0.5">
                      <h3 className="m-0 text-[14px] leading-[22px] font-semibold text-text">
                        {mailText(locale, 'composeAttachments')}
                      </h3>
                      <p className="m-0 text-[12px] leading-[18px] text-muted">
                        {mailText(locale, 'attachmentsLimitHelp', {
                          maxFiles: formatMailCount(MAIL_ATTACHMENT_LIMITS.maxFiles, locale),
                          maxBytes: formatMailBytes(MAIL_ATTACHMENT_LIMITS.maxDecodedBytes, locale),
                          maxRequest: formatMailBytes(effectiveRequestLimit, locale),
                        })}
                      </p>
                    </div>
                    <Button
                      variant="secondary"
                      size="sm"
                      leadingIcon={<Paperclip className="size-4" />}
                      disabled={sending || attachments.length >= MAIL_ATTACHMENT_LIMITS.maxFiles}
                      onClick={() => fileInputRef.current?.click()}
                    >
                      {mailText(locale, 'attachFiles')}
                    </Button>
                    <input
                      ref={fileInputRef}
                      type="file"
                      multiple
                      className="sr-only"
                      aria-label={mailText(locale, 'attachFiles')}
                      onChange={(e) => {
                        void handleFilesSelected(e.target.files)
                        e.target.value = ''
                      }}
                    />
                  </div>

                  {attachmentNotice && <ErrorState message={attachmentNotice} />}

                  {attachments.length > 0 && (
                    <ul className="m-0 p-0 list-none space-y-2">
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
                            aria-label={mailText(locale, 'removeAttachment', { filename: file.filename })}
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

                  <div className="space-y-1">
                    <div className="flex items-center justify-between text-[12px] leading-[18px] text-muted tabular-nums">
                      <span>{mailText(locale, 'sizeLimitLabel')}</span>
                      <Bdi>
                        {`${formatMailBytes(estimatedPayloadBytes, locale)} / ${formatMailBytes(effectiveRequestLimit, locale)}`}
                      </Bdi>
                    </div>
                    <progress
                      value={payloadPct}
                      max={100}
                      aria-label={mailText(locale, 'sizeLimitLabel')}
                      className="w-full h-1.5 rounded-pill overflow-hidden accent-accent"
                    />
                  </div>
                </div>

                {/* Form Actions */}
                <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-line">
                  <Button
                    variant="ghost"
                    size="md"
                    leadingIcon={<Trash2 className="size-4" />}
                    disabled={sending || savingDraft}
                    onClick={() => {
                      if (hasUnsavedChanges) setDiscardOpen(true)
                      else void navigate('/mail/inbox')
                    }}
                  >
                    {mailText(locale, 'discard')}
                  </Button>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      variant="secondary"
                      size="md"
                      loading={savingDraft}
                      disabled={sending || savingDraft}
                      leadingIcon={<Save className="size-4" />}
                      onClick={() => void handleSaveDraft()}
                    >
                      {savingDraft ? mailText(locale, 'savingDraft') : mailText(locale, 'saveDraft')}
                    </Button>
                    <Button
                      type="submit"
                      variant="primary"
                      size="md"
                      loading={sending}
                      disabled={sending || savingDraft || sendUncertain}
                      leadingIcon={<Send className="size-4" />}
                    >
                      {sending ? mailText(locale, 'sending') : mailText(locale, 'send')}
                    </Button>
                  </div>
                </div>
              </form>
            </CardBody>
          </Card>

          {/* Right Context Rail */}
          <aside aria-label={mailText(locale, 'composeIdentityCard')} className="lg:col-span-4 space-y-6">
            <Card>
              <CardHeader title={mailText(locale, 'composeIdentityCard')} />
              <CardBody>
                <dl className="m-0 space-y-3 text-[13px] leading-[20px]">
                  <div className="space-y-1">
                    <dt className="text-muted">{mailText(locale, 'composeFrom')}</dt>
                    <dd className="m-0 font-mono text-text break-all">
                      <Bdi>{activeMailbox || '—'}</Bdi>
                    </dd>
                  </div>
                  <div className="space-y-1">
                    <dt className="text-muted">{mailText(locale, 'reply')}</dt>
                    <dd className="m-0 font-mono text-text-2 break-all">
                      <Bdi>{selectedIdentity?.replyTo || activeMailbox || '—'}</Bdi>
                    </dd>
                  </div>
                  <div className="space-y-1">
                    <dt className="text-muted">{mailText(locale, 'dkimLabel')}</dt>
                    <dd className="m-0 text-text-2 break-words">
                      <Bdi>{contextData?.identityDkim ?? t('common.unavailable')}</Bdi>
                    </dd>
                  </div>
                  <div className="space-y-1">
                    <dt className="text-muted">{mailText(locale, 'spfDmarcLabel')}</dt>
                    <dd className="m-0 text-text-2 break-words">
                      <Bdi>{contextData?.identitySpf ?? t('common.unavailable')}</Bdi>
                    </dd>
                  </div>
                  <div className="space-y-1">
                    <dt className="text-muted">{mailText(locale, 'sizeLimitLabel')}</dt>
                    <dd className="m-0 text-text-2 tabular-nums">
                      <Bdi>{contextData?.identitySize ?? formatMailBytes(effectiveRequestLimit, locale)}</Bdi>
                    </dd>
                  </div>
                </dl>
                <div className="mt-4 pt-3 border-t border-line flex flex-wrap gap-2">
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={() => void navigate('/mail/settings/identities')}
                  >
                    {mailText(locale, 'manageIdentities')}
                  </Button>
                </div>
              </CardBody>
            </Card>

            <Card>
              <CardHeader
                title={mailText(locale, 'sieveRulesLabel')}
                actions={
                  <StatusBadge
                    tone={contextData?.vacationEnabled ? 'warn' : 'neutral'}
                    label={
                      contextData?.vacationEnabled === true
                        ? `${mailText(locale, 'autoresponderLabel')}: ${t('common.enabled')}`
                        : contextData?.vacationEnabled === false
                          ? `${mailText(locale, 'autoresponderLabel')}: ${t('common.disabled')}`
                          : t('common.unavailable')
                    }
                  />
                }
              />
              <CardBody>
                {contextData?.sieveRules && contextData.sieveRules.length > 0 ? (
                  <ul className="m-0 p-0 list-none space-y-2 text-[13px] leading-[20px]">
                    {contextData.sieveRules.slice(0, 5).map(rule => (
                      <li key={rule.id} className="rounded-control border border-line bg-subtle p-2.5 space-y-1">
                        <div className="flex items-center justify-between gap-2">
                          <span className="font-semibold text-text truncate">{rule.name}</span>
                          <StatusBadge
                            tone={rule.enabled ? 'ok' : 'neutral'}
                            label={rule.enabled ? t('common.enabled') : t('common.disabled')}
                          />
                        </div>
                        <p className="m-0 text-[12px] text-muted truncate">{rule.condition}</p>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="m-0 text-[13px] leading-[20px] text-muted">
                    {contextData?.sieveRules === null
                      ? t('common.unavailable')
                      : t('states.emptyDefaultTitle')}
                  </p>
                )}
                <div className="mt-4 pt-3 border-t border-line">
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={() => void navigate('/mail/settings/filters')}
                  >
                    {mailText(locale, 'manageFilters')}
                  </Button>
                </div>
              </CardBody>
            </Card>
          </aside>
        </div>
      )}

      <ConfirmDialog
        open={discardOpen}
        onOpenChange={setDiscardOpen}
        title={mailText(locale, 'discardTitle')}
        description={mailText(locale, 'discardBody')}
        confirmLabel={mailText(locale, 'discard')}
        destructive
        onConfirm={() => {
          void navigate('/mail/inbox')
        }}
      />
    </div>
  )
}
