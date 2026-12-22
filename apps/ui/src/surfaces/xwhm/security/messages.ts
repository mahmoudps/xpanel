import { loadNamespace } from '../../../lib/i18n.tsx'

// The xWHM security pages' messages (lib/locales/xwhmSecurity). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xwhmSecurity')
