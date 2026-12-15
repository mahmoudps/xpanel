import { Globe, Moon, Sun } from 'lucide-react'
import type { ReactNode } from 'react'
import { Button } from '../../components/Button.tsx'
import { Card } from '../../components/Card.tsx'
import { useAuth } from '../../lib/auth-context.tsx'
import { useI18n } from '../../lib/i18n.tsx'

export interface AuthLayoutProps {
  readonly title: string
  readonly subtitle?: string
  readonly children: ReactNode
}

export function AuthLayout({ title, subtitle, children }: AuthLayoutProps) {
  const { locale, t } = useI18n()
  const { surface, context, theme, setTheme, setLanguage } = useAuth()

  const productTitle = context.branding.productName || (
    surface === 'xwhm'
      ? t('shell.surfaceXwhm')
      : surface === 'xmail'
        ? t('shell.surfaceXmail')
        : t('shell.surfaceXpanel')
  )

  return (
    <div className="min-h-dvh bg-bg text-text flex flex-col justify-between px-4 py-6 sm:px-6" data-surface={surface}>
      <header className="w-full max-w-md mx-auto flex items-center justify-between gap-3">
        <div className="flex items-center gap-2.5 min-w-0">
          {context.branding.logoUrl ? (
            <img src={context.branding.logoUrl} alt="" className="h-8 w-8 rounded-control object-contain shrink-0" />
          ) : (
            <span className="size-8 rounded-control bg-accent-fill text-on-accent inline-flex items-center justify-center font-mono text-[13px] font-bold shrink-0">
              xP
            </span>
          )}
          <div className="min-w-0">
            <span className="block truncate font-mono text-[16px] font-semibold text-text">
              {productTitle}
            </span>
            {context.branding.companyName && (
              <span className="block truncate text-[12px] leading-[18px] text-muted">
                {context.branding.companyName}
              </span>
            )}
          </div>
        </div>

        <div className="flex items-center gap-1 shrink-0">
          <Button
            variant="ghost"
            size="sm"
            data-lang-toggle="true"
            onClick={() => setLanguage(locale === 'en' ? 'ar' : 'en')}
            aria-label={`${locale === 'en' ? 'العربية' : 'English'} — ${t('shell.switchLanguage')}`}
            leadingIcon={<Globe className="size-4" />}
          >
            {locale === 'en' ? 'العربية' : 'English'}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            onClick={() => setTheme(theme === 'dark' ? 'light' : 'dark')}
            aria-label={t('shell.switchTheme')}
          >
            {theme === 'dark' ? <Sun className="size-4" aria-hidden="true" /> : <Moon className="size-4" aria-hidden="true" />}
          </Button>
        </div>
      </header>

      <main className="w-full max-w-md mx-auto my-8">
        <Card>
          <div className="mb-6">
            <h1 className="m-0 text-[26px] leading-[34px] font-bold text-text">{title}</h1>
            {subtitle && (
              <p className="mt-1.5 mb-0 text-[14px] leading-[22px] text-muted">{subtitle}</p>
            )}
          </div>
          {children}
        </Card>
      </main>

      <footer className="w-full max-w-md mx-auto text-center space-y-1 text-[12px] leading-[18px] text-muted">
        {context.branding.footerText && <p className="m-0">{context.branding.footerText}</p>}
        {!context.branding.hidePoweredBy && <p className="m-0">{t('auth.poweredBy')}</p>}
        {context.supportEmail && (
          <p className="m-0">
            <a href={`mailto:${context.supportEmail}`} className="text-accent hover:underline">
              {context.supportEmail}
            </a>
          </p>
        )}
      </footer>
    </div>
  )
}
