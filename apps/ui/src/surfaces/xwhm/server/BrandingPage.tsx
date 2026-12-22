import { Palette, RefreshCw, RotateCcw, Save, Trash2, Upload } from 'lucide-react'
import { useMemo, useRef, useState } from 'react'
import {
  Button,
  Card,
  CardBody,
  CardFooter,
  CardHeader,
  ConfirmDialog,
  ErrorState,
  Field,
  Input,
  LiveFormNotice,
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  useToast,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPut } from '../../../lib/api-client.ts'
import { useLiveForm, useLiveResource } from '../../../lib/live-resource.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import {
  extractErrorInfo,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'
import { ThemePackagesCard } from './ThemePackagesCard.tsx'
import { translate } from '../../../lib/i18n.tsx'
import './messages.ts'

interface BrandingAsset {
  readonly sha256: string
  readonly contentType: string
  readonly bytes: number
  readonly width: number
  readonly height: number
  readonly uploadedAt: string
}

/** The public route serves the saved image; the digest in the query refreshes the browser cache. */
const assetUrl = (kind: 'logo' | 'favicon', asset: BrandingAsset): string =>
  `/branding/${kind}?v=${asset.sha256.slice(0, 16)}`

interface BrandingPayload {
  readonly companyName: string
  readonly productName: string
  readonly footerText: string
  readonly hidePoweredBy: boolean
  readonly primaryColor: string
  readonly accentColor: string
  readonly supportUrl: string
  readonly supportEmail: string
  readonly defaultTheme: 'light' | 'dark'
  readonly defaultDensity: 'comfortable' | 'compact'
  readonly logo: BrandingAsset | null
  readonly favicon: BrandingAsset | null
}

interface BrandingResponse {
  readonly state: string
  readonly branding: BrandingPayload
  readonly updatedAt: string | null
  readonly revision: string
}

export default function BrandingPage(props: WorkspacePageProps) {
  const { locale, t, pageTitle, breadcrumbs, capabilityState } = usePageIdentity(props)
  const { pushToast } = useToast()
  const { refreshContext } = useAuth()

  const { data, loading, error: loadError, reload: loadBranding } = useLiveResource((signal) =>
    apiGet<BrandingResponse>('/api/server/panel/branding', { signal }),
  )
  const error = loadError ? extractErrorInfo(loadError, locale) : null

  const savedForm = useMemo(
    () =>
      data
        ? {
            companyName: data.branding.companyName,
            productName: data.branding.productName,
            footerText: data.branding.footerText,
            hidePoweredBy: data.branding.hidePoweredBy,
            primaryColor: data.branding.primaryColor,
            accentColor: data.branding.accentColor,
            supportUrl: data.branding.supportUrl,
            supportEmail: data.branding.supportEmail,
            defaultTheme: data.branding.defaultTheme,
            defaultDensity: data.branding.defaultDensity,
            revision: data.revision,
          }
        : null,
    [data],
  )
  const form = useLiveForm(savedForm, {
    companyName: '',
    productName: '',
    footerText: '',
    hidePoweredBy: false,
    primaryColor: '',
    accentColor: '',
    supportUrl: '',
    supportEmail: '',
    defaultTheme: 'light' as 'light' | 'dark',
    defaultDensity: 'comfortable' as 'comfortable' | 'compact',
    revision: '',
  })
  const {
    companyName,
    productName,
    footerText,
    hidePoweredBy,
    primaryColor,
    accentColor,
    supportUrl,
    supportEmail,
    defaultTheme,
    defaultDensity,
  } = form.values
  const setCompanyName = (value: string) => form.set('companyName', value)
  const setProductName = (value: string) => form.set('productName', value)
  const setFooterText = (value: string) => form.set('footerText', value)
  const setHidePoweredBy = (value: boolean) => form.set('hidePoweredBy', value)
  const setPrimaryColor = (value: string) => form.set('primaryColor', value)
  const setAccentColor = (value: string) => form.set('accentColor', value)
  const setSupportUrl = (value: string) => form.set('supportUrl', value)
  const setSupportEmail = (value: string) => form.set('supportEmail', value)
  const setDefaultTheme = (value: 'light' | 'dark') => form.set('defaultTheme', value)
  const setDefaultDensity = (value: 'comfortable' | 'compact') => form.set('defaultDensity', value)

  const [saving, setSaving] = useState(false)
  const [uploadingAsset, setUploadingAsset] = useState<'logo' | 'favicon' | null>(null)
  const [resetOpen, setResetOpen] = useState(false)

  const logoInputRef = useRef<HTMLInputElement | null>(null)
  const faviconInputRef = useRef<HTMLInputElement | null>(null)

  const handleSave = async () => {
    if (!data) return
    setSaving(true)
    try {
      await apiPut<BrandingResponse>('/api/server/panel/branding', {
        companyName: companyName.trim(),
        productName: productName.trim(),
        footerText: footerText.trim(),
        hidePoweredBy,
        primaryColor: primaryColor.trim(),
        accentColor: accentColor.trim(),
        supportUrl: supportUrl.trim(),
        supportEmail: supportEmail.trim(),
        defaultTheme,
        defaultDensity,
        expectedRevision: form.values.revision,
      })
      form.markSaved()
      await loadBranding()
      await refreshContext()
      pushToast({
        tone: 'ok',
        title: translate(locale, 'xwhmServer.branding.brandingSettingsSaved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.branding.failedSaveBranding'),
        description: parsed.message,
      })
    } finally {
      setSaving(false)
    }
  }

  const handleUploadAsset = async (kind: 'logo' | 'favicon', file: File | null) => {
    if (!file || !data) return
    setUploadingAsset(kind)
    try {
      await apiPut<BrandingResponse>(
        `/api/server/panel/branding/${kind}?expectedRevision=${encodeURIComponent(data.revision)}`,
        file,
        { headers: { 'Content-Type': file.type || 'image/png' } },
      )
      await loadBranding()
      await refreshContext()
      pushToast({
        tone: 'ok',
        title: kind === 'logo'
          ? translate(locale, 'xwhmServer.branding.logoUploaded')
          : translate(locale, 'xwhmServer.branding.faviconUploaded'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.branding.assetUploadFailed'),
        description: parsed.message,
      })
    } finally {
      setUploadingAsset(null)
    }
  }

  const handleRemoveAsset = async (kind: 'logo' | 'favicon') => {
    if (!data) return
    try {
      await apiDelete<BrandingResponse>(
        `/api/server/panel/branding/${kind}?expectedRevision=${encodeURIComponent(data.revision)}`,
      )
      await loadBranding()
      await refreshContext()
      pushToast({
        tone: 'ok',
        title: kind === 'logo'
          ? translate(locale, 'xwhmServer.branding.logoRemoved')
          : translate(locale, 'xwhmServer.branding.faviconRemoved'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: translate(locale, 'xwhmServer.branding.couldNotRemoveAsset'),
        description: parsed.message,
      })
    }
  }

  const handleResetBranding = async () => {
    if (!data) return
    await apiDelete<BrandingResponse>(
      `/api/server/panel/branding?expectedRevision=${encodeURIComponent(data.revision)}`,
    )
    // The reset replaces the settings on purpose: let the form take the reset values.
    form.markSaved()
    await loadBranding()
    await refreshContext()
    pushToast({
      tone: 'ok',
      title: translate(locale, 'xwhmServer.branding.brandingResetDefaults'),
    })
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: translate(locale, 'xwhmServer.branding.saveBranding'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSave(),
          disabled: loading || saving || !data,
        }}
        secondaryActions={[
          {
            id: 'reset',
            label: translate(locale, 'xwhmServer.branding.resetDefaults'),
            icon: <RotateCcw className="size-4" />,
            onSelect: () => setResetOpen(true),
            disabled: loading || !data,
          },
          {
            id: 'refresh',
            label: t('common.refresh'),
            icon: <RefreshCw className="size-4" />,
            onSelect: () => void loadBranding(),
          },
        ]}
      />

      <div className="grid grid-cols-1 xl:grid-cols-12 gap-6 items-start">
        {loading ? (
          <Skeleton heightClass="h-60" className="xl:col-span-7" />
        ) : error ? (
          <div className="min-w-0 xl:col-span-7">
            <ErrorState
              message={error.message}
              unknownOutcome={error.unknownOutcome}
              onRetry={() => void loadBranding()}
            />
          </div>
        ) : (
          <Card className="xl:col-span-7">
            <CardHeader
              title={translate(locale, 'xwhmServer.branding.identityColorPalette')}
              subtitle={translate(locale, 'xwhmServer.common.lastUpdatedUpdatedat', { updatedAt: formatTimestamp(data?.updatedAt, locale) })}
              actions={<Palette className="size-4 text-text-2" />}
            />
            <CardBody className="ds-form">
              <LiveFormNotice form={form} />
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={translate(locale, 'xwhmServer.branding.companyName')}>
                  {({ id }) => <Input id={id} value={companyName} onChange={(e) => setCompanyName(e.target.value)} />}
                </Field>
                <Field label={translate(locale, 'xwhmServer.branding.productTitle')}>
                  {({ id }) => <Input id={id} value={productName} onChange={(e) => setProductName(e.target.value)} />}
                </Field>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field
                  label={translate(locale, 'xwhmServer.branding.primaryBrandColor')}
                  hint={translate(locale, 'xwhmServer.branding.sixdigitHexValueEG')}
                >
                  {({ id }) => (
                    <Input
                      id={id}
                      technicalLtr
                      value={primaryColor}
                      onChange={(e) => setPrimaryColor(e.target.value)}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmServer.branding.accentColor')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      technicalLtr
                      value={accentColor}
                      onChange={(e) => setAccentColor(e.target.value)}
                    />
                  )}
                </Field>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={translate(locale, 'xwhmServer.branding.supportUrl')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="url"
                      technicalLtr
                      value={supportUrl}
                      onChange={(e) => setSupportUrl(e.target.value)}
                      placeholder="https://support.example.com"
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmServer.branding.supportEmail')}>
                  {({ id }) => (
                    <Input
                      id={id}
                      type="email"
                      technicalLtr
                      value={supportEmail}
                      onChange={(e) => setSupportEmail(e.target.value)}
                      placeholder="support@example.com"
                    />
                  )}
                </Field>
              </div>

              <Field label={translate(locale, 'xwhmServer.branding.footerText')}>
                {({ id }) => <Input id={id} value={footerText} onChange={(e) => setFooterText(e.target.value)} />}
              </Field>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={translate(locale, 'xwhmServer.branding.defaultTheme')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={defaultTheme}
                      onValueChange={(v) => setDefaultTheme(v as 'light' | 'dark')}
                      options={[
                        { value: 'light', label: translate(locale, 'xwhmServer.common.light') },
                        { value: 'dark', label: translate(locale, 'xwhmServer.common.dark') },
                      ]}
                    />
                  )}
                </Field>
                <Field label={translate(locale, 'xwhmServer.branding.defaultDensity')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={defaultDensity}
                      onValueChange={(v) => setDefaultDensity(v as 'comfortable' | 'compact')}
                      options={[
                        { value: 'comfortable', label: translate(locale, 'xwhmServer.common.comfortable') },
                        { value: 'compact', label: translate(locale, 'xwhmServer.common.compact') },
                      ]}
                    />
                  )}
                </Field>
              </div>

              <Switch
                checked={hidePoweredBy}
                onCheckedChange={setHidePoweredBy}
                label={translate(locale, 'xwhmServer.branding.hideDefaultPoweredbyFooterBadge')}
              />
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                leadingIcon={<Save className="size-4" />}
                loading={saving}
                onClick={() => void handleSave()}
              >
                {translate(locale, 'xwhmServer.branding.saveBranding')}
              </Button>
            </CardFooter>
          </Card>
        )}

        <div className="xl:col-span-5 space-y-6">
          {!loading && !error && (
            <>
              <Card>
                <CardHeader
                  title={translate(locale, 'xwhmServer.branding.customBrandLogo')}
                  subtitle={translate(locale, 'xwhmServer.branding.pngJpegUp512Kib')}
                  actions={
                    <StatusBadge
                      tone={data?.branding.logo ? 'ok' : 'neutral'}
                      label={data?.branding.logo ? translate(locale, 'xwhmServer.branding.uploaded') : translate(locale, 'xwhmServer.branding.default')}
                    />
                  }
                />
                <CardBody className="space-y-4">
                  {data?.branding.logo ? (
                    <img
                      src={assetUrl('logo', data.branding.logo)}
                      alt={translate(locale, 'xwhmServer.branding.uploadedCompanyLogo')}
                      className="max-h-16 w-auto rounded border border-border-1 p-2"
                    />
                  ) : null}
                  <input
                    ref={logoInputRef}
                    type="file"
                    accept="image/png,image/jpeg"
                    className="hidden"
                    onChange={(e) => {
                      const f = e.target.files?.[0] ?? null
                      e.target.value = ''
                      void handleUploadAsset('logo', f)
                    }}
                  />
                </CardBody>
                <CardFooter className="flex flex-wrap items-center gap-2">
                  <Button
                    variant="secondary"
                    leadingIcon={<Upload className="size-4" />}
                    loading={uploadingAsset === 'logo'}
                    onClick={() => logoInputRef.current?.click()}
                  >
                    {translate(locale, 'xwhmServer.branding.uploadLogo')}
                  </Button>
                  {data?.branding.logo ? (
                    <Button
                      variant="ghost"
                      leadingIcon={<Trash2 className="size-4" />}
                      onClick={() => void handleRemoveAsset('logo')}
                    >
                      {translate(locale, 'xwhmServer.common.remove')}
                    </Button>
                  ) : null}
                </CardFooter>
              </Card>

              <Card>
                <CardHeader
                  title={translate(locale, 'xwhmServer.branding.browserFavicon')}
                  subtitle={translate(locale, 'xwhmServer.branding.squarePngIco16512')}
                  actions={
                    <StatusBadge
                      tone={data?.branding.favicon ? 'ok' : 'neutral'}
                      label={data?.branding.favicon ? translate(locale, 'xwhmServer.branding.uploaded') : translate(locale, 'xwhmServer.branding.default')}
                    />
                  }
                />
                <CardBody className="space-y-4">
                  {data?.branding.favicon ? (
                    <img
                      src={assetUrl('favicon', data.branding.favicon)}
                      alt={translate(locale, 'xwhmServer.branding.uploadedFavicon')}
                      className="size-10 rounded border border-border-1 p-1"
                    />
                  ) : null}
                  <input
                    ref={faviconInputRef}
                    type="file"
                    accept="image/png,image/x-icon,.ico"
                    className="hidden"
                    onChange={(e) => {
                      const f = e.target.files?.[0] ?? null
                      e.target.value = ''
                      void handleUploadAsset('favicon', f)
                    }}
                  />
                </CardBody>
                <CardFooter className="flex flex-wrap items-center gap-2">
                  <Button
                    variant="secondary"
                    leadingIcon={<Upload className="size-4" />}
                    loading={uploadingAsset === 'favicon'}
                    onClick={() => faviconInputRef.current?.click()}
                  >
                    {translate(locale, 'xwhmServer.branding.uploadFavicon')}
                  </Button>
                  {data?.branding.favicon ? (
                    <Button
                      variant="ghost"
                      leadingIcon={<Trash2 className="size-4" />}
                      onClick={() => void handleRemoveAsset('favicon')}
                    >
                      {translate(locale, 'xwhmServer.common.remove')}
                    </Button>
                  ) : null}
                </CardFooter>
              </Card>
            </>
          )}
          <ThemePackagesCard locale={locale} />
        </div>
      </div>

      <ConfirmDialog
        targetLabel={data?.branding.productName || data?.branding.companyName || ''}
        reversible={false}
        open={resetOpen}
        onOpenChange={setResetOpen}
        title={translate(locale, 'xwhmServer.branding.resetPanelBranding')}
        description={translate(locale, 'xwhmServer.branding.brandingTextColorsImagesDeleted')}
        confirmLabel={translate(locale, 'common.reset')}
        destructive
        onConfirm={handleResetBranding}
      />
    </div>
  )
}
