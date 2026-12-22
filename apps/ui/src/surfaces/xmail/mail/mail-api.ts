import { ApiError, apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import type {
  AttachmentManifestResponse,
  ComposeAttachmentPayload,
  DraftIdentity,
  DraftSaveResponse,
  FolderFlagResponse,
  FolderListResponse,
  FolderMoveResponse,
  FolderReadResponse,
  FolderReportResponse,
  MailFolderListView,
  MailFolderMutationResponse,
  MailIdentitiesResponse,
  MailIdentityRecord,
  MailSearchIndexView,
  MailSearchMessageResult,
  MailSearchResult,
  MailSendResponse,
  MailUsageView,
  WebmailComposeDraftPayload,
  WebmailContextPayload,
} from './types.ts'

export const MAIL_ATTACHMENT_LIMITS = {
  maxFiles: 10,
  maxDecodedBytes: 512 * 1024,
  maxRequestBytes: 1024 * 1024,
  maxFilenameBytes: 255,
  maxContentTypeLength: 127,
} as const

export function isUncertainApiError(error: unknown): boolean {
  if (!(error instanceof ApiError)) return false
  return error.unknownOutcome || error.verificationRequired || error.stateChanged || error.status === 503
}

export async function fetchWebmailContext(lang?: string): Promise<WebmailContextPayload> {
  const query = lang === 'en' || lang === 'ar' ? `?lang=${lang}` : ''
  return apiGet<WebmailContextPayload>(`/api/webmail/context${query}`)
}

export async function fetchComposeDraft(params: {
  mode: 'reply' | 'reply-all' | 'forward'
  uid: number
  folder: string
}): Promise<WebmailComposeDraftPayload> {
  const search = new URLSearchParams({
    mode: params.mode,
    uid: String(params.uid),
    folder: params.folder,
  })
  return apiGet<WebmailComposeDraftPayload>(`/api/webmail/compose-draft?${search.toString()}`)
}

export async function fetchFolderMessages(
  folder: string,
  offset = 0,
  limit = 25,
): Promise<FolderListResponse> {
  const search = new URLSearchParams({
    folder,
    offset: String(offset),
    limit: String(limit),
  })
  return apiGet<FolderListResponse>(`/api/webmail/inbox?${search.toString()}`)
}

export async function fetchMessageDetail(
  uid: number,
  folder: string,
  allowRemoteImages = false,
): Promise<FolderReadResponse> {
  const search = new URLSearchParams({ folder })
  if (allowRemoteImages) search.set('remoteImages', '1')
  return apiGet<FolderReadResponse>(`/api/webmail/inbox/${uid}?${search.toString()}`)
}

export async function updateMessageFlag(
  uid: number,
  folder: string,
  uidValidity: number,
  flagged: boolean,
): Promise<FolderFlagResponse> {
  return apiPost<FolderFlagResponse>(`/api/webmail/inbox/${uid}/flag`, {
    folder,
    uidValidity,
    flagged,
  })
}

export async function moveMessage(
  uid: number,
  folder: string,
  to: string,
  uidValidity: number,
): Promise<FolderMoveResponse> {
  return apiPost<FolderMoveResponse>(`/api/webmail/inbox/${uid}/move`, {
    folder,
    targetFolder: to,
    uidValidity,
  })
}

export async function reportSpamOrHam(
  uid: number,
  folder: string,
  to: 'Junk' | 'INBOX',
  uidValidity: number,
  reason?: string,
): Promise<FolderReportResponse> {
  const classification = to === 'Junk' ? 'spam' : 'ham'
  return apiPost<FolderReportResponse>(`/api/webmail/inbox/${uid}/report`, {
    folder,
    classification,
    reason: reason ?? (to === 'Junk' ? 'user-marked-spam' : 'user-marked-not-spam'),
    uidValidity,
  })
}

/** Moves a message to Trash; one in Trash, or with `permanent`, is removed for good. */
export async function deleteMessage(
  uid: number,
  folder: string,
  uidValidity: number,
  permanent = false,
): Promise<{ ok: boolean; permanent?: boolean }> {
  const search = new URLSearchParams({
    folder,
    uidValidity: String(uidValidity),
  })
  if (permanent) search.set('permanent', 'true')
  return apiDelete<{ ok: boolean; permanent?: boolean }>(
    `/api/webmail/inbox/${uid}?${search.toString()}`,
    { uidValidity },
  )
}

export async function fetchAttachmentManifest(
  uid: number,
  folder: string,
  uidValidity?: number,
): Promise<AttachmentManifestResponse> {
  const search = new URLSearchParams({
    uid: String(uid),
    folder,
  })
  if (uidValidity !== undefined) search.set('uidValidity', String(uidValidity))
  return apiGet<AttachmentManifestResponse>(`/api/webmail/attachment-workspace?${search.toString()}`)
}

export async function fetchMailIdentities(): Promise<MailIdentitiesResponse> {
  return apiGet<MailIdentitiesResponse>('/api/webmail/identities')
}

export async function resolveIdentityRevision(identity: MailIdentityRecord): Promise<string> {
  if (identity.revision && /^[0-9a-f]{64}$/.test(identity.revision)) {
    return identity.revision
  }
  const canonical = JSON.stringify({
    id: identity.id.toLowerCase(),
    mailbox: identity.mailbox.toLowerCase(),
    email: identity.email.toLowerCase(),
    displayName: identity.displayName,
    replyTo: identity.replyTo,
    textSignature: identity.textSignature,
    htmlSignature: identity.htmlSignature,
    isDefault: identity.isDefault,
    createdAt: identity.createdAt,
  })
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(canonical))
  return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('')
}

export interface SendMessagePayload {
  readonly to: string
  readonly cc: string
  readonly bcc: string
  readonly subject: string
  readonly text: string
  readonly requestReadReceipt?: boolean
  readonly html?: string
  readonly identityId?: string
  readonly expectedIdentityRevision?: string
  readonly attachments?: readonly ComposeAttachmentPayload[]
}

export async function sendMailMessage(payload: SendMessagePayload): Promise<MailSendResponse> {
  return apiPost<MailSendResponse>('/api/webmail/send', payload)
}

export interface SaveDraftPayload extends SendMessagePayload {
  readonly expectedDraft?: Pick<DraftIdentity, 'uid' | 'uidValidity' | 'revision'>
}

export async function saveMailDraft(payload: SaveDraftPayload): Promise<DraftSaveResponse> {
  return apiPost<DraftSaveResponse>('/api/webmail/drafts', payload)
}

export async function fetchImapFolders(): Promise<MailFolderListView> {
  return apiGet<MailFolderListView>('/api/webmail/folders')
}

export async function createImapFolder(name: string, parent: string | null): Promise<MailFolderMutationResponse> {
  return apiPost<MailFolderMutationResponse>('/api/webmail/folders', { name, parent })
}

export async function renameImapFolder(folder: string, name: string): Promise<MailFolderMutationResponse> {
  return apiPost<MailFolderMutationResponse>('/api/webmail/folders/rename', { folder, name })
}

/** Deletes a folder; `expectedMessages` is the count the page showed, so a folder that gained mail since is refused. */
export async function deleteImapFolder(
  folder: string,
  expectedMessages?: number,
): Promise<MailFolderMutationResponse> {
  return apiPost<MailFolderMutationResponse>('/api/webmail/folders/delete', {
    folder,
    ...(expectedMessages === undefined ? {} : { expectedMessages }),
  })
}

export async function setImapFolderSubscription(
  folder: string,
  subscribed: boolean,
): Promise<MailFolderMutationResponse> {
  return apiPost<MailFolderMutationResponse>('/api/webmail/folders/subscription', {
    folder,
    subscribed,
  })
}

export async function searchMailbox(params: {
  query: string
  folder: string
  limit?: number
  cursor?: string | null
}): Promise<MailSearchResult> {
  const search = new URLSearchParams({
    q: params.query,
    folder: params.folder,
    limit: String(params.limit ?? 20),
  })
  if (params.cursor) search.set('cursor', params.cursor)
  return apiGet<MailSearchResult>(`/api/webmail/search?${search.toString()}`)
}

export async function readSearchMessage(params: {
  uid: number
  folder: string
  uidValidity: number
}): Promise<MailSearchMessageResult> {
  const search = new URLSearchParams({
    uid: String(params.uid),
    folder: params.folder,
    uidValidity: String(params.uidValidity),
  })
  return apiGet<MailSearchMessageResult>(`/api/webmail/search-message?${search.toString()}`)
}

export async function fetchSearchIndexStatus(): Promise<MailSearchIndexView> {
  return apiGet<MailSearchIndexView>('/api/webmail/search-index')
}

export async function rebuildSearchIndex(): Promise<unknown> {
  return apiPost<unknown>('/api/webmail/search-index')
}

export async function fetchMailboxUsage(): Promise<MailUsageView> {
  return apiGet<MailUsageView>('/api/webmail/disk-usage')
}

export async function emptySpecialFolder(folder: 'Trash' | 'Junk'): Promise<number> {
  let deleted = 0
  for (let pass = 0; pass < 25; pass++) {
    const listed = await fetchFolderMessages(folder, 0, 50)
    const targets = listed.messages.filter(
      (item): item is typeof item & { uidValidity: number } =>
        item.uidValidityObserved === true && typeof item.uidValidity === 'number',
    )
    if (targets.length === 0) break
    for (const msg of targets) {
      await deleteMessage(msg.uid, folder, msg.uidValidity, true)
      deleted += 1
    }
  }
  return deleted
}

export function encodeAttachmentFile(file: File): Promise<ComposeAttachmentPayload> {
  return file.arrayBuffer().then((buffer) => {
    const bytes = new Uint8Array(buffer)
    const chunks: string[] = []
    for (let offset = 0; offset < bytes.length; offset += 32768) {
      chunks.push(String.fromCharCode(...bytes.subarray(offset, offset + 32768)))
    }
    const contentType =
      file.type && /^[a-z0-9!#$&^_.+-]+\/[a-z0-9!#$&^_.+-]+$/.test(file.type)
      && file.type.length <= MAIL_ATTACHMENT_LIMITS.maxContentTypeLength
        ? file.type
        : 'application/octet-stream'
    return {
      filename: file.name,
      contentType,
      contentBase64: btoa(chunks.join('')),
    }
  })
}
