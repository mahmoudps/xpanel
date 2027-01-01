import type { WorkspaceViewProps } from '../../WorkspaceView.tsx'

export type WorkspacePageProps = WorkspaceViewProps

export interface MailAttachmentSummary {
  readonly name: string
  readonly sizeBytes: number
}

export interface MailRemoteImage {
  readonly src: string
  readonly alt: string
}

export interface MailMessageSummary {
  readonly uid: number
  readonly uidValidity?: number
  readonly uidValidityObserved?: boolean
  readonly from: string
  readonly fromName?: string
  readonly to: string
  readonly cc?: string
  readonly subject: string
  readonly receivedAt: string
  readonly preview?: string
  readonly unread: boolean
  readonly flagged?: boolean
  readonly receiptCandidate?: boolean
  readonly readReceiptRequested?: boolean
  readonly readReceipt?: {
    readonly recipient: string
    readonly originalMessageId: string
    readonly matchesSent?: boolean
  } | null
  readonly sizeBytes: number
  readonly attachments?: readonly MailAttachmentSummary[]
}

export interface MailMessageDetail extends MailMessageSummary {
  readonly body: string
  readonly hasRemoteImages?: boolean
  readonly remoteImages?: readonly MailRemoteImage[]
}

export interface MailFolderCount {
  readonly folder: string
  readonly total: number
  readonly unread: number
}

/** A saved filter of the mailbox, as the filters page keeps it. */
export interface MailRuleSummary {
  readonly id: string
  readonly name: string | null
  readonly enabled: boolean | null
  readonly conditions: readonly { readonly field: string; readonly headerName?: string; readonly comparator: string; readonly value: string }[]
}

export interface MailboxPreferenceFields {
  readonly density: 'comfortable' | 'compact'
  readonly messagesPerPage: 25 | 50 | 100
  readonly replyIdentityId: string | null
  readonly dateFormat: 'utc' | 'local'
}

export interface WebmailContextPayload {
  readonly mailbox: string
  readonly quotaUsedMb: number | null
  readonly quotaUsedBytes: number | null
  readonly quotaLimitMb: number | 'unlimited' | null
  readonly folderCounts: readonly MailFolderCount[] | null
  readonly vacationEnabled: boolean | null
  readonly sieveRules: readonly MailRuleSummary[] | null
  /** OpenDKIM signs mail from the mailbox's domain; null when the host cannot say. */
  readonly identityDkim: boolean | null
  /** The domain's zone here publishes SPF and DMARC; null when no zone here holds it. */
  readonly identitySpf: boolean | null
  readonly identitySizeBytes: number | null
  readonly preferences: MailboxPreferenceFields | null
  readonly mailListFailed?: boolean
}

export interface MailComposeDraft {
  readonly to: string
  readonly cc: string
  readonly subject: string
  readonly body: string
}

export interface WebmailComposeDraftPayload {
  readonly mailbox: string
  readonly folder: string
  readonly uid: number
  readonly mode: 'reply' | 'reply-all' | 'forward'
  readonly composeDraft: MailComposeDraft
}

export interface FolderListResponse {
  readonly mailbox: string
  readonly folder: string
  readonly complete: true
  readonly capabilities: {
    readonly move: boolean
    readonly flag?: boolean
  }
  readonly messages: readonly MailMessageSummary[]
  readonly total?: number
  readonly offset?: number
  readonly hasMore?: boolean
  readonly nextOffset?: number | null
}

export interface FolderReadResponse {
  readonly mailbox: string
  readonly folder: string
  readonly message: MailMessageDetail
}

export interface FolderMoveResponse {
  readonly ok: true
  readonly mailbox: string
  readonly from: string
  readonly sourceUid: number
  readonly folder: string
  readonly uid: number | null
  readonly destinationUidKnown: boolean
  readonly stateChanged: boolean
  readonly sourceUidValidity: number
  readonly uidValidityObserved: boolean
  readonly uidValidity?: number
  readonly unknownOutcome?: true
  readonly verificationRequired?: true
}

export interface FolderFlagResponse {
  readonly ok: true
  readonly mailbox: string
  readonly folder: string
  readonly uid: number
  readonly uidValidity: number
  readonly flagged: boolean
  readonly stateChanged: boolean
}

export interface FolderReportResponse extends FolderMoveResponse {
  readonly training?: string
}

export interface AttachmentManifestItem {
  readonly filename: string
  readonly contentType: string
  readonly sizeBytes: number
  readonly downloadPath: string
}

export interface AttachmentManifestResponse {
  readonly context: {
    readonly mailbox: string
    readonly folder: string
    readonly uid: number
    readonly uidValidity: number
  }
  readonly attachments: readonly AttachmentManifestItem[]
}

export interface MailIdentityRecord {
  readonly id: string
  readonly mailbox: string
  readonly displayName: string
  readonly email: string
  readonly replyTo: string
  readonly textSignature: string
  readonly htmlSignature: string
  readonly isDefault: boolean
  readonly createdAt: string
  readonly revision?: string
}

export interface MailIdentitiesResponse {
  readonly identities: readonly MailIdentityRecord[]
  readonly metadataReview?: {
    readonly status?: string
    readonly reason?: string
  }
}

export interface ComposeAttachmentPayload {
  readonly filename: string
  readonly contentType: string
  readonly contentBase64: string
}

export interface DraftIdentity {
  readonly uid: number
  readonly uidValidity: number
  readonly revision: string
  readonly messageId?: string
}

export interface DraftSaveResponse {
  readonly mailbox: string
  readonly folder: 'Drafts'
  readonly status: 'saved' | 'partial'
  readonly draft: Required<DraftIdentity>
  readonly previousDraft: 'none' | 'retired' | 'review_required'
  readonly reviewRequired: boolean
  readonly identityId?: string
  readonly identityRevision?: string
}

export interface MailSendResponse {
  readonly mailbox: string
  readonly messageId: string
  readonly savedToSent: boolean
  readonly identityId?: string
  readonly identityRevision?: string
}

export interface MailFolderView {
  readonly folder: string
  readonly name: string
  readonly nameDecoded: boolean
  readonly leaf: string
  readonly parent: string | null
  readonly depth: number
  readonly delimiter: string | null
  readonly specialUse: string | null
  readonly system: boolean
  readonly selectable: boolean
  readonly subscribed: boolean | null
  /** The mailbox that shares the folder with this one. */
  readonly sharedBy?: string | null
  readonly readOnly?: boolean
  readonly children: number
  readonly messages: number | null
  readonly unseen: number | null
}

export interface MailFolderListView {
  readonly mailbox: string
  readonly observedAt: string
  readonly subscriptionsObserved: boolean
  readonly statusComplete: boolean
  readonly folders: readonly MailFolderView[]
}

export interface MailFolderMutationResponse {
  readonly operation: 'create' | 'rename' | 'delete' | 'subscribe' | 'unsubscribe'
  readonly folder: string
  readonly outcome: 'confirmed' | 'unknown'
  readonly stateChanged: boolean
  readonly verificationRequired?: true
  readonly view: MailFolderListView
}

export interface MailSearchResult {
  readonly context: {
    readonly mailbox: string
    readonly folder: string
    readonly uidValidity: number
    readonly query: string
  }
  readonly messages: readonly MailMessageSummary[]
  readonly page: {
    readonly limit: number
    readonly totalMatches: number
    readonly nextCursor: string | null
  }
}

export interface MailSearchMessageResult {
  readonly context: {
    readonly mailbox: string
    readonly folder: string
    readonly uidValidity: number
  }
  readonly message: MailMessageDetail
  readonly bodyTruncated: boolean
}

export interface MailSearchIndexView {
  readonly fts: 'configured' | 'not_configured' | 'unavailable' | string
  readonly jobsAvailable?: boolean
  readonly job?: {
    readonly status: string
    readonly finishedAt?: string | null
  } | null
}

export type MailUsageFolderSize =
  | { readonly state: 'measured'; readonly bytes: number; readonly method: 'status-size' | 'message-sizes' }
  | { readonly state: 'not-measured'; readonly reason: 'too-many-messages' | 'changed' | 'unavailable' }

export interface MailUsageFolder {
  readonly folder: string
  readonly name: string
  readonly specialUse: string | null
  readonly messages: number | null
  readonly unseen: number | null
  readonly size: MailUsageFolderSize
}

export type MailUsageQuota =
  | {
      readonly state: 'read'
      readonly root: string
      readonly usedBytes: number
      readonly limitBytes: number | null
      readonly messages: { readonly used: number; readonly limit: number | null } | null
    }
  | { readonly state: 'no-storage-limit' | 'not-advertised' | 'unavailable' }

export interface MailUsageView {
  readonly mailbox: string
  readonly observedAt: string
  readonly capabilities: {
    readonly statusSize: boolean
    readonly quota: boolean
    readonly move: boolean
    readonly uidPlus: boolean
  }
  readonly quota: MailUsageQuota
  readonly folders: readonly MailUsageFolder[]
  readonly omittedFolders: number
  readonly trash: string | null
}
