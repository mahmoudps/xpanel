import type { AuthContextResponse } from './types.ts'

/** Whether this browser can use a passkey at the address it has open. */
export function passkeysWork(context: AuthContextResponse): boolean {
  return Boolean(context.passkeys && context.publicOrigin)
    && new URL(context.publicOrigin ?? '').hostname === window.location.hostname
    && typeof window.PublicKeyCredential?.parseRequestOptionsFromJSON === 'function'
}

export interface CreationOptions { readonly publicKey: PublicKeyCredentialCreationOptionsJSON }
export interface RequestOptions { readonly publicKey: PublicKeyCredentialRequestOptionsJSON }

/** Has the device make a passkey; `null` when the person or the device does not give one. */
export const makePasskey = ({ publicKey }: CreationOptions) =>
  given(() => navigator.credentials.create({ publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(publicKey) }))

/** Has the device answer with one of its passkeys; `null` when the person or the device does not give one. */
export const askPasskey = ({ publicKey }: RequestOptions) =>
  given(() => navigator.credentials.get({ publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(publicKey) }))

async function given(ask: () => Promise<Credential | null>): Promise<Credential | null> {
  try {
    return await ask()
  } catch (err) {
    // Cancelled, too late, or already on this device: the browser has told the person which.
    if (err instanceof DOMException) return null
    throw err
  }
}
