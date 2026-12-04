import { createHash } from 'node:crypto'
import type { DocumentProps, ThemeAsset, UiTheme } from '../contract.ts'
import { SIGNATURE_CSS } from './styles.ts'

export const SIGNATURE_THEME_ID = 'signature'
export const SIGNATURE_THEME_LABEL = 'Signature theme'

const body = SIGNATURE_CSS.trim() + '\n'
const path = `/assets/themes/${SIGNATURE_THEME_ID}/styles.css` as const
const version = createHash('sha256').update(body).digest('hex').slice(0, 16)

export const signatureStylesheet: Readonly<ThemeAsset> = Object.freeze({
  path, href: `${path}?v=${version}`, contentType: 'text/css; charset=utf-8', body,
})

const HTML_TAG = /^<!doctype html>\s*<html\b[^>]*>/i

/** Marks the document for the Signature layer and links its stylesheet after every base stylesheet. */
export const renderSignatureDocument = (base: UiTheme, props: DocumentProps): string => {
  const html = base.renderDocument(props)
  if (!HTML_TAG.test(html) || !html.includes('</head>')) throw new Error('signature_document_shape_unexpected')
  const marked = html.replace(HTML_TAG, match => `${match.slice(0, -1)} data-ui-skin="${SIGNATURE_THEME_ID}">`)
  return marked.replace('</head>', `<link rel="stylesheet" href="${signatureStylesheet.href}">\n</head>`)
}

/** Builds Signature on top of its base theme; the registry supplies the base so themes never import each other. */
export function createSignatureTheme(base: UiTheme): UiTheme {
  return Object.freeze<UiTheme>({
    ...base,
    id: SIGNATURE_THEME_ID,
    baseId: base.id,
    label: SIGNATURE_THEME_LABEL,
    assets: Object.freeze([signatureStylesheet]),
    renderDocument: props => renderSignatureDocument(base, props),
  })
}
