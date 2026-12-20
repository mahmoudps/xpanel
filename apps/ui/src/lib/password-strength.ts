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
