import features from '../../../../../../rust/crates/xpanel-core/src/account_features.json' with { type: 'json' }
import './messages.ts'

export interface FeatureCatalogEntry {
  readonly groupId: string
  readonly key: string
  readonly label: string
}

export interface FeatureGroupMeta {
  readonly id: string
  readonly label: string
}

export const FEATURE_GROUPS: readonly FeatureGroupMeta[] = [
  { id: 'files', label: 'xwhmAccounts.features.groups.files' },
  { id: 'databases', label: 'xwhmAccounts.features.groups.databases' },
  { id: 'domains', label: 'xwhmAccounts.features.groups.domains' },
  { id: 'email', label: 'xwhmAccounts.features.groups.email' },
  { id: 'metrics', label: 'xwhmAccounts.features.groups.metrics' },
  { id: 'security', label: 'xwhmAccounts.features.groups.security' },
  { id: 'software', label: 'xwhmAccounts.features.groups.software' },
  { id: 'advanced', label: 'xwhmAccounts.features.groups.advanced' },
  { id: 'preferences', label: 'xwhmAccounts.features.groups.preferences' },
  { id: 'interface', label: 'xwhmAccounts.features.groups.interface' },
]

// The labels are in the xwhmAccounts catalog under `features.items.<key>`.
export const XPANEL_FEATURE_CATALOG: readonly FeatureCatalogEntry[] = features.map(({ groupId, key }) => ({
  groupId,
  key,
  label: `xwhmAccounts.features.items.${key}`,
}))
