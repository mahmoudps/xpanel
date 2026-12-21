import { RefreshCw } from 'lucide-react'
import { useState } from 'react'
import {
  Bdi,
  Button,
  DataTable,
  EmptyState,
  ErrorState,
  IsolatedText,
  Skeleton,
  type DataTableColumn,
} from '../../../components/index.ts'
import { apiGet } from '../../../lib/api-client.ts'
import { formatBytes, formatDateTime } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { useLiveResource } from '../../../lib/live-resource.ts'
import { bi, extractErrorInfo } from './shared.tsx'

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
  const { t, locale } = useI18n()
  const folder = listing.folder ?? ''
  if (listing.files.length === 0) {
    return (
      <EmptyState
        title={bi(locale, 'The folder is empty', 'المجلد فارغ')}
        description={folder && (
          <IsolatedText
            text={bi(
              locale,
              `Copy a backup into ${folder}, then refresh the list.`,
              `انسخ نسخة احتياطية إلى ${folder} ثم حدّث القائمة.`,
            )}
            tokens={[folder]}
          />
        )}
      />
    )
  }
  const columns: DataTableColumn<InboxFile>[] = [
    {
      id: 'name',
      header: bi(locale, 'Backup file', 'ملف النسخة الاحتياطية'),
      cell: file => <Bdi className="font-mono font-medium wrap-anywhere">{file.name}</Bdi>,
      mobileRole: 'primary',
    },
    {
      id: 'modifiedAt',
      header: bi(locale, 'Last modified', 'آخر تعديل'),
      cell: file => <span data-ds-ts="true"><Bdi>{formatDateTime(file.modifiedAt * 1000, locale)}</Bdi></span>,
      mobileRole: 'secondary',
    },
    {
      id: 'bytes',
      header: bi(locale, 'Size', 'الحجم'),
      numeric: true,
      cell: file => formatBytes(file.bytes, locale),
      mobileRole: 'metric',
    },
    {
      id: 'actions',
      header: t('common.actions'),
      align: 'end',
      mobileRole: 'actions',
      cell: file => (
        <Button
          variant="secondary"
          size="sm"
          aria-label={`${bi(locale, 'Inspect', 'فحص')} ${file.name}`}
          disabled={disabled}
          onClick={() => onInspect(file.name)}
        >
          {bi(locale, 'Inspect', 'فحص')}
        </Button>
      ),
    },
  ]
  return (
    <DataTable
      rows={listing.files}
      columns={columns}
      getRowId={file => file.name}
      getRowLabel={file => file.name}
      searchable={listing.files.length > 10}
      scrollRegionLabel={bi(locale, 'Backups in the server folder', 'النسخ الاحتياطية في مجلد الخادم')}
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
        {bi(locale, 'Or choose a backup already on this server', 'أو اختيار نسخة احتياطية موجودة على هذا الخادم')}
      </h3>
      <p className="text-sm text-muted">
        <IsolatedText
          text={bi(
            locale,
            `Use this for a backup larger than ${limit}. Copy it into this folder as root, with scp or rsync, then choose it here.`,
            `استخدم هذه الطريقة لنسخة احتياطية أكبر من ${limit}. انسخها إلى هذا المجلد بحساب root باستخدام scp أو rsync، ثم اخترها هنا.`,
          )}
          tokens={[limit, 'scp', 'rsync']}
        />
      </p>
      {error ? (
        <ErrorState message={extractErrorInfo(error, locale).message} onRetry={() => void reload()} />
      ) : loading || !data ? (
        <Skeleton heightClass="h-24" />
      ) : (
        <>
          {data.folder && (
            <dl className="grid gap-2 min-w-0">
              <dt className="text-muted">{bi(locale, 'Folder on this server', 'المجلد على هذا الخادم')}</dt>
              <dd><Bdi className="font-mono wrap-anywhere">{data.folder}</Bdi></dd>
            </dl>
          )}
          <div>
            <Button
              variant="secondary"
              leadingIcon={<RefreshCw className="size-4" />}
              loading={refreshing}
              onClick={() => {
                setRefreshing(true)
                void reload().finally(() => setRefreshing(false))
              }}
            >
              {bi(locale, 'Refresh the list', 'تحديث القائمة')}
            </Button>
          </div>
          {stale && (
            <p role="alert" className="text-warn">
              {bi(locale, 'Could not refresh the folder list. It shows the last successful read.', 'تعذّر تحديث قائمة المجلد. المعروض هو آخر قراءة ناجحة.')}
            </p>
          )}
          <InboxFileList listing={data} disabled={busy || !enabled} onInspect={onInspect} />
        </>
      )}
    </div>
  )
}
