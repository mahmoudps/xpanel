import { Copy, Download, Trash2, Upload } from 'lucide-react'
import { useRef, useState } from 'react'
import {
  Bdi,
  Button,
  Card,
  CardBody,
  CardHeader,
  ConfirmDialog,
  ErrorState,
  Field,
  Form,
  Input,
  ScrollRegion,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { builtInThemeLabel, extractErrorInfo, formatTimestamp } from './shared.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface ThemeRow {
  readonly id: string
  /** None for a built-in theme and for a package that cannot be read. */
  readonly name: string | null
  readonly version: string | null
  readonly base: string | null
  readonly builtIn: boolean
  readonly state: 'installed' | 'invalid'
  readonly sha256: string | null
  readonly installedAt: string | null
  readonly installedBy: string | null
}

interface ThemesResponse {
  readonly themes: readonly ThemeRow[]
  readonly limits: { readonly bytes: number; readonly packages: number; readonly name: number }
}

/** Root's theme packages: install a checked token package, clone one, download it or remove it. */
export function ThemePackagesCard({ locale }: { readonly locale: LocaleCode }) {
  const { pushToast } = useToast()
  const { data, loading, error: loadError, reload } = useLiveResource((signal) =>
    apiGet<ThemesResponse>('/api/server/themes', { signal }),
  )
  const error = loadError ? extractErrorInfo(loadError, locale) : null
  const fileRef = useRef<HTMLInputElement>(null)
  const [query, setQuery] = useState('')
  const [busy, setBusy] = useState(false)
  const [cloneFrom, setCloneFrom] = useState<ThemeRow | null>(null)
  const [cloneId, setCloneId] = useState('')
  const [cloneName, setCloneName] = useState('')
  const [removing, setRemoving] = useState<ThemeRow | null>(null)

  const fail = (title: string, err: unknown) => {
    const info = extractErrorInfo(err, locale)
    pushToast({ tone: 'bad', title, description: info.message })
  }

  const install = async (file: File) => {
    setBusy(true)
    try {
      let body: unknown
      try {
        body = JSON.parse(await file.text())
      } catch {
        pushToast({
          tone: 'bad',
          title: translate(locale, 'xwhmServer.themePackagesCard.notThemePackage'),
          description: translate(locale, 'xwhmServer.themePackagesCard.fileNotValidJson'),
        })
        return
      }
      await apiPost<ThemesResponse>('/api/server/themes', body)
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.themePackagesCard.themeInstalled') })
      reload()
    } catch (err) {
      fail(translate(locale, 'xwhmServer.themePackagesCard.themeNotInstalled'), err)
    } finally {
      setBusy(false)
      if (fileRef.current) fileRef.current.value = ''
    }
  }

  const clone = async () => {
    if (!cloneFrom) return
    setBusy(true)
    try {
      await apiPost<ThemesResponse>(`/api/server/themes/${encodeURIComponent(cloneFrom.id)}/clone`, {
        id: cloneId.trim(),
        name: cloneName.trim(),
      })
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.themePackagesCard.themeCopied') })
      setCloneFrom(null)
      reload()
    } catch (err) {
      fail(translate(locale, 'xwhmServer.themePackagesCard.themeNotCopied'), err)
    } finally {
      setBusy(false)
    }
  }

  const remove = async () => {
    if (!removing) return
    try {
      await apiDelete<ThemesResponse>(`/api/server/themes/${encodeURIComponent(removing.id)}`)
      pushToast({ tone: 'ok', title: translate(locale, 'xwhmServer.themePackagesCard.themeRemoved') })
      reload()
    } catch (err) {
      fail(translate(locale, 'xwhmServer.themePackagesCard.themeNotRemoved'), err)
    } finally {
      setRemoving(null)
    }
  }

  const installed = data ? data.themes.filter((t) => !t.builtIn).length : 0
  const labelOf = (theme: ThemeRow) => theme.name ?? (theme.builtIn ? builtInThemeLabel(theme.id, locale) : theme.id)
  const wanted = query.trim().toLowerCase()
  const found = data?.themes.filter((theme) => `${labelOf(theme)} ${theme.id}`.toLowerCase().includes(wanted)) ?? []

  return (
    <Card>
      <CardHeader
        title={translate(locale, 'xwhmServer.themePackagesCard.themePackages')}
        subtitle={
          data
            ? translate(locale, 'xwhmServer.themePackagesCard.installedPackagesInstalledEachPerson', { installed, packages: data.limits.packages })
            : undefined
        }
        actions={
          <>
            <input
              ref={fileRef}
              type="file"
              accept="application/json,.json"
              className="hidden"
              aria-hidden="true"
              tabIndex={-1}
              onChange={(e) => {
                const f = e.target.files?.[0]
                if (f) void install(f)
              }}
            />
            <Button
              variant="secondary"
              leadingIcon={<Upload className="size-4" />}
              disabled={busy || !data}
              onClick={() => fileRef.current?.click()}
            >
              {translate(locale, 'xwhmServer.themePackagesCard.installPackage')}
            </Button>
          </>
        }
      />
      <CardBody>
        {loading ? (
          <Skeleton heightClass="h-24" />
        ) : error ? (
          <ErrorState message={error.message} unknownOutcome={error.unknownOutcome} onRetry={() => reload()} />
        ) : (
          <ScrollRegion label={translate(locale, 'xwhmServer.themePackagesCard.themePackages')} count={found.length} query={query} onQuery={setQuery}>
            <ul className="divide-y divide-line">
              {found.map((theme) => (
                <li key={theme.id} className="space-y-1 py-3 first:pt-0 last:pb-0">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-medium">{labelOf(theme)}</span>
                      <StatusBadge
                        tone={theme.builtIn ? 'neutral' : theme.state === 'installed' ? 'ok' : 'bad'}
                        label={
                          theme.builtIn
                            ? translate(locale, 'xwhmServer.themePackagesCard.built')
                            : theme.state === 'installed'
                              ? translate(locale, 'xwhmServer.themePackagesCard.installed')
                              : translate(locale, 'xwhmServer.common.invalid')
                        }
                      />
                    </div>
                    <div className="mt-1 text-sm text-muted">
                      <Bdi>{theme.id}</Bdi>
                      {theme.version ? (
                        <>
                          {' · '}
                          <Bdi>{theme.version}</Bdi>
                        </>
                      ) : null}
                      {theme.installedAt ? ` · ${formatTimestamp(theme.installedAt, locale)}` : null}
                    </div>
                  </div>
                  <div className="-ms-3 flex flex-wrap gap-2">
                    <Button
                      variant="ghost"
                      size="sm"
                      leadingIcon={<Copy className="size-4" />}
                      disabled={busy || theme.state !== 'installed'}
                      onClick={() => {
                        setCloneFrom(theme)
                        setCloneId('')
                        setCloneName('')
                      }}
                    >
                      {translate(locale, 'xwhmServer.common.copy')}
                    </Button>
                    {theme.builtIn || theme.state !== 'installed' ? null : (
                      <Button
                        variant="ghost"
                        size="sm"
                        leadingIcon={<Download className="size-4" />}
                        onClick={() => {
                          window.location.href = `/api/server/themes/${encodeURIComponent(theme.id)}/package`
                        }}
                      >
                        {translate(locale, 'xwhmServer.themePackagesCard.download')}
                      </Button>
                    )}
                    {theme.builtIn ? null : (
                      <Button
                        variant="ghost"
                        size="sm"
                        leadingIcon={<Trash2 className="size-4" />}
                        disabled={busy}
                        onClick={() => setRemoving(theme)}
                      >
                        {translate(locale, 'xwhmServer.common.remove')}
                      </Button>
                    )}
                  </div>
                  {cloneFrom?.id === theme.id ? (
                    <Form
                      className="grid grid-cols-1 gap-4 pt-2 sm:grid-cols-2"
                      onSubmit={(e) => {
                        e.preventDefault()
                        void clone()
                      }}
                    >
                      <Field label={translate(locale, 'xwhmServer.themePackagesCard.newThemeId')} required>
                        {({ id }) => (
                          <Input
                            id={id}
                            value={cloneId}
                            onChange={(e) => setCloneId(e.target.value)}
                            dir="ltr"
                            pattern="[a-z0-9-]{2,32}"
                            required
                          />
                        )}
                      </Field>
                      <Field label={translate(locale, 'xwhmServer.common.name')} required>
                        {({ id }) => (
                          <Input
                            id={id}
                            value={cloneName}
                            onChange={(e) => setCloneName(e.target.value)}
                            maxLength={data?.limits.name}
                            required
                          />
                        )}
                      </Field>
                      <div className="flex flex-wrap gap-2 sm:col-span-2">
                        <Button type="submit" disabled={busy}>
                          {translate(locale, 'xwhmServer.themePackagesCard.createCopy')}
                        </Button>
                        <Button variant="ghost" type="button" onClick={() => setCloneFrom(null)}>
                          {translate(locale, 'common.cancel')}
                        </Button>
                      </div>
                    </Form>
                  ) : null}
                </li>
              ))}
            </ul>
          </ScrollRegion>
        )}
      </CardBody>
      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(open) => {
          if (!open) setRemoving(null)
        }}
        title={translate(locale, 'xwhmServer.themePackagesCard.removeThemePackage')}
        description={translate(locale, 'xwhmServer.themePackagesCard.peopleWhoChoseReturnBuiltin')}
        targetLabel={removing ? removing.name ?? removing.id : ''}
        confirmLabel={translate(locale, 'xwhmServer.common.remove')}
        destructive
        onConfirm={remove}
      />
    </Card>
  )
}
