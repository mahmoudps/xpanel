import { loadNamespace } from '../../../lib/i18n.tsx'

// The xPanel domains pages' messages (lib/locales/xpanelDomains). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xpanelDomains')
