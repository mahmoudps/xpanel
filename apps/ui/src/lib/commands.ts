/** What the server gives to run in a terminal, by its first word. */
const COMMAND = '(?:xwhmapi|xuapi|xpanel-ctl|systemctl|mariadb-upgrade|read -rs|for login in|/opt/xpanel/bin/\\S+) '
const START = new RegExp(`^${COMMAND}`)
/** A command, or a DNS record to add. */
const END = new RegExp(`:\\s*\\u2066?((?:${COMMAND}|\\S+ TXT )[^\\u2069]+)\\u2069?$`)

export const isCommand = (code: string) => START.test(code)

/** A message and the command or DNS record it ends with: each that sends its reader to a terminal ends with ": " and the command. */
export function splitCommand(message: string): { readonly text: string; readonly command?: string } {
  const found = END.exec(message)
  return found ? { text: message.slice(0, found.index + 1), command: found[1] } : { text: message }
}
