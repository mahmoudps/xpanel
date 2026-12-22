import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ActionMenu } from '../components/ActionMenu.tsx'
import { Button } from '../components/Button.tsx'
import { Combobox, filterOptions } from '../components/Combobox.tsx'
import { ConfirmDialog, requiresReview } from '../components/ConfirmDialog.tsx'
import { CronBuilder, describeCronExpression } from '../components/CronBuilder.tsx'
import { Drawer } from '../components/Drawer.tsx'
import { Field } from '../components/Field.tsx'
import { Input } from '../components/Input.tsx'
import { fromRadixSelectValue, resolveRadixSelectRootValue, toRadixSelectValue } from '../components/Select.tsx'
import { Switch } from '../components/Switch.tsx'
import { Tabs } from '../components/Tabs.tsx'
import { schedulePreflight, Wizard } from '../components/Wizard.tsx'
import { ApiError } from '../lib/api-client.ts'
import { I18nProvider } from '../lib/i18n.tsx'

// Render the portal inline while retaining the actual Radix content and control attributes.
vi.mock('@radix-ui/react-dialog', async original => ({
  ...await original<typeof import('@radix-ui/react-dialog')>(),
  Portal: ({ children }: { children: ReactNode }) => children,
}))

function render(child: ReactNode) {
  return renderToStaticMarkup(<I18nProvider>{child}</I18nProvider>)
}

describe('form controls', () => {
  it('keeps the accessible action name while busy and disables activation', () => {
    const html = render(<Button iconOnly loading aria-busy={false}>Save</Button>)
    expect(html).toContain('aria-busy="true"')
    expect(html).toContain('aria-disabled="true"')
    expect(html).toContain('disabled=""')
    expect(html).toContain('>Save<')
  })

  it('links the error and the original help to the field and the visibility control', () => {
    const html = render(
      <Field id="phrase" label="Passphrase" hint="Use a phrase" error="Too short" required>
        {({ id, describedBy, invalid }) => (
          <Input type="password" id={id} allowPasswordToggle aria-describedby={describedBy} aria-invalid={invalid} />
        )}
      </Field>,
    )
    expect(html).toContain('for="phrase"')
    expect(html).toContain('Required')
    expect(html).toContain('aria-describedby="phrase-err phrase-hint"')
    expect(html).toContain('aria-invalid="true"')
    expect(html).toContain('role="alert"')
    expect(html).toContain('Use a phrase')
    expect(html).toContain('aria-controls="phrase"')
    expect(html).toContain('type="password"')
    expect(html.toLowerCase()).toContain('spellcheck="false"')
    const unnamed = render(<Input type="password" allowPasswordToggle />)
    const inputId = unnamed.match(/<input[^>]* id="([^"]+)"/)?.[1]
    expect(inputId).toBeTruthy()
    expect(unnamed).toContain(`aria-controls="${inputId}"`)
  })

  it('preserves the meaning of disabled switches and starts on an enabled tab', () => {
    const html = render(<Switch id="notice" checked disabled label="Alerts" description="Daily summary" onCheckedChange={vi.fn()} />)
    expect(html).toContain('aria-checked="true"')
    expect(html).toContain('aria-describedby="notice-description"')
    expect(html).toContain('id="notice-description"')
    expect(html).toContain('disabled=""')
    const tabs = render(<Tabs defaultValue="locked" items={[
      { value: 'locked', label: 'Locked', content: 'Restricted', disabled: true },
      { value: 'open', label: 'Available', content: 'Enabled section' },
    ]} />)
    expect(tabs).toContain('Enabled section')
    expect(tabs).not.toContain('Restricted')
  })

  it('distinguishes a blank choice from an identifier containing the internal marker', () => {
    const marker = toRadixSelectValue('')
    const values = ['', marker, marker + marker, marker + 'x', 'a']
    expect(new Set(values.map(toRadixSelectValue)).size).toBe(values.length)
    for (const value of values) {
      expect(fromRadixSelectValue(resolveRadixSelectRootValue(value, [{ value, label: value }]))).toBe(value)
    }
  })

  it('prioritizes exact account IDs, preserves their punctuation and searches Arabic labels', () => {
    const options = [
      { value: 'host-a.example.invalid', label: 'Example', description: 'البريد' },
      { value: 'other', label: 'host-a' },
      { value: 'host-a', label: 'النطاق' },
    ]
    expect(filterOptions(options, ' HOST-A ').map(item => item.value)).toEqual(['host-a', 'other', 'host-a.example.invalid'])
    expect(filterOptions(options, 'hosta')).toEqual([])
    expect(filterOptions(options, 'البريد')).toEqual([options[0]])
    expect(filterOptions(options, 'النطاق')).toEqual([options[2]])
    const html = render(<Combobox options={options} value="host-a" ariaLabel="Account" onChange={vi.fn()} />)
    expect(html).toContain('aria-haspopup="dialog"')
    expect(html).toContain('aria-describedby=')
    expect(html).toContain('النطاق')
    expect(render(<ActionMenu items={[]} />)).toBe('')
    expect(render(<ActionMenu items={[{ id: 'keep', label: 'Keep', onSelect: vi.fn() }]} />)).toContain('aria-haspopup="menu"')
  })

  it('shows incomplete schedules verbatim without guessing missing fields or dropping extras', () => {
    for (const expression of ['0 0 *', '0 0 * * * 2']) {
      expect(describeCronExpression(expression, 'en')).toBe(expression)
      const html = render(<CronBuilder value={expression} onChange={vi.fn()} />)
      expect(html).toContain(`value="${expression}"`)
      expect(html).toContain('aria-invalid="true"')
      expect(html).toContain('Enter the five schedule fields in order.')
      expect(html).not.toContain('Daily at')
    }
    expect(describeCronExpression('\u0660   \u06f0 * * *', 'ar')).toBe('يوميًا عند 00:00')
    expect(describeCronExpression('30 3 * * 2', 'ar')).toContain('يوم الأسبوع: 2')
  })
})

describe('confirmation safety', () => {
  it('names the item and the effect, states whether it can be undone, asks for nothing typed and confirms with one click', () => {
    const dialog = render(
      <ConfirmDialog open onOpenChange={vi.fn()} title="Review" description="The account is deleted."
        targetLabel="account" reversible={false} onConfirm={vi.fn()} />,
    )
    expect(dialog).toMatch(/<bdi dir="ltr"[^>]*>account</)
    expect(dialog).toContain('The account is deleted.')
    expect(dialog).toContain('Cannot be undone')
    expect(render(
      <ConfirmDialog open onOpenChange={vi.fn()} title="Review" description="Demo mode turns on."
        targetLabel="account" reversible onConfirm={vi.fn()} />,
    )).toContain('Can be undone')
    expect(dialog).not.toMatch(/<(input|textarea|select)\b/)
    expect(dialog).toMatch(/<button[^>]*data-dialog-initial=[^>]*>Cancel</)
    expect(dialog).toMatch(/<button[^>]*>Confirm</)
    expect(dialog).not.toContain('disabled=""')
  })

  it('requires a new review after an unverified outcome or a changed state', () => {
    for (const flag of ['unknownOutcome', 'verificationRequired', 'stateChanged']) {
      expect(requiresReview(new ApiError(503, 'Verify', { [flag]: true }))).toBe(true)
    }
    expect(requiresReview(new ApiError(422, 'Invalid', { stateChanged: false }))).toBe(false)
    const drawer = render(<Drawer open busy title="Review" onOpenChange={vi.fn()}>Plan</Drawer>)
    expect(drawer).toContain('aria-busy="true"')
    expect(drawer).toContain('role="dialog"')
    expect(drawer).toMatch(/<button[^>]* disabled=""/)
    expect(drawer).not.toContain('aria-describedby=')
  })
})

describe('wizard feedback', () => {
  afterEach(() => { vi.useRealTimers() })

  it('cancels a queued check and discards an older in-flight answer after the key changes', async () => {
    vi.useFakeTimers()
    const publish = vi.fn()
    const queued = vi.fn(async () => ({ ok: true, message: 'queued' }))
    const cancelQueued = schedulePreflight(queued, publish, 'Unavailable')
    cancelQueued()
    const first = Promise.withResolvers<{ ok: boolean; message: string }>()
    const check = vi.fn((_signal: AbortSignal) => first.promise)
    const cancelFirst = schedulePreflight(check, publish, 'Unavailable')
    await vi.advanceTimersByTimeAsync(300)
    expect(queued).not.toHaveBeenCalled()
    cancelFirst()
    expect(check.mock.calls[0]?.[0].aborted).toBe(true)
    schedulePreflight(async () => ({ ok: false, message: 'Review' }), publish, 'Unavailable')
    await vi.advanceTimersByTimeAsync(300)
    first.resolve({ ok: true, message: 'stale' })
    await first.promise
    expect(publish).toHaveBeenCalledExactlyOnceWith({ ok: false, message: 'Review' })
  })

  it('reports a failed check without printing the thrown error', async () => {
    vi.useFakeTimers()
    const publish = vi.fn()
    schedulePreflight(async () => { throw new Error('test failure') }, publish, 'Unavailable')
    await vi.advanceTimersByTimeAsync(300)
    expect(publish).toHaveBeenCalledExactlyOnceWith({ ok: false, message: 'Unavailable' })
  })

  it('disables final submission until the page has a valid review', () => {
    const html = render(
      <Wizard steps={[{ id: 'apply', title: 'Review', content: 'Plan' }]}
        submitLabel="Restore" submitDisabled onSubmit={vi.fn()} />,
    )
    expect(html).toMatch(/<button[^>]* disabled=""[^>]*>Restore</)
  })

  it('names the progress indicator, exposes real percentages and leaves missing measurements indeterminate', () => {
    const wizard = (percent?: number, status: 'running' | 'failed' = 'running') => render(
      <Wizard steps={[{ id: 'check', title: 'Review', content: 'Plan' }]} onSubmit={vi.fn()}
        jobProgress={{ status, message: 'Checking', percent }} />,
    )
    const measured = wizard(12.5)
    expect(measured).toContain('aria-current="step"')
    expect(measured).toMatch(/<progress[^>]* aria-label="[^"]+"/)
    expect(measured).toContain('12.5%')
    expect(measured).toContain('value="12.5"')
    expect(wizard(0)).toContain('value="0"')
    for (const percent of [undefined, Number.NaN, Infinity, -1, 101]) {
      const unknown = wizard(percent)
      expect(unknown).toContain('<progress')
      expect(unknown).not.toMatch(/<progress[^>]* value=/)
    }
    expect(wizard(undefined, 'failed')).not.toContain('<progress')
  })
})
