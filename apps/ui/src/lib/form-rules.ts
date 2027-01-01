/**
 * The server's format rules a form can state before it is sent. The server decides: a rule here never refuses
 * what the server takes, and each takes the value as the form sends it (trimmed, and in lower case where that is sent).
 */

/** The shortest password an account, reseller or mailbox sign-in takes. */
export const PASSWORD_MIN = 8

export const isUsername = (value: string): boolean => /^[a-z][a-z0-9]{0,15}$/.test(value)

/** A full name of at least two labels; the server alone judges one written in another script. */
export const isDomain = (value: string): boolean =>
  /[^\x20-\x7e]/.test(value) || /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]{0,61}[a-z0-9]\.?$/i.test(value)

export const isPlanName = (value: string): boolean => /^[A-Za-z0-9](?:[A-Za-z0-9 _.-]{0,62}[A-Za-z0-9_.-])?$/.test(value)

export const isEmail = (value: string): boolean =>
  /^[A-Za-z0-9_%+-]+(?:\.[A-Za-z0-9_%+-]+)*@[^\s@/\\.]+(?:\.[^\s@/\\.]+)+$/.test(value)

/** A port from 1 to 65535, or a range that runs upwards, such as 8000-8100. */
export function isPortRange(value: string): boolean {
  const ports = value.split('-')
  return ports.length <= 2 && ports.every(port => /^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535)
    && (ports.length === 1 || Number(ports[0]) < Number(ports[1]))
}

/** The name of a container stack, a container application or a network of an account. */
export const isContainerName = (value: string): boolean => /^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$/.test(value)

/** `NAME=value` lines, blank lines and `#` comments. */
export const isEnvText = (text: string): boolean =>
  text.split('\n').every(line => /^\s*(?:#.*|[A-Za-z_][A-Za-z0-9_]{0,63}=.*)?$/.test(line.trim()))

/** The variables of such a text; the last line of a name counts. */
export function parseEnvText(text: string): Record<string, string> {
  const env: Record<string, string> = {}
  for (const rawLine of text.split('\n')) {
    const line = rawLine.trim()
    const eq = line.indexOf('=')
    if (!line.startsWith('#') && eq > 0) env[line.slice(0, eq).trim()] = line.slice(eq + 1).trim()
  }
  return env
}

export function isWholeNumber(value: string, min: number, max: number): boolean {
  return /^\d{1,15}$/.test(value.trim()) && Number(value) >= min && Number(value) <= max
}

/** Whether a php.ini size (`64M`, `1G`) is larger than `mb` MiB; text that is no size is the server's to refuse. */
export function isPhpSizeAbove(value: string, mb: number): boolean {
  const size = /^(\d{1,12})([KMG]?)$/i.exec(value.trim())
  return size !== null && Number(size[1]) * 1024 ** ['', 'K', 'M', 'G'].indexOf(size[2]!.toUpperCase()) > mb * 1024 ** 2
}

type PhpIni = Readonly<Record<string, string>>

/** A php.ini form: the values it shows, and the saved and PHP's own values it was opened with. */
export interface PhpIniForm {
  readonly ini: Record<string, string>
  readonly own: PhpIni
  readonly defaults: PhpIni
}

/** Shows the saved values, and what PHP runs with where none is saved. */
export function phpIniForm(own: PhpIni, defaults: PhpIni = {}): PhpIniForm {
  return { ini: { ...defaults, ...own }, own, defaults }
}

/**
 * What such a form sends: a value nobody changed from PHP's own is not saved as one of the reader's.
 * It compares with what the form was opened with: PHP's own values can change while it is edited.
 */
export function changedPhpIni({ ini, own, defaults }: PhpIniForm): Record<string, string> {
  return Object.fromEntries(Object.entries(ini).filter(([key, value]) => key in own || value.trim() !== defaults[key]))
}

/** A capacity as the API takes it: a whole number or `unlimited`; null for anything else. */
export function parseLimit(raw: string): number | 'unlimited' | null {
  const value = raw.trim().toLowerCase()
  if (value === 'unlimited') return value
  return /^\d{1,10}$/.test(value) ? Number(value) : null
}

/** The labels of the PEM blocks in `text`, or null when it holds anything besides whole blocks. */
function pemLabels(text: string): readonly string[] | null {
  const block = /-----BEGIN ([A-Z ]+)-----\s([A-Za-z0-9+/=\s]+?)\s-----END \1-----/g
  if (text.replace(block, '').trim()) return null
  return [...text.matchAll(block)].map(match => match[1]!)
}

/** One certificate or more, and nothing else. */
export const isCertificatePem = (text: string): boolean =>
  Boolean(pemLabels(text)?.length && pemLabels(text)?.every(label => label === 'CERTIFICATE'))

/** What is wrong with a private key: it has a passphrase, or it is not exactly one whole key; null when it is fine. */
export function privateKeyProblem(text: string): 'encrypted' | 'format' | null {
  if (/ENCRYPTED PRIVATE KEY|Proc-Type:/i.test(text)) return 'encrypted'
  const labels = pemLabels(text)
  return labels?.length === 1 && /^(?:RSA |EC )?PRIVATE KEY$/.test(labels[0]!) ? null : 'format'
}

/** The message for `privateKeyProblem`. */
export function privateKeyMessage(t: (key: string) => string, text: string): string | null {
  const problem = privateKeyProblem(text)
  return problem && t(problem === 'encrypted' ? 'forms.privateKeyPassphrase' : 'forms.privateKeyPem')
}

function ipBits(address: string): readonly number[] | null {
  if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(address)) {
    const bytes = address.split('.').map(Number)
    return bytes.every(byte => byte < 256) ? bytes.flatMap(byte => bitsOf(byte, 8)) : null
  }
  // The last two words of an IPv6 address may be written as an IPv4 one.
  const halves = address.replace(/:(\d+)\.(\d+)\.(\d+)\.(\d+)$/, (_, ...quad) => {
    const [a, b, c, d] = quad.map(byte => (Number(byte) < 256 ? Number(byte).toString(16).padStart(2, '0') : '-'))
    return `:${a}${b}:${c}${d}`
  }).split('::')
  if (!address.includes(':') || halves.length > 2) return null
  const words = halves.map(half => (half ? half.split(':') : []))
  const missing = 8 - words.flat().length
  if (halves.length === 2 ? missing < 1 : missing !== 0) return null
  const all = [...words[0]!, ...Array<string>(missing).fill('0'), ...(words[1] ?? [])]
  return all.every(word => /^[0-9a-f]{1,4}$/i.test(word)) ? all.flatMap(word => bitsOf(parseInt(word, 16), 16)) : null
}

const bitsOf = (value: number, width: number): number[] =>
  Array.from({ length: width }, (_, index) => (value >> (width - 1 - index)) & 1)

/** Whether a network, or one address, holds `address`. */
export function networkHolds(network: string, address: string): boolean {
  const [first, prefix] = network.split('/')
  const from = ipBits(first!)
  const bits = ipBits(address)
  if (!from || !bits || from.length !== bits.length) return false
  const length = prefix === undefined ? bits.length : Number(prefix)
  return bits.every((bit, index) => index >= length || bit === from[index])
}

/** An IPv4 or IPv6 address, or a network written from its first address, such as 203.0.113.0/24. */
export function isNetwork(value: string): boolean {
  const [address, prefix, ...more] = value.split('/')
  const bits = ipBits(address!)
  if (!bits || more.length) return false
  if (prefix === undefined) return true
  return /^(?:0|[1-9]\d{0,2})$/.test(prefix) && Number(prefix) <= bits.length && bits.slice(Number(prefix)).every(bit => bit === 0)
}
