import { useMemo, useState } from 'react'
import { Button } from '../../../components/Button.tsx'
import { Combobox } from '../../../components/Combobox.tsx'
import { ConfirmDialog } from '../../../components/ConfirmDialog.tsx'
import { DataTable, type DataTableColumn } from '../../../components/DataTable.tsx'
import { Select, type SelectOption } from '../../../components/Select.tsx'
import { StatusBadge } from '../../../components/StatusBadge.tsx'
import { useToast } from '../../../components/Toast.tsx'
import { apiPost } from '../../../lib/api-client.ts'
import { formatNumber } from '../../../lib/formatters.ts'
import { useI18n } from '../../../lib/i18n.tsx'
import { ApiErrorBanner, parseActionFailure, Tech, type ParsedApiFailure } from './shared.tsx'
import './messages.ts'

export interface PhpDomainRow {
  readonly name: string
  readonly account: string | null
  readonly version: string
  readonly handler: string
  readonly inherited: boolean
  /** What the old server kept from this site, beside the functions every exception can free. */
  readonly disabledFunctions: readonly string[]
}

export interface PhpDomainAssignmentsProps {
  readonly domains: readonly PhpDomainRow[]
  readonly versions: readonly { readonly version: string; readonly fpmInstalled: boolean }[]
  readonly defaultVersion: string
  /** The host observation an assignment is bound to; without it nothing can be changed. */
  readonly revision: string | null
  readonly onChanged: () => Promise<void>
}

/** A change to this many domains or more is confirmed first. */
const LARGE_CHANGE = 10

interface PendingChange {
  readonly names: readonly string[]
  readonly version: string
  readonly done?: () => void
}

/**
 * The versions a domain can move to: those with PHP-FPM on this host, the server default marked.
 * A domain's current version without PHP-FPM is shown first and cannot be chosen.
 */
export function phpVersionOptions(
  installed: readonly string[],
  defaultVersion: string,
  t: (key: string, vars?: Record<string, string | number>) => string,
  current?: string,
): SelectOption[] {
  // Only a bare "PHP X.Y" is isolated left-to-right; a label with words follows the reader's direction.
  const options: SelectOption[] = installed.map(version =>
    version === defaultVersion
      ? { value: version, label: t('xwhmSoftware.phpAssign.versionDefault', { version }) }
      : { value: version, label: `PHP ${version}`, technical: true },
  )
  if (current && !installed.includes(current)) {
    options.unshift({ value: current, label: t('xwhmSoftware.phpAssign.versionNoFpm', { version: current }), disabled: true })
  }
  return options
}

export function PhpDomainAssignments({ domains, versions, defaultVersion, revision, onChanged }: PhpDomainAssignmentsProps) {
  const { locale, t } = useI18n()
  const { pushToast } = useToast()
  const [account, setAccount] = useState('')
  const [saving, setSaving] = useState<ReadonlySet<string>>(() => new Set())
  const [error, setError] = useState<ParsedApiFailure | null>(null)
  const [bulkVersion, setBulkVersion] = useState('')
  const [confirm, setConfirm] = useState<PendingChange | null>(null)

  const installed = useMemo(() => versions.filter(v => v.fpmInstalled).map(v => v.version), [versions])
  const versionOptions = (current?: string) => phpVersionOptions(installed, defaultVersion, t, current)
  const chosenBulk = installed.includes(bulkVersion) ? bulkVersion : (installed.includes(defaultVersion) ? defaultVersion : (installed[0] ?? ''))
  const canChange = Boolean(revision) && installed.length > 0

  const accounts = useMemo(
    () => [...new Set(domains.map(d => d.account).filter((a): a is string => Boolean(a)))].sort(),
    [domains],
  )
  const shownAccount = accounts.includes(account) ? account : ''
  const rows = useMemo(() => (shownAccount ? domains.filter(d => d.account === shownAccount) : domains), [domains, shownAccount])

  const apply = async ({ names, version, done }: PendingChange) => {
    if (!revision) return
    setSaving(prev => new Set([...prev, ...names]))
    setError(null)
    try {
      const res = await apiPost<{ changed: readonly string[] }>('/api/server/php/assign', {
        domains: names,
        version,
        expectedRevision: revision,
      })
      const count = res.changed.length
      pushToast({
        tone: 'ok',
        title:
          count === 0
            ? t('xwhmSoftware.phpAssign.alreadyOnVersion', { version })
            : count === 1
              ? t('xwhmSoftware.phpAssign.movedOne', { domain: res.changed[0] ?? '', version })
              : t('xwhmSoftware.phpAssign.movedMany', { count: formatNumber(count, locale), version }),
      })
      done?.()
    } catch (err) {
      setError(parseActionFailure(err, locale, t('xwhmSoftware.phpAssign.confirmAction')))
    } finally {
      setSaving(prev => {
        const next = new Set(prev)
        for (const name of names) next.delete(name)
        return next
      })
      await onChanged()
    }
  }

  const request = (change: PendingChange) => {
    if (change.names.length >= LARGE_CHANGE) setConfirm(change)
    else void apply(change)
  }

  const columns: DataTableColumn<PhpDomainRow>[] = [
    {
      id: 'name',
      header: t('xwhmSoftware.phpAssign.domain'),
      cell: r => <Tech>{r.name}</Tech>,
      sortValue: r => r.name,
      mobileRole: 'primary',
    },
    {
      id: 'account',
      header: t('xwhmSoftware.phpAssign.account'),
      cell: r => (r.account ? <Tech>{r.account}</Tech> : <span className="text-muted">—</span>),
      sortValue: r => r.account ?? '',
      mobileRole: 'secondary',
    },
    {
      id: 'version',
      header: t('xwhmSoftware.phpAssign.version'),
      cell: r => (
        <div className="w-48 max-w-full">
          <Select
            value={r.version}
            onValueChange={version => request({ names: [r.name], version })}
            options={versionOptions(r.version)}
            ariaLabel={t('xwhmSoftware.phpAssign.versionFor', { domain: r.name })}
            disabled={!canChange || saving.has(r.name)}
          />
        </div>
      ),
      sortValue: r => r.version,
      mobileRole: 'metric',
    },
    {
      id: 'handler',
      header: t('xwhmSoftware.phpAssign.handler'),
      cell: r => <Tech>{r.handler}</Tech>,
    },
    {
      id: 'pool',
      header: t('xwhmSoftware.phpAssign.pool'),
      cell: r =>
        r.inherited ? (
          <StatusBadge tone="neutral" label={t('xwhmSoftware.phpAssign.poolDefaults')} />
        ) : (
          <StatusBadge tone="info" label={t('xwhmSoftware.phpAssign.poolCustom')} />
        ),
    },
  ]

  return (
    <div className="space-y-4">
      <ApiErrorBanner error={error} locale={locale} />
      <DataTable
        rows={rows}
        columns={columns}
        getRowId={r => r.name}
        getRowLabel={r => r.name}
        selectable={canChange}
        matchingSelection={{ scope: shownAccount, label: t('xwhmSoftware.phpAssign.selectMatching') }}
        searchPlaceholder={t('xwhmSoftware.phpAssign.search')}
        searchMatcher={(r, q) => r.name.toLowerCase().includes(q)}
        toolbarExtra={
          accounts.length > 1 && (
            <div className="w-56">
              <Combobox
                value={shownAccount}
                onChange={setAccount}
                ariaLabel={`${t('xwhmSoftware.phpAssign.filterAccount')}: ${shownAccount || t('xwhmSoftware.phpAssign.allAccounts')}`}
                placeholder={t('xwhmSoftware.phpAssign.allAccounts')}
                searchPlaceholder={t('xwhmSoftware.phpAssign.searchAccount')}
                options={[
                  { value: '', label: t('xwhmSoftware.phpAssign.allAccounts') },
                  ...accounts.map(a => ({ value: a, label: a })),
                ]}
              />
            </div>
          )
        }
        bulkContent={(selected, clearSelection) => (
          <>
            <span className="text-[13px] leading-[20px] font-semibold text-text-2">
              {t('xwhmSoftware.phpAssign.setVersion')}
            </span>
            <div className="w-48">
              <Select
                value={chosenBulk}
                onValueChange={setBulkVersion}
                options={versionOptions()}
                ariaLabel={t('xwhmSoftware.phpAssign.setVersion')}
                disabled={saving.size > 0}
              />
            </div>
            <Button
              size="sm"
              variant="primary"
              loading={saving.size > 0}
              disabled={!canChange || !chosenBulk || saving.size > 0}
              onClick={() => request({ names: selected.map(r => r.name), version: chosenBulk, done: clearSelection })}
            >
              {t('common.apply')}
            </Button>
          </>
        )}
        emptyTitle={t('xwhmSoftware.phpAssign.emptyTitle')}
        emptyDescription={t('xwhmSoftware.phpAssign.emptyBody')}
      />
      <ConfirmDialog
        targetLabel={confirm?.names.join(', ') ?? ''}
        reversible
        open={confirm !== null}
        onOpenChange={open => {
          if (!open) setConfirm(null)
        }}
        title={t('xwhmSoftware.phpAssign.confirmTitle', {
          count: formatNumber(confirm?.names.length ?? 0, locale),
          version: confirm?.version ?? '',
        })}
        description={t('xwhmSoftware.phpAssign.confirmBody')}
        confirmLabel={t('xwhmSoftware.phpAssign.confirmAction')}
        onConfirm={async () => {
          if (confirm) await apply(confirm)
          setConfirm(null)
        }}
      />
    </div>
  )
}
