import { RefreshCw } from 'lucide-react'
import { useState } from 'react'
import {
  Bdi,
  Button,
  CodeBlock,
  DataTable,
  DateCell,
  EmptyState,
  ErrorState,
  IsolatedText,
  Skeleton,
  type DataTableColumn,
  type RowAction,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { translate, useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { extractErrorInfo } from './shared.tsx'
import './messages.ts'

interface InboxFile {
  readonly name: string
  readonly bytes: number
  /** Seconds since the epoch. */
  readonly modifiedAt: number
}

export interface InboxListing {
  readonly folder: string | null
  readonly files: readonly InboxFile[]
}

interface ListProps {
  readonly listing: InboxListing
  readonly disabled: boolean
  readonly onInspect: (filename: string) => void
}

export function InboxFileList({ listing, disabled, onInspect }: ListProps) {
  const { locale } = useI18n()
  if (listing.files.length === 0) {
    return (
      <EmptyState
        title={translate(locale, 'xwhmServer.transferInbox.folderEmpty')}
        description={listing.folder && translate(locale, 'xwhmServer.transferInbox.copyBackupFolderRefreshList')}
      />
    )
  }
  const columns: DataTableColumn<InboxFile>[] = [
    {
      id: 'name',
      header: translate(locale, 'xwhmServer.transferInbox.backupFile'),
      cell: file => <Bdi className="font-mono font-medium wrap-anywhere">{file.name}</Bdi>,
      mobileRole: 'primary',
    },
    {
      id: 'modifiedAt',
      header: translate(locale, 'xwhmServer.transferInbox.lastModified'),
      cell: file => <DateCell>{formatDateTime(file.modifiedAt * 1000, locale)}</DateCell>,
      mobileRole: 'secondary',
    },
    {
      id: 'bytes',
      header: translate(locale, 'xwhmServer.common.size'),
      numeric: true,
      cell: file => formatBytes(file.bytes, locale),
      mobileRole: 'metric',
    },
  ]

  const rowActions: readonly RowAction<InboxFile>[] = [
    {
      id: 'inspect',
      action: file => (
        <Button
          variant="secondary"
          size="sm"
          aria-label={`${translate(locale, 'xwhmServer.transferInbox.inspect')} ${file.name}`}
          disabled={disabled}
          onClick={() => onInspect(file.name)}
        >
          {translate(locale, 'xwhmServer.transferInbox.inspect')}
        </Button>
      ),
    },
  ]
  return (
    <DataTable
      rows={listing.files}
      columns={columns}
      rowActions={rowActions}
      getRowId={file => file.name}
      getRowLabel={file => file.name}
      searchable={listing.files.length > 10}
      scrollRegionLabel={translate(locale, 'xwhmServer.transferInbox.backupsServerFolder')}
    />
  )
}

interface Props {
  /** The largest archive the browser upload takes. */
  readonly uploadLimit: number
  readonly busy: boolean
  readonly enabled: boolean
  readonly onInspect: (filename: string) => void
}

/** A backup root copied onto this server: listed from the inbox folder and taken from there. */
export function TransferInbox({ uploadLimit, busy, enabled, onInspect }: Props) {
  const { locale } = useI18n()
  const { data, loading, error, stale, reload } = useLiveResource(
    signal => apiGet<InboxListing>('/api/transfers/cpanel-imports/inbox', { signal }),
  )
  const [refreshing, setRefreshing] = useState(false)
  const limit = formatBytes(uploadLimit, locale)

  return (
    <div className="border-t border-line pt-4 ds-form">
      <h3 className="text-[15px] font-semibold text-text">
        {translate(locale, 'xwhmServer.transferInbox.chooseBackupAlreadyServer')}
      </h3>
      <p className="text-sm text-muted">
        <IsolatedText
          text={translate(locale, 'xwhmServer.transferInbox.useBackupLargerLimitCopy', { limit })}
          tokens={[limit, 'backup.tar.gz']}
        />
      </p>
      {error ? (
        <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
      ) : loading || !data ? (
        <Skeleton heightClass="h-24" />
      ) : (
        <>
          {data.folder && <CodeBlock language="bash" code={`scp backup.tar.gz root@${window.location.hostname}:${data.folder}/`} />}
          <div className="flex flex-wrap items-end gap-x-6 gap-y-4">
            {data.folder && (
              <dl className="grid gap-2 min-w-0">
                <dt className="text-muted">{translate(locale, 'xwhmServer.transferInbox.folderServer')}</dt>
                <dd><Bdi className="font-mono wrap-anywhere">{data.folder}</Bdi></dd>
              </dl>
            )}
            <Button
              variant="secondary"
              leadingIcon={<RefreshCw className="size-4" />}
              loading={refreshing}
              onClick={() => {
                setRefreshing(true)
                void reload().finally(() => setRefreshing(false))
              }}
            >
              {translate(locale, 'xwhmServer.transferInbox.refreshList')}
            </Button>
          </div>
          {stale && (
            <p role="alert" className="text-warn">
              {translate(locale, 'xwhmServer.transferInbox.couldNotRefreshFolderList')}
            </p>
          )}
          <InboxFileList listing={data} disabled={busy || !enabled} onInspect={onInspect} />
        </>
      )}
    </div>
  )
}
