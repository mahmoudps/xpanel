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
  Input,
  Skeleton,
  StatusBadge,
  useToast,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPost } from '../../../lib/api-client.ts'
import { useLiveResource } from '../../../lib/live-resource.ts'
import type { LocaleCode } from '../../../lib/types.ts'
import { bi, builtInThemeLabel, extractErrorInfo, formatTimestamp } from './shared.tsx'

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
          title: bi(locale, 'Not a theme package', 'ليست حزمة سمة'),
          description: bi(locale, 'The file is not valid JSON.', 'الملف ليس بصيغة JSON صحيحة.'),
        })
        return
      }
      await apiPost<ThemesResponse>('/api/server/themes', body)
      pushToast({ tone: 'ok', title: bi(locale, 'Theme installed', 'تم تثبيت السمة') })
      reload()
    } catch (err) {
      fail(bi(locale, 'Theme not installed', 'لم يتم تثبيت السمة'), err)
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
      pushToast({ tone: 'ok', title: bi(locale, 'Theme copied', 'تم نسخ السمة') })
      setCloneFrom(null)
      reload()
    } catch (err) {
      fail(bi(locale, 'Theme not copied', 'لم يتم نسخ السمة'), err)
    } finally {
      setBusy(false)
    }
  }

  const remove = async () => {
    if (!removing) return
    try {
      await apiDelete<ThemesResponse>(`/api/server/themes/${encodeURIComponent(removing.id)}`)
      pushToast({ tone: 'ok', title: bi(locale, 'Theme removed', 'تمت إزالة السمة') })
      reload()
    } catch (err) {
      fail(bi(locale, 'Theme not removed', 'لم تتم إزالة السمة'), err)
    } finally {
      setRemoving(null)
    }
  }

  const installed = data ? data.themes.filter((t) => !t.builtIn).length : 0

  return (
    <Card>
      <CardHeader
        title={bi(locale, 'Theme packages', 'حزم السمات')}
        subtitle={
          data
            ? bi(
                locale,
                `${installed} of ${data.limits.packages} installed. Each person picks a theme in My preferences.`,
                `${installed} من ${data.limits.packages} مثبتة. يختار كل شخص سمته من تفضيلاتي.`,
              )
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
              {bi(locale, 'Install package', 'تثبيت حزمة')}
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
          <ul className="divide-y divide-[var(--color-border)]">
            {data?.themes.map((theme) => (
              <li key={theme.id} className="flex flex-wrap items-center gap-4 py-4 first:pt-0 last:pb-0">
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-medium">{theme.name ?? (theme.builtIn ? builtInThemeLabel(theme.id, locale) : theme.id)}</span>
                    <StatusBadge
                      tone={theme.builtIn ? 'neutral' : theme.state === 'installed' ? 'ok' : 'bad'}
                      label={
                        theme.builtIn
                          ? bi(locale, 'Built in', 'مدمجة')
                          : theme.state === 'installed'
                            ? bi(locale, 'Installed', 'مثبتة')
                            : bi(locale, 'Invalid', 'غير صالحة')
                      }
                    />
                  </div>
                  <div className="mt-2 text-sm text-[var(--color-text-muted)]">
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
                <div className="flex flex-wrap gap-2">
                  <Button
                    variant="ghost"
                    leadingIcon={<Copy className="size-4" />}
                    disabled={busy || theme.state !== 'installed'}
                    onClick={() => {
                      setCloneFrom(theme)
                      setCloneId('')
                      setCloneName('')
                    }}
                  >
                    {bi(locale, 'Copy', 'نسخ')}
                  </Button>
                  {theme.builtIn || theme.state !== 'installed' ? null : (
                    <Button
                      variant="ghost"
                      leadingIcon={<Download className="size-4" />}
                      onClick={() => {
                        window.location.href = `/api/server/themes/${encodeURIComponent(theme.id)}/package`
                      }}
                    >
                      {bi(locale, 'Download', 'تنزيل')}
                    </Button>
                  )}
                  {theme.builtIn ? null : (
                    <Button
                      variant="ghost"
                      leadingIcon={<Trash2 className="size-4" />}
                      disabled={busy}
                      onClick={() => setRemoving(theme)}
                    >
                      {bi(locale, 'Remove', 'إزالة')}
                    </Button>
                  )}
                </div>
                {cloneFrom?.id === theme.id ? (
                  <form
                    className="grid w-full grid-cols-1 gap-4 sm:grid-cols-[1fr_1fr_auto] sm:items-end"
                    onSubmit={(e) => {
                      e.preventDefault()
                      void clone()
                    }}
                  >
                    <Field label={bi(locale, 'New theme ID', 'معرّف السمة الجديدة')} required>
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
                    <Field label={bi(locale, 'Name', 'الاسم')} required>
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
                    <div className="flex gap-2">
                      <Button type="submit" disabled={busy}>
                        {bi(locale, 'Create copy', 'إنشاء نسخة')}
                      </Button>
                      <Button variant="ghost" type="button" onClick={() => setCloneFrom(null)}>
                        {bi(locale, 'Cancel', 'إلغاء')}
                      </Button>
                    </div>
                  </form>
                ) : null}
              </li>
            ))}
          </ul>
        )}
      </CardBody>
      <ConfirmDialog
        reversible={false}
        open={removing !== null}
        onOpenChange={(open) => {
          if (!open) setRemoving(null)
        }}
        title={bi(locale, 'Remove theme package', 'إزالة حزمة السمة')}
        description={bi(
          locale,
          'People who chose it return to the built-in theme. This cannot be undone, but you can install it again.',
          'يعود من اختارها إلى السمة المدمجة. لا يمكن التراجع، لكن يمكنك تثبيتها من جديد.',
        )}
        targetLabel={removing ? removing.name ?? removing.id : ''}
        confirmLabel={bi(locale, 'Remove', 'إزالة')}
        destructive
        onConfirm={remove}
      />
    </Card>
  )
}
