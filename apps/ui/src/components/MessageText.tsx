import { splitCommand } from '../lib/commands.ts'
import { CodeBlock } from './CodeBlock.tsx'

/** A message of the server; the command it ends with stands under it in a frame of its own. Not for a `<p>`. */
export function MessageText({ message }: { readonly message: string }) {
  const { text, command } = splitCommand(message)
  return <>{text}{command && <div className="mt-2"><CodeBlock code={command} /></div>}</>
}
