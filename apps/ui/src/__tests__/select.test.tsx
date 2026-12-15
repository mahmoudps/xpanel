import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'
import {
  fromRadixSelectValue,
  resolveRadixSelectRootValue,
  Select,
  toRadixSelectValue,
  type SelectOption,
} from '../components/Select.tsx'
import { I18nProvider } from '../lib/i18n.tsx'

describe('Select empty-string option sentinel mapping', () => {
  const optionsWithEmpty: readonly SelectOption[] = [
    { value: '', label: 'All accounts' },
    { value: 'alice', label: 'alice' },
    { value: 'bob', label: 'bob' },
  ]

  const optionsWithoutEmpty: readonly SelectOption[] = [
    { value: 'alice', label: 'alice' },
    { value: 'bob', label: 'bob' },
  ]

  it('maps empty string to a non-empty internal sentinel and round-trips back to empty string', () => {
    const sentinel = toRadixSelectValue('')
    expect(sentinel).not.toBe('')
    expect(sentinel.length).toBeGreaterThan(0)
    expect(fromRadixSelectValue(sentinel)).toBe('')
  })

  it('passes non-empty values through unchanged in both directions', () => {
    expect(toRadixSelectValue('alice')).toBe('alice')
    expect(fromRadixSelectValue('alice')).toBe('alice')
    expect(toRadixSelectValue('0')).toBe('0')
    expect(fromRadixSelectValue('0')).toBe('0')
  })

  it('maps empty root value to sentinel only when options include an empty-string item', () => {
    const sentinel = toRadixSelectValue('')
    expect(resolveRadixSelectRootValue('', optionsWithEmpty)).toBe(sentinel)
    expect(resolveRadixSelectRootValue('', optionsWithoutEmpty)).toBe('')
    expect(resolveRadixSelectRootValue('alice', optionsWithEmpty)).toBe('alice')
    expect(resolveRadixSelectRootValue('alice', optionsWithoutEmpty)).toBe('alice')
  })

  it('renders Select with empty-string options without throwing and keeps placeholder vs selected empty option distinct', () => {
    const onChange = vi.fn()

    const withEmptySelected = renderToStaticMarkup(
      <I18nProvider>
        <Select
          value=""
          onValueChange={onChange}
          options={optionsWithEmpty}
          placeholder="Choose account"
          ariaLabel="Account filter"
        />
      </I18nProvider>,
    )
    expect(withEmptySelected).toContain('role="combobox"')
    expect(withEmptySelected).not.toContain('data-placeholder')

    const withPlaceholder = renderToStaticMarkup(
      <I18nProvider>
        <Select
          value=""
          onValueChange={onChange}
          options={optionsWithoutEmpty}
          placeholder="Choose account"
          ariaLabel="Account picker"
        />
      </I18nProvider>,
    )
    expect(withPlaceholder).toContain('data-placeholder')
    expect(withPlaceholder).toContain('Choose account')

    const withNonEmptySelected = renderToStaticMarkup(
      <I18nProvider>
        <Select
          value="alice"
          onValueChange={onChange}
          options={optionsWithEmpty}
          ariaLabel="Account filter"
        />
      </I18nProvider>,
    )
    expect(withNonEmptySelected).toContain('role="combobox"')
    expect(withNonEmptySelected).not.toContain('data-placeholder')
  })
})
