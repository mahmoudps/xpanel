import { Palette, RefreshCw, RotateCcw, Save, Trash2, Upload } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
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
  LiveReadState,
  PageHeader,
  Select,
  Skeleton,
  StatusBadge,
  Switch,
  useToast,
} from '../../../components/index.ts'
import { apiDelete, apiGet, apiPut } from '../../../lib/api-client.ts'
import { useAuth } from '../../../lib/auth-context.tsx'
import {
  bi,
  extractErrorInfo,
  formatTimestamp,
  usePageIdentity,
  type WorkspacePageProps,
} from './shared.tsx'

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
  readonly logo: string | null
  readonly favicon: string | null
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

  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<{ message: string; unknownOutcome: boolean } | null>(null)
  const [data, setData] = useState<BrandingResponse | null>(null)

  const [companyName, setCompanyName] = useState('')
  const [productName, setProductName] = useState('')
  const [footerText, setFooterText] = useState('')
  const [hidePoweredBy, setHidePoweredBy] = useState(false)
  const [primaryColor, setPrimaryColor] = useState('')
  const [accentColor, setAccentColor] = useState('')
  const [supportUrl, setSupportUrl] = useState('')
  const [supportEmail, setSupportEmail] = useState('')
  const [defaultTheme, setDefaultTheme] = useState<'light' | 'dark'>('light')
  const [defaultDensity, setDefaultDensity] = useState<'comfortable' | 'compact'>('comfortable')

  const [saving, setSaving] = useState(false)
  const [uploadingAsset, setUploadingAsset] = useState<'logo' | 'favicon' | null>(null)
  const [resetOpen, setResetOpen] = useState(false)

  const logoInputRef = useRef<HTMLInputElement | null>(null)
  const faviconInputRef = useRef<HTMLInputElement | null>(null)

  const applyResponse = useCallback((res: BrandingResponse) => {
    setData(res)
    setCompanyName(res.branding.companyName)
    setProductName(res.branding.productName)
    setFooterText(res.branding.footerText)
    setHidePoweredBy(res.branding.hidePoweredBy)
    setPrimaryColor(res.branding.primaryColor)
    setAccentColor(res.branding.accentColor)
    setSupportUrl(res.branding.supportUrl)
    setSupportEmail(res.branding.supportEmail)
    setDefaultTheme(res.branding.defaultTheme)
    setDefaultDensity(res.branding.defaultDensity)
  }, [])

  const loadBranding = useCallback(async () => {
    setLoading(true)
    setError(null)
    try {
      const res = await apiGet<BrandingResponse>('/api/server/panel/branding')
      applyResponse(res)
    } catch (err) {
      setError(extractErrorInfo(err, locale))
    } finally {
      setLoading(false)
    }
  }, [applyResponse, locale])

  useEffect(() => {
    void loadBranding()
  }, [loadBranding])

  const handleSave = async () => {
    if (!data) return
    setSaving(true)
    try {
      const res = await apiPut<BrandingResponse>('/api/server/panel/branding', {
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
        expectedRevision: data.revision,
      })
      applyResponse(res)
      await refreshContext()
      pushToast({
        tone: 'ok',
        title: bi(locale, 'Branding settings saved', 'تم حفظ إعدادات العلامة التجارية'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Failed to save branding', 'تعذر حفظ العلامة التجارية'),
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
      const res = await apiPut<BrandingResponse>(
        `/api/server/panel/branding/${kind}?expectedRevision=${encodeURIComponent(data.revision)}`,
        file,
        { headers: { 'Content-Type': file.type || 'image/png' } },
      )
      applyResponse(res)
      await refreshContext()
      pushToast({
        tone: 'ok',
        title: kind === 'logo'
          ? bi(locale, 'Logo uploaded', 'تم رفع الشعار')
          : bi(locale, 'Favicon uploaded', 'تم رفع أيقونة الموقع'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Asset upload failed', 'فشل رفع الملف'),
        description: parsed.message,
      })
    } finally {
      setUploadingAsset(null)
    }
  }

  const handleRemoveAsset = async (kind: 'logo' | 'favicon') => {
    if (!data) return
    try {
      const res = await apiDelete<BrandingResponse>(
        `/api/server/panel/branding/${kind}?expectedRevision=${encodeURIComponent(data.revision)}`,
      )
      applyResponse(res)
      await refreshContext()
      pushToast({
        tone: 'ok',
        title: kind === 'logo'
          ? bi(locale, 'Logo removed', 'تمت إزالة الشعار')
          : bi(locale, 'Favicon removed', 'تمت إزالة الأيقونة'),
      })
    } catch (err) {
      const parsed = extractErrorInfo(err, locale)
      pushToast({
        tone: parsed.unknownOutcome ? 'warn' : 'bad',
        title: bi(locale, 'Could not remove asset', 'تعذرت إزالة الملف'),
        description: parsed.message,
      })
    }
  }

  const handleResetBranding = async () => {
    if (!data) return
    const res = await apiDelete<BrandingResponse>(
      `/api/server/panel/branding?expectedRevision=${encodeURIComponent(data.revision)}`,
    )
    applyResponse(res)
    await refreshContext()
    pushToast({
      tone: 'ok',
      title: bi(locale, 'Branding reset to defaults', 'تمت إعادة ضبط العلامة التجارية للافتراضي'),
    })
  }

  return (
    <div className="space-y-6">
      <PageHeader
        title={pageTitle}
        breadcrumbs={breadcrumbs}
        statusPill={<LiveReadState state={capabilityState} />}
        primaryAction={{
          label: bi(locale, 'Save branding', 'حفظ العلامة التجارية'),
          icon: <Save className="size-4" />,
          onClick: () => void handleSave(),
          disabled: loading || saving || !data,
        }}
        secondaryActions={[
          {
            id: 'reset',
            label: bi(locale, 'Reset to defaults', 'إعادة للافتراضي'),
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

      {loading ? (
        <Skeleton heightClass="h-60" />
      ) : error ? (
        <ErrorState
          message={error.message}
          unknownOutcome={error.unknownOutcome}
          onRetry={() => void loadBranding()}
        />
      ) : (
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-6">
          <Card className="lg:col-span-7">
            <CardHeader
              title={bi(locale, 'Identity & color palette', 'الهوية ولوحة الألوان')}
              subtitle={bi(
                locale,
                `Last updated: ${formatTimestamp(data?.updatedAt, locale)}`,
                `آخر تحديث: ${formatTimestamp(data?.updatedAt, locale)}`,
              )}
              actions={<Palette className="size-4 text-text-2" />}
            />
            <CardBody className="ds-form">
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={bi(locale, 'Company name', 'اسم الشركة')}>
                  {({ id }) => <Input id={id} value={companyName} onChange={(e) => setCompanyName(e.target.value)} />}
                </Field>
                <Field label={bi(locale, 'Product title', 'اسم المنتج')}>
                  {({ id }) => <Input id={id} value={productName} onChange={(e) => setProductName(e.target.value)} />}
                </Field>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field
                  label={bi(locale, 'Primary brand color', 'اللون الأساسي للعلامة')}
                  hint={bi(locale, 'Six-digit hex value (e.g. 0A6A5F with hash prefix)', 'قيمة لونية سداسية من ست خانات')}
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
                <Field label={bi(locale, 'Accent color', 'اللون المميز')}>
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
                <Field label={bi(locale, 'Support URL', 'رابط الدعم الفني')}>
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
                <Field label={bi(locale, 'Support email', 'بريد الدعم الفني')}>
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

              <Field label={bi(locale, 'Footer text', 'نص التذييل')}>
                {({ id }) => <Input id={id} value={footerText} onChange={(e) => setFooterText(e.target.value)} />}
              </Field>

              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
                <Field label={bi(locale, 'Default theme', 'السمة الافتراضية')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={defaultTheme}
                      onValueChange={(v) => setDefaultTheme(v as 'light' | 'dark')}
                      options={[
                        { value: 'light', label: bi(locale, 'Light', 'فاتح') },
                        { value: 'dark', label: bi(locale, 'Dark', 'داكن') },
                      ]}
                    />
                  )}
                </Field>
                <Field label={bi(locale, 'Default density', 'الكثافة الافتراضية')}>
                  {({ id }) => (
                    <Select
                      id={id}
                      value={defaultDensity}
                      onValueChange={(v) => setDefaultDensity(v as 'comfortable' | 'compact')}
                      options={[
                        { value: 'comfortable', label: bi(locale, 'Comfortable', 'مريح') },
                        { value: 'compact', label: bi(locale, 'Compact', 'مضغوط') },
                      ]}
                    />
                  )}
                </Field>
              </div>

              <Switch
                checked={hidePoweredBy}
                onCheckedChange={setHidePoweredBy}
                label={bi(locale, 'Hide default powered-by footer badge', 'إخفاء شارة المزود الافتراضية في التذييل')}
              />
            </CardBody>
            <CardFooter>
              <Button
                variant="primary"
                leadingIcon={<Save className="size-4" />}
                loading={saving}
                onClick={() => void handleSave()}
              >
                {bi(locale, 'Save branding', 'حفظ العلامة التجارية')}
              </Button>
            </CardFooter>
          </Card>

          <div className="lg:col-span-5 space-y-6">
            <Card>
              <CardHeader
                title={bi(locale, 'Custom brand logo', 'شعار العلامة المخصص')}
                subtitle={bi(locale, 'PNG or JPEG, up to 512 KiB.', 'PNG أو JPEG بحد أقصى 512 كيلوبايت.')}
                actions={
                  <StatusBadge
                    tone={data?.branding.logo ? 'ok' : 'neutral'}
                    label={data?.branding.logo ? bi(locale, 'Uploaded', 'مرفوع') : bi(locale, 'Default', 'افتراضي')}
                  />
                }
              />
              <CardBody className="space-y-4">
                {data?.branding.logo ? (
                  <img
                    src={data.branding.logo}
                    alt={bi(locale, 'Uploaded company logo', 'شعار الشركة المرفوع')}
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
                  {bi(locale, 'Upload logo', 'رفع شعار')}
                </Button>
                {data?.branding.logo ? (
                  <Button
                    variant="ghost"
                    leadingIcon={<Trash2 className="size-4" />}
                    onClick={() => void handleRemoveAsset('logo')}
                  >
                    {bi(locale, 'Remove', 'إزالة')}
                  </Button>
                ) : null}
              </CardFooter>
            </Card>

            <Card>
              <CardHeader
                title={bi(locale, 'Browser favicon', 'أيقونة المتصفح')}
                subtitle={bi(locale, 'Square PNG or ICO (16–512 px), up to 128 KiB.', 'صيغة PNG أو ICO مربعة بحد أقصى 128 كيلوبايت.')}
                actions={
                  <StatusBadge
                    tone={data?.branding.favicon ? 'ok' : 'neutral'}
                    label={data?.branding.favicon ? bi(locale, 'Uploaded', 'مرفوع') : bi(locale, 'Default', 'افتراضي')}
                  />
                }
              />
              <CardBody className="space-y-4">
                {data?.branding.favicon ? (
                  <img
                    src={data.branding.favicon}
                    alt={bi(locale, 'Uploaded favicon', 'أيقونة الموقع المرفوعة')}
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
                  {bi(locale, 'Upload favicon', 'رفع أيقونة')}
                </Button>
                {data?.branding.favicon ? (
                  <Button
                    variant="ghost"
                    leadingIcon={<Trash2 className="size-4" />}
                    onClick={() => void handleRemoveAsset('favicon')}
                  >
                    {bi(locale, 'Remove', 'إزالة')}
                  </Button>
                ) : null}
              </CardFooter>
            </Card>
          </div>
        </div>
      )}

      <ConfirmDialog
        open={resetOpen}
        onOpenChange={setResetOpen}
        title={bi(locale, 'Reset panel branding', 'إعادة ضبط العلامة التجارية')}
        description={bi(
          locale,
          'Restore all branding text, colors, and custom images back to panel defaults?',
          'هل تريد استعادة جميع النصوص والألوان والشعارات إلى القيم الافتراضية؟',
        )}
        confirmLabel={bi(locale, 'Reset', 'إعادة ضبط')}
        destructive
        onConfirm={handleResetBranding}
      />
    </div>
  )
}
