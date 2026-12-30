const BYTE_AS_CHARACTER = /[\u{10FF01}-\u{10FFFF}]/gu
const windows1256 = new TextDecoder('windows-1256')

/** A file name or path as people read it, for showing only: the server is always given the name it sent.
 *  It sends each byte of a name that is not UTF-8 text as the character U+10FF00 plus the byte; old
 *  sites wrote such names in Windows-1256. A line break or another control character reads as a space. */
export function readableName(name: string): string {
  return name.replace(BYTE_AS_CHARACTER, (char) => {
    const byte = char.codePointAt(0)! - 0x10FF00
    return byte < 0x20 || byte === 0x7f ? ' ' : windows1256.decode(Uint8Array.of(byte))
  })
}

/** Why a name should be given anew: other programs do not read it as it is meant. */
export function nameProblem(name: string): 'oldEncoding' | 'hiddenCharacter' | null {
  if (/[\u{10FF80}-\u{10FFFF}]/u.test(name)) return 'oldEncoding'
  return readableName(name) === name ? null : 'hiddenCharacter'
}
