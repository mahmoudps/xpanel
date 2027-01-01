//! A passkey device in software: it makes a key and signs as a browser with a real device does.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const USER_PRESENT: u8 = 0x01;
const USER_VERIFIED: u8 = 0x04;
const HAS_KEY: u8 = 0x40;

pub struct Device {
    key: EcdsaKeyPair,
    id: Vec<u8>,
    user: Vec<u8>,
    counter: u32,
}

fn b64(bytes: impl AsRef<[u8]>) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn client_data(kind: &str, options: &Value, origin: &str) -> Vec<u8> {
    let challenge = &options["publicKey"]["challenge"];
    assert!(
        challenge.as_str().is_some_and(|c| c.len() >= 22),
        "{options}"
    );
    json!({ "type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false })
        .to_string()
        .into_bytes()
}

fn device_data(host: &str, flags: u8, counter: u32) -> Vec<u8> {
    let mut data = Sha256::digest(host.as_bytes()).to_vec();
    data.push(flags);
    data.extend(counter.to_be_bytes());
    data
}

impl Device {
    /// `navigator.credentials.create`: the device and what the browser sends to the panel.
    pub fn create(options: &Value, origin: &str) -> (Self, Value) {
        let random = SystemRandom::new();
        let algorithm = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(algorithm, &random).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(algorithm, pkcs8.as_ref(), &random).unwrap();
        let user = options["publicKey"]["user"]["id"].as_str().unwrap();
        let device = Self {
            id: Sha256::digest(key.public_key().as_ref()).to_vec(),
            user: URL_SAFE_NO_PAD.decode(user).unwrap(),
            counter: 1,
            key,
        };
        let host = options["publicKey"]["rp"]["id"].as_str().unwrap();
        let mut data = device_data(host, USER_PRESENT | USER_VERIFIED | HAS_KEY, device.counter);
        data.extend([0; 16]);
        data.extend((device.id.len() as u16).to_be_bytes());
        data.extend(&device.id);
        // The public key as CBOR: {1: 2, 3: -7, -1: 1, -2: x, -3: y}.
        let point = device.key.public_key().as_ref();
        data.extend([0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
        data.extend(&point[1..33]);
        data.extend([0x22, 0x58, 0x20]);
        data.extend(&point[33..65]);
        // {"fmt": "none", "attStmt": {}, "authData": data}
        let mut attestation = vec![0xa3, 0x63];
        attestation.extend(b"fmt\x64none\x67attStmt\xa0\x68authData\x58");
        attestation.push(u8::try_from(data.len()).unwrap());
        attestation.extend(&data);
        let answer = json!({
            "id": b64(&device.id), "rawId": b64(&device.id), "type": "public-key",
            "response": {
                "clientDataJSON": b64(client_data("webauthn.create", options, origin)),
                "attestationObject": b64(attestation),
                "transports": ["internal"],
            },
            "clientExtensionResults": {},
        });
        (device, answer)
    }

    /// `navigator.credentials.get`; `verified` is whether the device checked its user.
    pub fn get(&mut self, options: &Value, origin: &str, verified: bool) -> Value {
        self.counter += 1;
        let host = options["publicKey"]["rpId"].as_str().unwrap();
        let checked = if verified { USER_VERIFIED } else { 0 };
        let data = device_data(host, USER_PRESENT | checked, self.counter);
        let client = client_data("webauthn.get", options, origin);
        let mut signed = data.clone();
        signed.extend(Sha256::digest(&client));
        let signature = self.key.sign(&SystemRandom::new(), &signed).unwrap();
        json!({
            "id": b64(&self.id), "rawId": b64(&self.id), "type": "public-key",
            "response": {
                "clientDataJSON": b64(client), "authenticatorData": b64(data),
                "signature": b64(signature), "userHandle": b64(&self.user),
            },
            "clientExtensionResults": {},
        })
    }
}
