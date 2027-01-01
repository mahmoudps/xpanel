import {
  Activity,
  BookOpen,
  Code2,
  Database,
  FolderOpen,
  Globe2,
  GraduationCap,
  LayoutDashboard,
  Newspaper,
  ShieldCheck,
  ShoppingCart,
  Workflow,
  type LucideIcon,
} from 'lucide-react'
import { useState } from 'react'
import { ErrorState, Field, Input, Select } from '../components/index.ts'
import { loadNamespace, useI18n } from '../lib/i18n.tsx'
import { FormDialog } from './FormDialog.tsx'

await loadNamespace('applications')

interface OfferedBase {
  readonly id: string
  readonly name: string
  readonly category: string
  readonly website: string
  readonly license: string
  readonly summary: { readonly en: string; readonly ar: string }
  /** The newest first. */
  readonly versions: readonly string[]
}

/** An application of the signed index that runs in a PHP site. */
export interface SiteApplicationOffer extends OfferedBase {
  readonly kind: 'site'
  readonly database: boolean
  /** The folder of the application its site serves; such a one needs a site of its own. */
  readonly servedFolder: string | null
  readonly phpMinimum: string
  readonly phpMaximum: string
  /** Its administration asks for the e-mail address instead of the user name. */
  readonly signInWith: 'email' | null
}

export interface ContainerApplicationOffer extends OfferedBase {
  readonly kind: 'container'
  readonly port: number
  readonly memoryMb: number
  /** What to do once it runs. */
  /** What the panel made up for it, such as the first password: the names, not the values. */
  readonly secrets: readonly string[]
  readonly firstSteps: { readonly en: string; readonly ar: string }
}

export interface ApplicationSite {
  readonly id: string
  readonly name: string
  readonly php: string
  readonly address: string
}

export interface InstalledApplication {
  readonly id: string
  readonly application: string
  readonly name: string
  readonly domainId: string
  readonly domain: string
  readonly path: string
  readonly folder: string
  readonly database: string | null
  readonly address: string
  readonly adminAddress: string | null
  readonly version: string | null
  readonly nextVersion: string | null
  readonly managedBy: string | null
  readonly createdAt: string
  /** The job that changes it now. */
  readonly jobId: string | null
}

export interface AccountApplications {
  /** Whether this server holds a signed index. */
  readonly indexRead: boolean
  readonly applications: readonly SiteApplicationOffer[]
  readonly sites: readonly ApplicationSite[]
  readonly installed: readonly InstalledApplication[]
}

export interface InstallRequest {
  readonly action: 'install'
  readonly application: string
  readonly version: string
  readonly domainId: string
  readonly path: string
  readonly title: string
  readonly adminName: string
  readonly adminEmail: string
  readonly adminPassword: string
}

const ICONS: Readonly<Record<string, LucideIcon>> = {
  blog: Newspaper,
  site: Globe2,
  shop: ShoppingCart,
  learning: GraduationCap,
  files: FolderOpen,
  wiki: BookOpen,
  automation: Workflow,
  monitoring: Activity,
  development: Code2,
  data: Database,
  security: ShieldCheck,
  office: LayoutDashboard,
}

/** What an application is for, as a picture beside its name. */
export function ApplicationIcon({ category }: { readonly category: string }) {
  const Icon = ICONS[category] ?? LayoutDashboard
  return (
    <span className="grid size-10 shrink-0 place-items-center rounded-(--radius-control-val) bg-accent-soft text-accent" aria-hidden="true">
      <Icon className="size-5" />
    </span>
  )
}

/** `8.4` as a number that compares: PHP has never had a minor version above 9. */
const php = (version: string) => Number.parseFloat(version)

const fits = (app: SiteApplicationOffer, site: ApplicationSite) =>
  php(site.php) >= php(app.phpMinimum) && php(site.php) <= php(app.phpMaximum)

interface InstallApplicationDialogProps {
  readonly app: SiteApplicationOffer
  readonly sites: readonly ApplicationSite[]
  readonly installed: readonly InstalledApplication[]
  readonly email?: string
  readonly onClose: () => void
  /** Resolves once the server took the request; the installation itself goes on as a job. */
  readonly onInstall: (request: InstallRequest) => Promise<unknown>
}

export function InstallApplicationDialog({ app, sites, installed, email = '', onClose, onInstall }: InstallApplicationDialogProps) {
  const { t } = useI18n()
  const wholeSite = app.servedFolder !== null
  const taken = (site: ApplicationSite, path: string) => installed.some(one => one.domainId === site.id && one.path === path)
  const [siteId, setSiteId] = useState(() =>
    (sites.find(site => fits(app, site) && !taken(site, '')) ?? sites.find(site => fits(app, site)) ?? sites[0])?.id ?? '')
  const [path, setPath] = useState('')
  const [version, setVersion] = useState(app.versions[0] ?? '')
  const [title, setTitle] = useState('')
  const [adminName, setAdminName] = useState('')
  const [adminEmail, setAdminEmail] = useState(email)
  const [adminPassword, setAdminPassword] = useState('')
  const site = sites.find(one => one.id === siteId)
  const folder = wholeSite ? '' : path.trim().replace(/^\/+|\/+$/g, '')
  const phpFits = !!site && fits(app, site)
  const free = !!site && !taken(site, folder)
  const folderIsName = /^([A-Za-z0-9][\w.-]*(\/[A-Za-z0-9][\w.-]*){0,2})?$/.test(folder)

  return (
    <FormDialog title={t('applications.installTitle', { name: app.name })} submitLabel={t('applications.install')} onClose={onClose}
      description={site ? t('applications.opensAt', { address: folder ? `${site.address}/${folder}` : site.address }) : undefined}
      ready={phpFits && free && folderIsName && !!title.trim() && /^[A-Za-z][A-Za-z0-9]{2,29}$/.test(adminName) && adminEmail.includes('@') && adminPassword.length >= 12}
      onSubmit={() => onInstall({
        action: 'install', application: app.id, version, domainId: siteId, path: folder, title: title.trim(),
        adminName, adminEmail: adminEmail.trim(), adminPassword,
      })}>
      {site && !phpFits && (
        <ErrorState tone="warn" title={t('applications.phpTitle', { minimum: app.phpMinimum, maximum: app.phpMaximum, name: app.name })}
          message={t('applications.phpDesc', { php: site.php })} />
      )}
      {site && !free && <ErrorState tone="warn" title={t('applications.takenTitle')} message={t(wholeSite ? 'applications.takenSite' : 'applications.takenFolder')} />}
      <Field label={t('applications.site')} required hint={wholeSite ? t('applications.wholeSite') : undefined}>
        {({ id, describedBy }) => (
          <Select id={id} aria-describedby={describedBy} value={siteId} onValueChange={setSiteId}
            options={sites.map(one => ({ value: one.id, label: one.name, technical: true }))} />
        )}
      </Field>
      {!wholeSite && (
        <Field label={t('applications.folder')} hint={t('applications.folderHint')} error={folderIsName ? undefined : t('applications.folderWrong')}>
          {({ id, describedBy }) => (
            <Input id={id} aria-describedby={describedBy} technicalLtr autoComplete="off" maxLength={194} value={path} onChange={event => setPath(event.target.value)} />
          )}
        </Field>
      )}
      <Field label={t('applications.title')} required>
        {({ id }) => <Input id={id} autoComplete="off" maxLength={120} value={title} onChange={event => setTitle(event.target.value)} />}
      </Field>
      <Field label={t('applications.adminName')} required hint={t('applications.adminNameHint')}>
        {({ id, describedBy }) => (
          <Input id={id} aria-describedby={describedBy} technicalLtr autoComplete="off" maxLength={30} value={adminName} onChange={event => setAdminName(event.target.value)} />
        )}
      </Field>
      <Field label={t('applications.adminEmail')} required hint={app.signInWith === 'email' ? t('applications.adminEmailHint', { name: app.name }) : undefined}>
        {({ id, describedBy }) => <Input id={id} aria-describedby={describedBy} type="email" technicalLtr autoComplete="off" maxLength={100} value={adminEmail} onChange={event => setAdminEmail(event.target.value)} />}
      </Field>
      <Field label={t('applications.adminPassword')} required hint={t('applications.adminPasswordHint')}>
        {({ id, describedBy }) => (
          <Input id={id} aria-describedby={describedBy} type="password" autoComplete="new-password" technicalLtr minLength={12} maxLength={64}
            value={adminPassword} onChange={event => setAdminPassword(event.target.value)} onGenerate={setAdminPassword} />
        )}
      </Field>
      {app.versions.length > 1 && (
        <Field label={t('applications.version')}>
          {({ id }) => (
            <Select id={id} value={version} onValueChange={setVersion}
              options={app.versions.map((one, at) => ({ value: one, label: at ? one : t('applications.newest', { version: one }) }))} />
          )}
        </Field>
      )}
    </FormDialog>
  )
}
