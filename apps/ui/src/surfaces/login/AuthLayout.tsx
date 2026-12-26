import { Globe, LifeBuoy, Mail, Moon, Sun } from 'lucide-react'
import type { ReactNode } from 'react'
import { Bdi } from '../../components/Bdi.tsx'
import { Button } from '../../components/Button.tsx'
import { surfaceIcon, useSurfaceName } from '../../components/surface-brand.ts'
import { Card } from '../../components/Card.tsx'
import { PanelFooter } from '../../components/PanelFooter.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'

export interface AuthLayoutProps {
  readonly title: ReactNode
  readonly subtitle?: string
  readonly children: ReactNode
}

export function AuthLayout({ title, subtitle, children }: AuthLayoutProps) {
  const { locale, offeredLocales, t } = useI18n()
  const { surface, context, theme, setTheme, setLanguage } = useAuth()
  const surfaceName = useSurfaceName()
  const { branding, supportEmail, supportUrl } = context
  const Icon = surfaceIcon[surface]
  const nextLocale = locale === 'en' ? 'ar' : 'en'
  const language = offeredLocales.find(item => item.tag === nextLocale)

  return (
    <div className="min-h-dvh bg-bg text-text flex flex-col justify-center px-4 py-4 sm:py-8" data-surface={surface}>
      <div className="w-full max-w-md mx-auto min-w-0 grid gap-4 wrap-anywhere">
        <header className="flex items-center flex-wrap gap-2">
          <div className="flex items-center gap-3 grow basis-32 min-w-0">
            {branding.logoUrl ? (
              <img src={branding.logoUrl} alt="" className="size-10 rounded-control object-contain shrink-0" />
            ) : (
              <span className="size-10 rounded-card bg-accent-fill text-on-accent inline-flex items-center justify-center shrink-0">
                <Icon className="size-5" aria-hidden="true" />
              </span>
            )}
            <div className="min-w-0">
              <span className="block font-mono text-[20px] leading-(--ds-lh-20) font-semibold">
                <bdi>{branding.productName || surfaceName}</bdi>
              </span>
              {branding.companyName && <span className="block text-[13px] leading-(--ds-lh-13) text-muted"><bdi>{branding.companyName}</bdi></span>}
            </div>
          </div>
          <div className="flex items-center gap-1 ms-auto">
            {language && (
              <Button
                variant="ghost"
                size="sm"
                data-lang-toggle="true"
                onClick={() => setLanguage(nextLocale)}
                aria-label={`${language.nativeName} — ${t('shell.switchLanguage')}`}
                leadingIcon={<Globe className="size-4" aria-hidden="true" />}
              >
                <bdi lang={nextLocale}>{language.nativeName}</bdi>
              </Button>
            )}
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')}
              aria-label={t('shell.switchTheme')}
              title={t('shell.switchTheme')}
            >
              {theme === 'dark' ? <Sun className="size-4" aria-hidden="true" /> : <Moon className="size-4" aria-hidden="true" />}
            </Button>
          </div>
        </header>

        <main className="min-w-0">
          <Card>
            <div className="mb-4 sm:mb-6 space-y-2">
              <h1 className="text-[26px] leading-(--ds-lh-26) font-bold">{title}</h1>
              {subtitle && <p className="text-[14px] leading-(--ds-lh-14) text-text-2">{subtitle}</p>}
            </div>
            {children}
          </Card>
        </main>

        {(branding.footerText || supportEmail || supportUrl) && (
          <div className="text-center text-[13px] leading-(--ds-lh-13) text-muted">
            {branding.footerText && <p dir="auto">{branding.footerText}</p>}
            {supportEmail && (
              <a href={`mailto:${supportEmail}`} className="inline-flex max-w-full min-h-11 items-center gap-2 text-accent underline underline-offset-4">
                <Mail className="size-4 shrink-0" aria-hidden="true" />
                <Bdi className="min-w-0">{supportEmail}</Bdi>
              </a>
            )}
            {supportUrl && (
              <a href={supportUrl} target="_blank" rel="noopener noreferrer" className="inline-flex max-w-full min-h-11 items-center gap-2 text-accent underline underline-offset-4">
                <LifeBuoy className="size-4 shrink-0" aria-hidden="true" />
                <Bdi className="min-w-0 break-all">{supportUrl.replace(/^https:\/\//, '')}</Bdi>
                <span className="sr-only">{t('shell.opensInNewTab')}</span>
              </a>
            )}
          </div>
        )}
        <PanelFooter />
      </div>
    </div>
  )
}
