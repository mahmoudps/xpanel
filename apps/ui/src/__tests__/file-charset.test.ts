import { describe, expect, it } from 'vitest'
import { nameProblem, readableName } from '../lib/file-names.ts'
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

describe('readableName', () => {
  it('reads the bytes of an old name as Windows-1256 and leaves every other name as it is', () => {
    const old = '\u{10FFD5}\u{10FFE6}\u{10FFD1}\u{10FFC9}.jpg'
    expect(readableName(`site/${old}`)).toBe('site/صورة.jpg')
    expect(readableName('Icon\u{10FF0D}')).toBe('Icon ')
    expect(readableName('صورة.jpg')).toBe('صورة.jpg')
    expect([old, 'Icon\u{10FF0D}', 'صورة.jpg', 'a.txt'].map(nameProblem)).toEqual(['oldEncoding', 'hiddenCharacter', null, null])
  })
})
