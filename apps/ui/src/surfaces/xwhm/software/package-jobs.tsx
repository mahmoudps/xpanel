import { useState } from 'react'
import { Bdi } from '../../../components/Bdi.tsx'
import { Button } from '../../../components/Button.tsx'
import { useI18n } from '../../../lib/i18n.tsx'
import './messages.ts'

export type ReviewChange = (action: 'install' | 'remove', id: string, names?: readonly string[]) => void

interface Bundle {
  readonly id: string
  readonly name: string
  readonly packages: readonly string[]
  readonly installed: readonly { readonly name: string; readonly versions: readonly string[] }[]
}

/** The packages that the panel itself needs, for which the server refuses a change. It names each at the start of a sentence. */
export function neededByPanel({ blockers, packageNames, packages }: {
  readonly blockers: readonly string[]
  readonly packageNames: readonly string[]
  readonly packages: { readonly remove: readonly { readonly name: string }[] }
}): readonly string[] {
  const names = new Set([...packageNames, ...packages.remove.map(item => item.name)])
  return [...names].filter(name => blockers.some(blocker => blocker.startsWith(`${name} `)))
}

/** The two operations have separate selections. Only missing packages start selected. */
export function BundlePackages({ row, disabled, review }: {
  readonly row: Bundle
  readonly disabled: boolean
  readonly review: ReviewChange
}) {
  const { t } = useI18n()
  const versions = new Map(row.installed.map(pkg => [pkg.name, pkg.versions.join(', ')]))
  const missing = row.packages.filter(name => !versions.has(name))
  const [checked, setChecked] = useState<readonly string[]>(missing)
  const install = checked.filter(name => !versions.has(name))
  const remove = checked.filter(name => versions.has(name))
  return (
    <details className="text-start">
      <summary className="cursor-pointer rounded-control font-semibold text-accent py-2 max-sm:-my-1 max-sm:py-3">
        {t('xwhmSoftware.softwareCenter.choose')}
      </summary>
      <fieldset className="mt-2 grid gap-4" disabled={disabled}>
        <legend className="sr-only">{row.name}</legend>
        {row.packages.map(name => (
          <label key={name} className="flex items-center gap-2 min-h-[44px] cursor-pointer">
            <input
              type="checkbox"
              className="size-4 accent-accent shrink-0"
              checked={checked.includes(name)}
              onChange={event => {
                const selected = event.currentTarget.checked
                setChecked(list => selected ? [...list, name] : list.filter(pkg => pkg !== name))
              }}
            />
            <span className="grid gap-2 min-w-0 wrap-anywhere">
              <Bdi className="font-mono">{name}</Bdi>
              <span className="text-[13px] text-muted">
                {versions.has(name) ? <>{t('xwhmSoftware.softwareCenter.installed')} <Bdi>{versions.get(name)}</Bdi></> : t('xwhmSoftware.softwareCenter.missing')}
              </span>
            </span>
          </label>
        ))}
        <div className="mt-2 flex flex-wrap gap-2">
          <Button size="sm" variant="primary" disabled={!install.length} onClick={() => review('install', row.id, install)}>
            {install.length === missing.length ? t('xwhmSoftware.softwareCenter.complete') : t('xwhmSoftware.softwareCenter.installSelected')}
          </Button>
          <Button size="sm" variant="danger" disabled={!remove.length} onClick={() => review('remove', row.id, remove)}>
            {t('xwhmSoftware.softwareCenter.removeSelected')}
          </Button>
        </div>
      </fieldset>
    </details>
  )
}
