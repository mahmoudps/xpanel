// Signs applications/dist/index.payload.json with an Ed25519 key and writes the file to publish,
// docs/applications/index.json.
//
//   openssl genpkey -algorithm ed25519 -out <private key file>       # once, kept outside this repository
//   node applications/tools/sign.mjs --key <private key file> --key-id <id>
//
// It prints the public key as the panel's `application_keys.json` holds it.
import { createPrivateKey, createPublicKey, sign, verify } from 'node:crypto'
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { parseArgs } from 'node:util'
import { applications, built } from './lib.mjs'

const { values } = parseArgs({ options: { key: { type: 'string' }, 'key-id': { type: 'string' } } })
const keyId = values['key-id']
if (!values.key || !/^[a-z][a-z0-9._-]{0,63}$/.test(keyId ?? '')) throw new Error('--key <private key file> --key-id <id>')

const key = createPrivateKey(readFileSync(values.key))
if (key.asymmetricKeyType !== 'ed25519') throw new Error('the key is not an Ed25519 key')
const payload = readFileSync(built, 'utf8')
const signed = Buffer.from(`xpanel-application-index-v1\n${payload}`)
const signature = sign(null, signed, key)
const publicKey = createPublicKey(key)
if (!verify(null, signed, publicKey, signature)) throw new Error('the signature does not verify')
const published = join(applications, '../docs/applications/index.json')
mkdirSync(dirname(published), { recursive: true })
writeFileSync(published, JSON.stringify({ keyId, payload, signature: signature.toString('hex') }))
console.log(JSON.stringify({ keyId, algorithm: 'ed25519', publicKey: publicKey.export({ type: 'spki', format: 'pem' }) }))
console.log(published)
