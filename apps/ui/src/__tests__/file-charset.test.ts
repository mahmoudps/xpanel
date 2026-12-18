import { describe, expect, it } from 'vitest'
import { encodeSingleByteText } from '../surfaces/xpanel/files/shared.tsx'

describe('encodeSingleByteText', () => {
  it('writes one byte per character in the chosen charset', () => {
    expect(Array.from(encodeSingleByteText('Café', 'ISO-8859-1') ?? [])).toEqual([0x43, 0x61, 0x66, 0xe9])
    expect(Array.from(encodeSingleByteText('abc\n', 'US-ASCII') ?? [])).toEqual([0x61, 0x62, 0x63, 0x0a])
  })

  it('refuses text the charset cannot hold, so nothing is overwritten', () => {
    expect(encodeSingleByteText('Café', 'US-ASCII')).toBeNull()
    expect(encodeSingleByteText('مرحبا', 'ISO-8859-1')).toBeNull()
    expect(encodeSingleByteText('€', 'ISO-8859-1')).toBeNull()
  })
})
