import { describe, expect, it } from 'vitest'
import { reasonLabel, stateLabel } from '../lib/state-labels.ts'

describe('stateLabel', () => {
  it('reads a known code in each language, whatever its separator', () => {
    expect(stateLabel('en', 'not_installed')).toBe('Not installed')
    expect(stateLabel('en', 'not-installed')).toBe('Not installed')
    expect(stateLabel('ar', 'saved_only')).toBe('محفوظ فقط')
    expect(stateLabel('ar', 'Rolled-Back')).toBe('تم التراجع')
  })

  it('never shows an unknown code raw', () => {
    expect(stateLabel('en', 'waiting_for_peer')).toBe('Waiting for peer')
    expect(stateLabel('ar', 'waiting-for-peer')).toBe('Waiting for peer')
  })
})

describe('reasonLabel', () => {
  it('gives a code its words, whatever its separator or case', () => {
    expect(reasonLabel('ar', 'nginx_config_unreadable')).toBe('تعذّرت قراءة إعدادات nginx')
    expect(reasonLabel('en', 'isolated-composer-runner-unavailable')).toBe('Composer cannot be run on this server')
    expect(reasonLabel('en', 'COMPOSER_JSON_MISSING')).toBe('No composer.json in this site')
    expect(reasonLabel('ar', 'unavailable')).toBe('غير متاح')
    expect(reasonLabel('en', 'new-host-code')).toBe('New host code')
  })

  it('keeps a sentence the server wrote and gives nothing for no reason', () => {
    expect(reasonLabel('ar', 'terminal helper unavailable')).toBe('terminal helper unavailable')
    expect(reasonLabel('ar', 'Refused.')).toBe('Refused.')
    expect(reasonLabel('en', 'pdns.service')).toBe('pdns.service')
    expect(reasonLabel('en', null)).toBeUndefined()
    expect(reasonLabel('en', '')).toBeUndefined()
  })

  it('has Arabic words for every code the host observation pages receive', () => {
    const codes = [
      'terminal_helper_not_installed', 'not-installed', 'quota_state_unconfirmed', 'mount_observation_failed',
      'filesystem_not_supported', 'nginx_config_unreadable', 'nginx_real_ip_unrecognized', 'host_unverified',
      'host_agent_unavailable', 'config_missing', 'too_large', 'listener_not_found', 'inconsistent_render',
      'unexpected_path', 'certificate_missing', 'unreadable', 'not_pem', 'unparsable', 'expired', 'expiring',
      'not-yet-valid', 'hostname-not-covered', 'key-missing', 'isolated-composer-runner-unavailable',
      'composer-json-missing', 'project-read-unavailable', 'invalid-project-data', 'parsed', 'malformed',
      'too-large', 'not-regular', 'not-read', 'ok', 'warn', 'critical', 'active', 'suspended', 'terminating',
    ]
    for (const code of codes) expect(reasonLabel('ar', code), code).toMatch(/[\u0600-\u06ff]/)
  })
})
