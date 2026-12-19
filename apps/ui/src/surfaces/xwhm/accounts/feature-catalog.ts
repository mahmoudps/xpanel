import features from '../../../../../../rust/crates/xpanel-core/src/account_features.json' with { type: 'json' }

export interface FeatureCatalogEntry {
  readonly groupId: string
  readonly key: string
  readonly en: string
  readonly ar: string
}

export interface FeatureGroupMeta {
  readonly id: string
  readonly en: string
  readonly ar: string
}

export const FEATURE_GROUPS: readonly FeatureGroupMeta[] = [
  { id: 'files', en: 'Files', ar: 'الملفات' },
  { id: 'databases', en: 'Databases', ar: 'قواعد البيانات' },
  { id: 'domains', en: 'Domains', ar: 'النطاقات' },
  { id: 'email', en: 'Email', ar: 'البريد الإلكتروني' },
  { id: 'metrics', en: 'Metrics', ar: 'المقاييس' },
  { id: 'security', en: 'Security', ar: 'الأمان' },
  { id: 'software', en: 'Software', ar: 'البرمجيات' },
  { id: 'advanced', en: 'Advanced', ar: 'متقدم' },
  { id: 'preferences', en: 'Preferences', ar: 'التفضيلات' },
  { id: 'interface', en: 'Interface', ar: 'الواجهة' },
]

export const XPANEL_FEATURE_CATALOG: readonly FeatureCatalogEntry[] = features
