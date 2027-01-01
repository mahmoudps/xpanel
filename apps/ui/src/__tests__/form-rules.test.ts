import { describe, expect, it } from 'vitest'
import { changedPhpIni, isCertificatePem, isContainerName, isDomain, isEmail, isEnvText, isNetwork, isPhpSizeAbove, isPlanName, isPortRange, isUsername, isWholeNumber, parseEnvText, parseLimit, privateKeyProblem, phpIniForm } from '../lib/form-rules.ts'
import { formSyncDecision } from '../lib/live-resource.ts'

const pem = (label: string, body = 'AAAA') => `-----BEGIN ${label}-----\n${body}\n-----END ${label}-----\n`

describe('form rules', () => {
  it('states the server formats of names, addresses and limits', () => {
    expect(['alice', 'a1'].every(isUsername)).toBe(true)
    expect(['', '1a', 'Alice', 'a-b', 'a'.repeat(17)].some(isUsername)).toBe(false)
    expect(['Basic', 'Plan 1.0', 'a'].every(isPlanName)).toBe(true)
    expect(['', ' x', 'x ', 'خطة', 'a/b'].some(isPlanName)).toBe(false)
    expect(['a@example.com', 'a.b+c@sub.example.test'].every(isEmail)).toBe(true)
    expect(['a', 'a@b', '.a@example.com', 'a..b@example.com', 'a b@example.com'].some(isEmail)).toBe(false)
    expect(['example.com', 'example.com.', 'xn--mgbh0fb.example', 'مثال.example', 'a-b.example.test'].every(isDomain)).toBe(true)
    expect(['', 'example', 'example.1', '-a.example', 'a..example', 'a b.example', '*.example.com'].some(isDomain)).toBe(false)
    expect(['web', 'web-app', 'a1'].every(isContainerName)).toBe(true)
    expect(['', 'Web', '-web', 'web-', 'web app', 'a'.repeat(33)].some(isContainerName)).toBe(false)
    expect(['', 'A=1', '# note\n\nA_B=x=y\n'].every(isEnvText)).toBe(true)
    expect(['A', '1A=x', 'A B=x'].some(isEnvText)).toBe(false)
    expect(parseEnvText('# note\n\n A_B=x=y \nEMPTY=\n#C=1\nA_B=z\n')).toEqual({ A_B: 'z', EMPTY: '' })
    expect(['443', '8000-8100'].every(isPortRange)).toBe(true)
    expect(['', '0', '70000', '80-80', '90-80', '80,443', '1-2-3'].some(isPortRange)).toBe(false)
    expect(isWholeNumber('10', 1, 10)).toBe(true)
    expect(['0', '11', '1.5', '-1', ''].some(value => isWholeNumber(value, 1, 10))).toBe(false)
    expect([parseLimit(' Unlimited '), parseLimit('5'), parseLimit('5.5'), parseLimit('')]).toEqual(['unlimited', 5, null, null])
  })

  it('compares a php.ini size with a limit in MiB', () => {
    expect(['129M', '1G', '1g', '131073K', '134217729'].every(value => isPhpSizeAbove(value, 128))).toBe(true)
    expect(['', '128M', '64m', '134217728', '1T', 'x'].some(value => isPhpSizeAbove(value, 128))).toBe(false)
  })

  it('shows what PHP runs with, and saves only what the reader changed', () => {
    const saved = { memory_limit: '256M', session_name: 'shop' }
    const defaults = { memory_limit: '128M', max_execution_time: '30', display_errors: 'Off' }
    const form = phpIniForm(saved, defaults)
    expect(form.ini).toEqual({ memory_limit: '256M', session_name: 'shop', max_execution_time: '30', display_errors: 'Off' })
    expect(changedPhpIni(form)).toEqual(saved)
    expect(changedPhpIni({ ...form, ini: { ...form.ini, memory_limit: '', max_execution_time: '60' } }))
      .toEqual({ memory_limit: '', session_name: 'shop', max_execution_time: '60' })
    expect(phpIniForm({}, undefined).ini).toEqual({})
  })

  it("does not take PHP's own value for the reader's when it changes during the edit", () => {
    const opened = phpIniForm({}, { memory_limit: '128M', max_execution_time: '30' })
    const edited = { ...opened, ini: { ...opened.ini, memory_limit: '256M' } }
    const read = phpIniForm({}, { memory_limit: '128M', max_execution_time: '60' })
    expect(formSyncDecision(opened, edited, read)).toBe('flag')
    expect(changedPhpIni(edited)).toEqual({ memory_limit: '256M' })
  })

  it('takes a single address or a network from its first address', () => {
    expect(['203.0.113.7', '203.0.113.7/32', '203.0.113.0/24', '2001:db8::7', '2001:db8::7/128', '2001:db8::/48', '::/0', '::ffff:203.0.113.7'].every(isNetwork)).toBe(true)
    expect(['', '203.0.113.7/24', '203.0.113.0/33', '256.0.0.1', '1.2.3', '2001:db8::1/48', '2001:db8', '1::2::3', '203.0.113.0/024', '::ffff:203.0.113.700'].some(isNetwork)).toBe(false)
  })

  it('tells whole PEM blocks from other text', () => {
    expect(isCertificatePem(pem('CERTIFICATE') + pem('CERTIFICATE'))).toBe(true)
    expect(['', 'junk', pem('CERTIFICATE') + 'junk', pem('PRIVATE KEY'), '-----BEGIN CERTIFICATE-----\nAAAA\n'].some(isCertificatePem)).toBe(false)
    expect(['PRIVATE KEY', 'RSA PRIVATE KEY', 'EC PRIVATE KEY'].map(label => privateKeyProblem(pem(label)))).toEqual([null, null, null])
    expect(privateKeyProblem(pem('ENCRYPTED PRIVATE KEY'))).toBe('encrypted')
    expect(['', pem('CERTIFICATE'), pem('PRIVATE KEY') + pem('PRIVATE KEY')].map(privateKeyProblem)).toEqual(['format', 'format', 'format'])
  })
})
