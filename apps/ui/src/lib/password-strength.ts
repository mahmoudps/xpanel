const CLASSES: readonly (readonly [RegExp, number])[] = [
  [/[a-z]/, 26],
  [/[A-Z]/, 26],
  [/[0-9]/, 10],
  [/[ -/:-@[-`{-~]/, 33],
  [/[^\x00-\x7f]/, 100],
]

/**
 * Entropy estimate in bits, at most 100: the length (a repeat of the previous character adds nothing) times log2 of
 * the character classes used. The same rule as `password_strength` in the API, which decides.
 */
export function passwordStrength(password: string): number {
  const characters = [...password]
  const length = characters.filter((character, index) => character !== characters[index - 1]).length
  const pool = CLASSES.reduce((sum, [pattern, size]) => (pattern.test(password) ? sum + size : sum), 0)
  return pool === 0 ? 0 : Math.min(100, Math.floor(length * Math.log2(pool)))
}

const PASSWORD_SETS = ['ABCDEFGHJKLMNPQRSTUVWXYZ', 'abcdefghijkmnopqrstuvwxyz', '23456789', '!@#$%^&*-_=+'] as const

/** A random password with one character of each set at a random place; look-alike characters are left out. */
export function generatePassword(length = 16): string {
  const all = PASSWORD_SETS.join('')
  const random = new Uint32Array(length * 2)
  for (;;) {
    crypto.getRandomValues(random)
    const chars = Array.from({ length }, (_, i) => {
      const set = i < PASSWORD_SETS.length ? PASSWORD_SETS[i]! : all
      return set[random[i]! % set.length]!
    })
    for (let i = length - 1; i > 0; i--) {
      const j = random[length + i]! % (i + 1)
      ;[chars[i], chars[j]] = [chars[j]!, chars[i]!]
    }
    const password = chars.join('')
    // A repeated neighbour adds no strength in passwordStrength, so that draw is dropped.
    if (!/(.)\1/.test(password)) return password
  }
}
