/**
 * Whether the terminal itself wrote this, as an answer that carries text (a title, a colour, a setting).
 * Output on the screen can ask for such an answer, so it never reaches the shell as if it was typed.
 * Answers of numbers alone, as the place of the cursor, go through: full-screen programs wait for them.
 */
export function isTextReply(data: string): boolean {
  return /^\u001b[P\]_^X]/.test(data)
}
