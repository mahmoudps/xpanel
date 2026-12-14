import { formatBytes, formatDateTime } from '../../../../../design-system/formatters.ts'
import { v2FileToolsCards } from '../operations/owner-tools.ts'
import type { SurfaceAuthority } from '../../../../../models/theme-surface.ts'
import { scopePrimaryPanelFacts } from '../home.ts'
import type { PanelSurfaceProps } from '../../../../contract.ts'
import type { Translate } from '../../../../../i18n.ts'
import { card } from '../../../components/card.ts'
import { notice } from '../../../components/notice.ts'
import { pageHeader } from '../../../components/page-header.ts'
import { escapeHtml, hookAttrs, type HookAttributes } from '../../../html.ts'
import { fileIcon, type FileManagerIcon } from './icons.ts'
import { fileWorkspaceTemplates, filePresentation } from './templates.ts'

export interface V2FilesPageProps {
  readonly surface: PanelSurfaceProps
  /** Core resolves account authorization and host capability before rendering. */
  readonly canManage: boolean
  readonly authority?: SurfaceAuthority
}

const technical = (text: string | number): string => `<bdi dir="ltr" class="v2-mono">${escapeHtml(text)}</bdi>`

function button(
  label: string,
  hooks: HookAttributes,
  options: { disabled?: boolean; primary?: boolean; iconName?: FileManagerIcon; iconOnly?: boolean; extraClass?: string; pressed?: boolean } = {},
): string {
  const cls = `v2-btn${options.primary ? ' v2-btn--primary' : ''}${options.iconOnly ? ' v2-btn--icon' : ''}${options.extraClass ? ` ${options.extraClass}` : ''}`
  const iconHtml = options.iconName ? fileIcon(options.iconName, 16) : ''
  const labelHtml = options.iconOnly ? `<span class="v2-sr">${escapeHtml(label)}</span>` : `<span>${escapeHtml(label)}</span>`
  const titleAttr = options.iconOnly ? ` title="${escapeHtml(label)}" aria-label="${escapeHtml(label)}"` : ''
  const pressedAttr = options.pressed !== undefined ? ` aria-pressed="${options.pressed ? 'true' : 'false'}"` : ''
  return `<button type="button" class="${cls}"${hookAttrs(hooks)}${titleAttr}${pressedAttr}${options.disabled ? ' disabled' : ''}>${iconHtml}${labelHtml}</button>`
}

function fileRows(t: Translate, props: V2FilesPageProps, trash: boolean): string {
  const files = props.surface.files?.filter(file => trash ? file.trashed === true : !file.trashed)
  if (!files?.length) {
    const message = files === undefined ? t('Pending') : trash ? t('The trash is empty') : t('This directory is empty.')
    return `<tr><td colspan="7"><p role="status">${escapeHtml(message)}</p></td></tr>`
  }
  const label = (message: string): string => ` data-label="${escapeHtml(t(message))}"`
  return files.map(file => {
    const kindIcon = file.kind === 'folder' ? 'folder' : 'file'
    const kindLabel = t(file.kind === 'folder' ? msgctxt('files', 'Folder') : msgctxt('files', 'File'))
    return `<tr data-file-path="${escapeHtml(file.path)}"><td><label><input type="checkbox" disabled aria-label="${escapeHtml(file.name)}"></label></td><td><span class="v2-file-entry"><span class="v2-file-tile" data-file-tile="${kindIcon}" aria-hidden="true">${fileIcon(kindIcon, 16)}</span><span class="v2-file-entry__text"><bdi dir="ltr" class="v2-mono" data-xp-slot="name">${escapeHtml(file.name)}</bdi><span class="v2-file-entry__kind">${escapeHtml(kindLabel)}</span></span></span></td><td>${technical(formatBytes(file.sizeBytes, t.locale))}</td><td${label(trash ? msgid('Deleted') : msgid('Modified'))}>${trash ? escapeHtml(t('Not recorded')) : `<time datetime="${escapeHtml(file.modifiedAt)}">${technical(formatDateTime(file.modifiedAt, { locale: t.locale }))}</time>`}</td><td${label('Permissions')}>${technical(file.modeOctal)}</td><td${label('Owner')}>—</td><td><span class="v2-muted">${escapeHtml(t('Refresh files'))}</span></td></tr>`
  }).join('')
}

function fileTable(t: Translate, props: V2FilesPageProps, trash: boolean): string {
  const sortHeader = (labelText: string, sortKey: 'name' | 'size' | 'modified' | 'mode'): string => trash
    ? escapeHtml(labelText)
    : `<button type="button" class="v2-file-sort-btn" data-file-sort="${sortKey}"><span>${escapeHtml(labelText)}</span><span class="v2-file-sort-ind" aria-hidden="true"></span></button>`
  const headers = [
    `<label><input type="checkbox" data-file-select-all disabled aria-label="${escapeHtml(t('Select all'))}"></label>`,
    sortHeader(t('Name'), 'name'),
    sortHeader(t('Size'), 'size'),
    sortHeader(t(trash ? msgid('Deleted') : msgid('Modified')), 'modified'),
    sortHeader(t('Permissions'), 'mode'),
    escapeHtml(t('Owner')),
    escapeHtml(t('Actions')),
  ]
  return `<div class="v2-table-scroll" role="region" tabindex="0" aria-label="${escapeHtml(t('Account files'))}" data-file-table-wrap><table class="v2-table" data-file-manager-table="true"><thead><tr>${headers.map(content => `<th scope="col">${content}</th>`).join('')}</tr></thead><tbody>${fileRows(t, props, trash)}</tbody></table></div>`
}

function editor(t: Translate, disabled: boolean): string {
  const findBar = `<div class="v2-file-editor__find" data-editor-find-bar hidden><label class="v2-file-editor__find-field"><span class="v2-sr">${escapeHtml(t('Find in file'))}</span><input type="search" data-editor-find-query placeholder="${escapeHtml(t('Find…'))}"${disabled ? ' disabled' : ''}></label><span class="v2-num v2-file-editor__find-count" data-editor-find-count aria-live="polite">0 / 0</span>${button(t('Previous match'), { 'data-editor-find-prev': true }, { disabled, iconName: 'arrowBack', iconOnly: true })}${button(t('Next match'), { 'data-editor-find-next': true }, { disabled, iconName: 'chevRight', iconOnly: true })}<label class="v2-file-editor__find-field"><span class="v2-sr">${escapeHtml(t('Replace with'))}</span><input type="text" data-editor-replace-value placeholder="${escapeHtml(t('Replace with…'))}"${disabled ? ' disabled' : ''}></label>${button(t('Replace'), { 'data-editor-replace-one': true }, { disabled })}${button(t('Replace all'), { 'data-editor-replace-all': true }, { disabled })}${button(t('Close find'), { 'data-editor-find-close': true }, { disabled, iconName: 'close', iconOnly: true })}</div>`
  const charsetControl = `<div class="v2-field v2-file-editor__charset-field"><label for="jailed-editor-charset">${escapeHtml(t('Character set'))}</label><span class="v2-select"><select id="jailed-editor-charset" class="v2-mono" dir="ltr" data-editor-charset${disabled ? ' disabled' : ''}>${['UTF-8', 'ISO-8859-1', 'US-ASCII'].map(value => `<option value="${value}">${value}</option>`).join('')}</select>${fileIcon('chevDown', 16)}</span><label class="v2-file-editor__check"><input type="checkbox" data-editor-fallback disabled><span>${escapeHtml(t('Keep UTF-8 if a character does not fit'))}</span></label><span class="v2-field__help">${escapeHtml(t('Choose the encoding the file uses before you edit it. A wrong choice can corrupt the text.'))}</span></div>`
  return card({
    title: t(msgctxt('theme:v2', 'Text editor')),
    titleId: 'v2-file-editor-heading',
    flush: true,
    bodyHtml: `<div data-in-browser-editor class="v2-file-editor"><div class="v2-file-editor__bar"><div class="v2-file-editor__identity"><span class="v2-file-editor__badge v2-mono" data-editor-lang>TEXT</span><bdi dir="ltr" class="v2-mono v2-file-editor__path" data-file-selected-path></bdi><span class="v2-file-editor__dirty" data-editor-dirty hidden>${escapeHtml(t('Unsaved changes'))}</span></div><div class="v2-file-editor__tools">${button(t('Find and replace'), { 'data-editor-find-toggle': true }, { disabled, iconName: 'search' })}${button(t('Word wrap'), { 'data-editor-wrap': true }, { disabled, iconName: 'wrap', pressed: false })}${button(t('Expand editor'), { 'data-editor-fullscreen': true }, { disabled, iconName: 'expand', pressed: false })}</div></div>${findBar}<div class="v2-file-editor__surface"><pre class="v2-file-editor__gutter v2-mono" aria-hidden="true" data-editor-gutter>1</pre><div class="v2-file-editor__code-col"><label for="jailed-code-editor">${escapeHtml(t('File contents'))}</label><textarea id="jailed-code-editor" name="contents" class="v2-mono" rows="16" dir="ltr" data-editor-path="" spellcheck="false"${disabled ? ' disabled' : ''}></textarea></div></div><div class="v2-file-editor__status"><span class="v2-num v2-mono" data-editor-cursor>Ln 1, Col 1</span><span class="v2-file-editor__quota"><span class="v2-num v2-mono" data-editor-bytes>0 B / 1.00 MiB</span><progress data-editor-bytes-bar max="1048576" value="0" aria-label="${escapeHtml(t('Editor payload size'))}"></progress></span></div>${charsetControl}<div class="v2-file-editor__foot"><p class="v2-field__help">${escapeHtml(t('Your draft will be replaced only after the new file or directory is read successfully.'))}</p><div class="v2-file-actions">${button(t('Close editor'), { 'data-file-editor-close': true }, { iconName: 'close' })}${button(t('Reload file'), { 'data-action': 'reload-file' }, { disabled: true, iconName: 'refresh' })}${button(t('Save text'), { 'data-action': 'save-file' }, { disabled: true, primary: true, iconName: 'check' })}</div></div></div>`,
  })
}

function permissionPolicy(t: Translate): string {
  // Permissions are changed per entry from its row or details; this card states the policy those changes follow.
  return card({ title: t('Permissions'), titleId: 'v2-file-permissions-heading', bodyHtml: `<p class="v2-field__help">${escapeHtml(t('Maximum 0640 for files and 0750 for folders; world-writable modes are refused.'))}</p>` })
}

/** File bodies use the existing account file controller; core mounts the surrounding shell. */
export function renderV2FilesPage(t: Translate, props: V2FilesPageProps): string {
  const surface = scopePrimaryPanelFacts(props.surface, props.authority)
  props = { ...props, surface }
  const account = props.surface.account
  const trash = props.surface.activeRoute === '/files/trash'
  const title = t(trash ? msgctxt('xpanel-files', 'Trash') : 'File manager')
  const route = trash ? '/files/trash' : '/files/manager'
  const description = trash
    ? t('Files you move to the trash stay here until you restore them or delete them for good.')
    : t('Files up to 2 MiB. The upload stays inside this account.')
  const views = `<nav class="v2-file-views" aria-label="${escapeHtml(t(msgctxt('theme:v2', 'File manager views')))}"><a href="/files/manager"${trash ? '' : ' aria-current="page"'}>${fileIcon('folder', 16)}<span>${escapeHtml(t('Files'))}</span></a><a href="/files/trash"${trash ? ' aria-current="page"' : ''}>${fileIcon('trash', 16)}<span>${escapeHtml(t(msgctxt('xpanel-files', 'Trash')))}</span></a></nav>`
  const head = pageHeader(t, {
    breadcrumb: [{ label: t('Home'), href: '/home' }, { label: t('Files') }, { label: title }],
    route,
    title,
    description,
    actionsHtml: views,
  })
  const disabled = !account || props.authority?.presentation === 'read-only' || !props.canManage
  const relocatable = !disabled && (props.authority === undefined || props.authority.qualifiedTools.has('file-manager'))

  const navControls = trash ? '' : `${button(t('Back'), { 'data-action': 'nav-back' }, { disabled: true, iconName: 'arrowBack', iconOnly: true })}${button(t('Parent folder'), { 'data-action': 'parent-directory' }, { disabled: true, iconName: 'arrowUp', iconOnly: true })}<div class="v2-file-location" aria-label="${escapeHtml(t('Current directory'))}"><button type="button" class="v2-btn v2-btn--ghost v2-file-home-btn" data-action="home-directory"${disabled ? ' disabled' : ''}>${fileIcon('home', 16)}<bdi dir="ltr" class="v2-mono" data-file-home-path>${escapeHtml(account?.home ?? '—')}</bdi></button><span class="v2-file-location__sep" aria-hidden="true">/</span><bdi dir="ltr" class="v2-mono v2-file-location__rel" data-file-current-path></bdi><ol class="v2-file-crumbs" data-file-crumbs aria-label="${escapeHtml(t('Folder path'))}"></ol>${button(t('Go to path'), { 'data-action': 'go-path' }, { disabled, iconName: 'edit', iconOnly: true })}${button(t('Copy path'), { 'data-action': 'copy-current-path' }, { disabled, iconName: 'copy', iconOnly: true })}</div>`

  const actions = trash
    ? `${button(t('Refresh files'), { 'data-action': 'refresh-files' }, { disabled, iconName: 'refresh' })}${button(t('Empty trash'), { 'data-action': 'empty-trash' }, { disabled, iconName: 'trash' })}`
    : `${button(t('New File'), { 'data-action': 'new-file' }, { disabled, iconName: 'filePlus' })}${button(t('New Folder'), { 'data-action': 'new-folder' }, { disabled, iconName: 'folderPlus' })}${button(t('Upload File'), { 'data-action': 'upload-file' }, { disabled, primary: true, iconName: 'upload' })}<input type="file" data-file-upload multiple hidden${disabled ? ' disabled' : ''}>${button(t('Refresh files'), { 'data-action': 'refresh-files' }, { disabled, iconName: 'refresh', iconOnly: true })}${button(t('Empty trash'), { 'data-action': 'empty-trash' }, { disabled, iconName: 'trash', iconOnly: true })}`

  const viewToggle = trash ? '' : `<div class="v2-file-view-switch" role="group" aria-label="${escapeHtml(t('Layout view'))}">${button(t('List view'), { 'data-file-view-mode': 'list' }, { disabled, iconName: 'viewList', iconOnly: true, pressed: true })}${button(t('Icons view'), { 'data-file-view-mode': 'grid' }, { disabled, iconName: 'viewGrid', iconOnly: true, pressed: false })}</div>`

  const bulkBar = trash ? '' : `<div class="v2-file-bulk" data-file-bulk-bar hidden role="region" aria-label="${escapeHtml(t(msgid('Selection actions')))}"><div class="v2-file-actions">${([
    ['copy', 'Copy', 'copy'],
    ['move', 'Move', 'move'],
    ['compress', 'Compress', 'archive'],
    ['extract', 'Extract', 'extract'],
  ] as const).map(([action, label, iconName]) => button(t(label), { 'data-file-selection-action': action, 'data-capability-unavailable': !relocatable }, { disabled: true, iconName })).join('')}<span class="v2-file-bulk__sep" aria-hidden="true"></span>${button(t('Rename'), { 'data-file-quick-action': 'rename' }, { disabled: true, iconName: 'rename' })}${button(t('Cut'), { 'data-file-quick-action': 'cut' }, { disabled: true, iconName: 'cut' })}${button(t('Copy to clipboard'), { 'data-file-quick-action': 'clipboard-copy' }, { disabled: true, iconName: 'copy' })}${button(t('Move to trash'), { 'data-file-quick-action': 'trash' }, { disabled: true, iconName: 'trash', extraClass: 'v2-btn--soft-danger' })}</div></div>`

  const clipboardBar = trash ? '' : `<div class="v2-file-clipboard" data-file-clipboard-bar hidden role="region" aria-label="${escapeHtml(t('Clipboard'))}"><span class="v2-file-clipboard__text" data-file-clipboard-text></span><div class="v2-file-clipboard__actions">${button(t('Paste here'), { 'data-action': 'clipboard-paste' }, { disabled, primary: true, iconName: 'paste' })}${button(t('Cancel'), { 'data-action': 'clipboard-clear' }, { disabled, iconName: 'close' })}</div></div>`

  const ssrFolders = (props.surface.files ?? []).filter(file => file.kind === 'folder' && !file.trashed)
  const treePane = trash ? '' : `<div class="v2-file-tree-disclosure" data-file-tree-disclosure><button type="button" class="v2-btn v2-btn--ghost v2-file-tree-disclosure__sum" data-file-tree-toggle aria-expanded="false">${fileIcon('folder', 16)}<span>${escapeHtml(t('Folders'))}</span></button><nav class="v2-file-tree-pane" aria-label="${escapeHtml(t('Folders'))}" data-file-tree-nav><ul class="v2-file-tree" data-file-tree-list><li class="v2-file-tree__node" data-tree-path=""><button type="button" class="v2-file-tree__btn" data-tree-trigger="" aria-current="location"><span class="v2-file-tree__chev" aria-hidden="true">${fileIcon('chevDown', 14)}</span><span class="v2-file-tree__glyph" aria-hidden="true">${fileIcon('home', 16)}</span><bdi dir="ltr" class="v2-mono v2-file-tree__label">${escapeHtml(account?.home ?? '—')}</bdi></button><ul class="v2-file-tree__branch" data-tree-children="">${ssrFolders.map(folder => `<li class="v2-file-tree__node" data-tree-path="${escapeHtml(folder.path)}"><button type="button" class="v2-file-tree__btn" data-tree-trigger="${escapeHtml(folder.path)}"><span class="v2-file-tree__chev" aria-hidden="true">${fileIcon('chevRight', 14)}</span><span class="v2-file-tree__glyph" aria-hidden="true">${fileIcon('folder', 16)}</span><bdi dir="ltr" class="v2-mono v2-file-tree__label">${escapeHtml(folder.name)}</bdi></button></li>`).join('')}</ul></li></ul><div class="v2-file-tree__footer"><a href="/files/trash" class="v2-file-tree__trash-link">${fileIcon('trash', 16)}<span>${escapeHtml(t(msgctxt('xpanel-files', 'Trash')))}</span></a></div></nav></div>`

  const empty = trash ? `<div data-trash-empty hidden>${fileIcon('trash', 24)}<h2>${escapeHtml(t('The trash is empty'))}</h2><p>${escapeHtml(t('Files you move to the trash stay here until you restore them or delete them for good.'))}</p></div>` : ''
  const dropzone = trash || disabled ? '' : `<div class="v2-dropzone" data-file-dropzone role="button" tabindex="0"><span class="v2-dropzone__title">${escapeHtml(t(msgid('Drop files here to upload into this folder')))}</span><span class="v2-dropzone__hint">${escapeHtml(t('Files up to 2 MiB. The upload stays inside this account.'))}</span></div>`
  const fileTools = !trash && !disabled && account ? v2FileToolsCards(t, account.username) : ''

  const explorerHead = `<div class="v2-file-ribbon"><div class="v2-file-ribbon__row">${navControls ? `<div class="v2-file-nav-group">${navControls}</div>` : ''}<div class="v2-file-toolbar">${actions}</div>${filePresentation(t, 'controls')}${viewToggle}</div>${bulkBar}${clipboardBar}</div>`

  const statusFooter = `<div class="v2-file-statusbar">${disabled ? notice(t, { tone: 'warn', text: t('File operations are unavailable.') }) : ''}<p data-file-status role="status" aria-live="polite" hidden></p><progress data-file-archive-progress aria-label="${escapeHtml(t(msgid('Archive in progress')))}" hidden></progress></div>`

  const canvasFooter = trash ? '' : `<div class="v2-file-canvas__foot"><span class="v2-num" data-file-canvas-summary>${escapeHtml(t('Ready'))}</span><span class="v2-muted v2-file-canvas__hint">${escapeHtml(t('Double-click to open · Right-click for menu · F2 rename · Drag folders to move'))}</span></div>`

  const browserPane = `<section class="v2-file-explorer" aria-labelledby="v2-file-list-heading"><h2 id="v2-file-list-heading" class="v2-sr">${escapeHtml(title)}</h2>${explorerHead}<div class="v2-file-browser${trash ? ' v2-file-browser--trash' : ''}">${treePane}<div class="v2-file-canvas" data-file-canvas>${fileTable(t, props, trash)}${trash ? '' : '<div class="v2-file-grid" data-file-grid hidden></div>'}${empty}${canvasFooter}</div></div>${statusFooter}</section>`

  const detailsSection = trash
    ? filePresentation(t, 'details')
    : `<div class="v2-file-details"><div class="v2-file-details__primary">${dropzone}${filePresentation(t, 'closed')}<div data-file-editor-panel hidden>${editor(t, disabled)}</div></div><div class="v2-file-side">${filePresentation(t, 'details')}<div class="v2-file-side__stack">${permissionPolicy(t)}${filePresentation(t, 'uploads')}</div></div></div>`

  return `${head}<div class="v2-files" data-file-manager="${trash ? 'trash' : 'browse'}" data-section="jailed-file-manager" ${account ? `data-account-username="${escapeHtml(account.username)}" data-account-home="${escapeHtml(account.home)}"` : ''}${disabled ? ' data-read-only="true"' : ''}>${browserPane}${detailsSection}${fileWorkspaceTemplates(t, trash)}</div>${fileTools}`
}

export { renderV2DirectoryPrivacyPage, type V2DirectoryPrivacyPageProps } from './privacy.ts'
export { V2_FILES_CSS } from './styles.ts'
