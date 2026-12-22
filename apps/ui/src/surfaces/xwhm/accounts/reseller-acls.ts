import { loadNamespace } from '../../../lib/i18n.tsx'
import type { ResellerAclKey } from './shared.tsx'

await loadNamespace('resellerAcls')

export const RESELLER_ACL_GROUPS: readonly {
  readonly id: string
  readonly label: string
  readonly items: readonly { readonly key: ResellerAclKey; readonly label: string }[]
}[] = [
  {
    id: 'accounts',
    label: 'resellerAcls.groups.accounts',
    items: [
      { key: 'list-accounts', label: 'resellerAcls.acls.listAccounts' },
      { key: 'create-account', label: 'resellerAcls.acls.createAccount' },
      { key: 'edit-account', label: 'resellerAcls.acls.editAccount' },
      { key: 'suspend-account', label: 'resellerAcls.acls.suspendAccount' },
      { key: 'terminate-account', label: 'resellerAcls.acls.terminateAccount' },
      { key: 'change-plan', label: 'resellerAcls.acls.changePlan' },
      { key: 'change-password', label: 'resellerAcls.acls.changePassword' },
    ],
  },
  {
    id: 'plans',
    label: 'resellerAcls.groups.plans',
    items: [
      { key: 'manage-plans', label: 'resellerAcls.acls.managePlans' },
      { key: 'manage-feature-lists', label: 'resellerAcls.acls.manageFeatureLists' },
      { key: 'allow-unlimited-plans', label: 'resellerAcls.acls.allowUnlimitedPlans' },
      { key: 'allow-oversell', label: 'resellerAcls.acls.allowOversell' },
    ],
  },
  {
    id: 'domains',
    label: 'resellerAcls.groups.domains',
    items: [
      { key: 'manage-dns', label: 'resellerAcls.acls.manageDns' },
      { key: 'manage-ssl', label: 'resellerAcls.acls.manageSsl' },
      { key: 'transfer', label: 'resellerAcls.acls.transfer' },
    ],
  },
]

export const ALL_RESELLER_ACLS: readonly { readonly key: ResellerAclKey; readonly label: string }[] =
  RESELLER_ACL_GROUPS.flatMap(g => g.items)
