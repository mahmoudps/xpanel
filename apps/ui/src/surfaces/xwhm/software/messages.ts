import { loadNamespace } from '../../../lib/i18n.tsx'

// The xWHM software pages' messages (lib/locales/xwhmSoftware). A module that shows them imports this one, so
// the shown locale's catalog is here before that module runs.
await loadNamespace('xwhmSoftware')
