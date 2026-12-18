//! A small MongoDB client: OP_MSG over loopback TCP or a Unix socket, the BSON types command replies carry, and
//! SCRAM-SHA-256 (RFC 5802, RFC 7677). mongosh starts a Node process per command and reads a
//! password only from argv or a prompt, so the agent speaks the wire protocol itself.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};

const OP_MSG: i32 = 2013;
const HEADER: usize = 21;
const MAX_MESSAGE: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 32;
/// MongoDB's default is 15000; a larger count from the server would only burn the agent's CPU.
const MAX_ROUNDS: u32 = 1_000_000;

#[derive(Clone, Debug, PartialEq)]
pub enum Bson {
    Double(f64),
    Str(String),
    Doc(Doc),
    Array(Vec<Bson>),
    Binary(Vec<u8>),
    ObjectId([u8; 12]),
    Bool(bool),
    DateTime(i64),
    Null,
    Int32(i32),
    Timestamp(u64),
    Int64(i64),
}

/// A document keeps its key order: a command's first key names it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Doc(pub Vec<(String, Bson)>);

impl From<&str> for Bson {
    fn from(v: &str) -> Self {
        Bson::Str(v.to_owned())
    }
}
impl From<String> for Bson {
    fn from(v: String) -> Self {
        Bson::Str(v)
    }
}
impl From<i32> for Bson {
    fn from(v: i32) -> Self {
        Bson::Int32(v)
    }
}
impl From<bool> for Bson {
    fn from(v: bool) -> Self {
        Bson::Bool(v)
    }
}
impl From<Doc> for Bson {
    fn from(v: Doc) -> Self {
        Bson::Doc(v)
    }
}
impl From<Vec<Bson>> for Bson {
    fn from(v: Vec<Bson>) -> Self {
        Bson::Array(v)
    }
}

impl Bson {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Bson::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Bson::Double(n) => Some(*n),
            Bson::Int32(n) => Some(f64::from(*n)),
            Bson::Int64(n) => Some(*n as f64),
            _ => None,
        }
    }
    pub fn as_doc(&self) -> Option<&Doc> {
        match self {
            Bson::Doc(d) => Some(d),
            _ => None,
        }
    }
    pub fn as_array(&self) -> &[Bson] {
        match self {
            Bson::Array(a) => a,
            _ => &[],
        }
    }
}

impl Doc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: &str, value: impl Into<Bson>) -> Self {
        self.0.push((key.to_owned(), value.into()));
        self
    }

    pub fn get(&self, key: &str) -> Option<&Bson> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Bson::as_str)
    }

    pub fn num(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Bson::as_f64)
    }

    pub fn array(&self, key: &str) -> &[Bson] {
        self.get(key).map_or(&[], Bson::as_array)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![0; 4];
        for (key, value) in &self.0 {
            encode_value(&mut out, key, value);
        }
        out.push(0);
        let len = out.len() as i32;
        out[..4].copy_from_slice(&len.to_le_bytes());
        out
    }

    /// The document at the start of `bytes`; `None` for anything malformed.
    pub fn decode(bytes: &[u8]) -> Option<Doc> {
        decode_doc(bytes, 0)
    }
}

fn encode_value(out: &mut Vec<u8>, key: &str, value: &Bson) {
    let tag = match value {
        Bson::Double(_) => 0x01,
        Bson::Str(_) => 0x02,
        Bson::Doc(_) => 0x03,
        Bson::Array(_) => 0x04,
        Bson::Binary(_) => 0x05,
        Bson::ObjectId(_) => 0x07,
        Bson::Bool(_) => 0x08,
        Bson::DateTime(_) => 0x09,
        Bson::Null => 0x0a,
        Bson::Int32(_) => 0x10,
        Bson::Timestamp(_) => 0x11,
        Bson::Int64(_) => 0x12,
    };
    out.push(tag);
    out.extend_from_slice(key.as_bytes());
    out.push(0);
    match value {
        Bson::Double(n) => out.extend_from_slice(&n.to_le_bytes()),
        Bson::Str(s) => {
            out.extend_from_slice(&(s.len() as i32 + 1).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
            out.push(0);
        }
        Bson::Doc(d) => out.extend_from_slice(&d.encode()),
        Bson::Array(items) => {
            let doc = Doc(items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v.clone()))
                .collect());
            out.extend_from_slice(&doc.encode());
        }
        Bson::Binary(b) => {
            out.extend_from_slice(&(b.len() as i32).to_le_bytes());
            out.push(0);
            out.extend_from_slice(b);
        }
        Bson::ObjectId(id) => out.extend_from_slice(id),
        Bson::Bool(b) => out.push(u8::from(*b)),
        Bson::DateTime(n) | Bson::Int64(n) => out.extend_from_slice(&n.to_le_bytes()),
        Bson::Null => {}
        Bson::Int32(n) => out.extend_from_slice(&n.to_le_bytes()),
        Bson::Timestamp(n) => out.extend_from_slice(&n.to_le_bytes()),
    }
}

fn take<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

fn length(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(i32::from_le_bytes(take(bytes, at)?)).ok()
}

fn decode_doc(bytes: &[u8], depth: usize) -> Option<Doc> {
    let size = length(bytes, 0)?;
    if depth > MAX_DEPTH || size < 5 || size > bytes.len() || bytes[size - 1] != 0 {
        return None;
    }
    let body = &bytes[..size - 1];
    let mut doc = Doc::new();
    let mut at = 4;
    while at < body.len() {
        let tag = body[at];
        let stop = at + 1 + body[at + 1..].iter().position(|b| *b == 0)?;
        let key = std::str::from_utf8(&body[at + 1..stop]).ok()?.to_owned();
        at = stop + 1;
        let (value, used) = match tag {
            0x01 => (Bson::Double(f64::from_le_bytes(take(body, at)?)), 8),
            0x02 => {
                let n = length(body, at)?;
                let text = body.get(at + 4..(at + 4).checked_add(n)?.checked_sub(1)?)?;
                (Bson::Str(std::str::from_utf8(text).ok()?.to_owned()), 4 + n)
            }
            0x03 | 0x04 => {
                let n = length(body, at)?;
                let inner = decode_doc(body.get(at..at.checked_add(n)?)?, depth + 1)?;
                let value = if tag == 0x03 {
                    Bson::Doc(inner)
                } else {
                    Bson::Array(inner.0.into_iter().map(|(_, v)| v).collect())
                };
                (value, n)
            }
            0x05 => {
                let n = length(body, at)?;
                let data = body.get(at + 5..(at + 5).checked_add(n)?)?;
                (Bson::Binary(data.to_vec()), 5 + n)
            }
            0x07 => (Bson::ObjectId(take(body, at)?), 12),
            0x08 => (Bson::Bool(*body.get(at)? == 1), 1),
            0x09 => (Bson::DateTime(i64::from_le_bytes(take(body, at)?)), 8),
            0x0a => (Bson::Null, 0),
            0x10 => (Bson::Int32(i32::from_le_bytes(take(body, at)?)), 4),
            0x11 => (Bson::Timestamp(u64::from_le_bytes(take(body, at)?)), 8),
            0x12 => (Bson::Int64(i64::from_le_bytes(take(body, at)?)), 8),
            _ => return None,
        };
        doc.0.push((key, value));
        at += used;
    }
    (at == body.len()).then_some(doc)
}

/// One OP_MSG: the header, flag bits 0 and one body section (kind 0).
pub fn encode_message(request_id: i32, doc: &Doc) -> Vec<u8> {
    let body = doc.encode();
    let mut out = Vec::with_capacity(HEADER + body.len());
    out.extend_from_slice(&((HEADER + body.len()) as i32).to_le_bytes());
    out.extend_from_slice(&request_id.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&OP_MSG.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&body);
    out
}

// ---- SCRAM-SHA-256 -------------------------------------------------------------------------

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("hmac accepts any key");
    m.update(data);
    m.finalize().into_bytes().into()
}

/// PBKDF2-HMAC-SHA-256 with one 32-byte block.
fn salted_password(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut block = salt.to_vec();
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac(password, &block);
    let mut out = u;
    for _ in 1..rounds {
        u = hmac(password, &u);
        out.iter_mut().zip(u).for_each(|(o, b)| *o ^= b);
    }
    out
}

/// The client side of one SCRAM-SHA-256 exchange. MongoDB passes the password through SASLprep;
/// only generated and validated printable-ASCII passwords reach here, which SASLprep keeps as is.
pub struct Scram {
    nonce: String,
    bare: String,
    password: String,
}

impl Scram {
    pub fn new(user: &str, password: &str, nonce: &str) -> Self {
        let name = user.replace('=', "=3D").replace(',', "=2C");
        Self {
            nonce: nonce.to_owned(),
            bare: format!("n={name},r={nonce}"),
            password: password.to_owned(),
        }
    }

    pub fn first(&self) -> String {
        format!("n,,{}", self.bare)
    }

    /// The client-final message and the server signature it must answer with; `None` for a
    /// challenge that does not extend this nonce or is not a SCRAM challenge.
    pub fn respond(&self, server_first: &str) -> Option<(String, [u8; 32])> {
        let field = |name: char| {
            server_first
                .split(',')
                .find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
        };
        let nonce =
            field('r').filter(|r| r.starts_with(&self.nonce) && r.len() > self.nonce.len())?;
        let salt = STANDARD
            .decode(field('s')?)
            .ok()
            .filter(|s| !s.is_empty())?;
        let rounds: u32 = field('i')?
            .parse()
            .ok()
            .filter(|i| (4096..=MAX_ROUNDS).contains(i))?;
        let salted = salted_password(self.password.as_bytes(), &salt, rounds);
        let client_key = hmac(&salted, b"Client Key");
        let without = format!("c=biws,r={nonce}");
        let message = format!("{},{server_first},{without}", self.bare);
        let signature = hmac(&Sha256::digest(client_key), message.as_bytes());
        let proof: Vec<u8> = client_key
            .iter()
            .zip(signature)
            .map(|(k, s)| k ^ s)
            .collect();
        let server = hmac(&hmac(&salted, b"Server Key"), message.as_bytes());
        Some((format!("{without},p={}", STANDARD.encode(proof)), server))
    }
}

/// The server-final message carries the expected `v=` signature.
pub fn server_proves(server_final: &str, expected: &[u8; 32]) -> bool {
    server_final
        .split(',')
        .find_map(|p| p.strip_prefix("v="))
        .and_then(|v| STANDARD.decode(v).ok())
        .is_some_and(|v| crate::crypto_util::constant_time_eq(&v, expected))
}

// ---- connection ----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MongoError {
    /// Nothing answered on the port, or the reply was not MongoDB's.
    Unreachable,
    /// The server answered `ok: 0`; 13 is Unauthorized, 18 AuthenticationFailed.
    Refused { code: i32, code_name: String },
}

impl MongoError {
    pub fn code(&self) -> Option<i32> {
        match self {
            MongoError::Refused { code, .. } => Some(*code),
            MongoError::Unreachable => None,
        }
    }
}

pub struct Credential<'a> {
    pub user: &'a str,
    pub password: &'a str,
    /// The database the user is defined in.
    pub source: &'a str,
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub struct Client {
    stream: Box<dyn Stream>,
    next: i32,
}

impl Client {
    /// Connects to `127.0.0.1:port` and signs in with SCRAM-SHA-256 when a credential is given.
    pub async fn connect(
        port: u16,
        credential: Option<&Credential<'_>>,
        nonce: &str,
    ) -> Result<Client, MongoError> {
        let stream = tokio::time::timeout(
            Duration::from_secs(3),
            TcpStream::connect(("127.0.0.1", port)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or(MongoError::Unreachable)?;
        Self::over(Box::new(stream), credential, nonce).await
    }

    /// Connects to the Unix socket at `path`, as `connect` does over TCP.
    pub async fn connect_socket(
        path: &str,
        credential: Option<&Credential<'_>>,
        nonce: &str,
    ) -> Result<Client, MongoError> {
        let stream = tokio::time::timeout(Duration::from_secs(3), UnixStream::connect(path))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(MongoError::Unreachable)?;
        Self::over(Box::new(stream), credential, nonce).await
    }

    async fn over(
        stream: Box<dyn Stream>,
        credential: Option<&Credential<'_>>,
        nonce: &str,
    ) -> Result<Client, MongoError> {
        let mut client = Client { stream, next: 0 };
        if let Some(c) = credential {
            client.sign_in(c, nonce).await?;
        }
        Ok(client)
    }

    async fn sign_in(&mut self, c: &Credential<'_>, nonce: &str) -> Result<(), MongoError> {
        let scram = Scram::new(c.user, c.password, nonce);
        let first = self
            .command(
                c.source,
                Doc::new()
                    .with("saslStart", 1)
                    .with("mechanism", "SCRAM-SHA-256")
                    .with("payload", Bson::Binary(scram.first().into_bytes()))
                    .with("autoAuthorize", 1)
                    .with("options", Doc::new().with("skipEmptyExchange", true)),
            )
            .await?;
        let payload = |d: &Doc| match d.get("payload") {
            Some(Bson::Binary(b)) => String::from_utf8(b.clone()).ok(),
            _ => None,
        };
        let refused = || MongoError::Refused {
            code: 18,
            code_name: "AuthenticationFailed".to_owned(),
        };
        let conversation = first
            .get("conversationId")
            .cloned()
            .ok_or(MongoError::Unreachable)?;
        let (answer, server) = payload(&first)
            .and_then(|p| scram.respond(&p))
            .ok_or_else(refused)?;
        let last = self
            .command(
                c.source,
                Doc::new()
                    .with("saslContinue", 1)
                    .with("conversationId", conversation.clone())
                    .with("payload", Bson::Binary(answer.into_bytes())),
            )
            .await?;
        if !payload(&last).is_some_and(|p| server_proves(&p, &server)) {
            return Err(refused());
        }
        if last.get("done") != Some(&Bson::Bool(true)) {
            self.command(
                c.source,
                Doc::new()
                    .with("saslContinue", 1)
                    .with("conversationId", conversation)
                    .with("payload", Bson::Binary(Vec::new())),
            )
            .await?;
        }
        Ok(())
    }

    /// One command against `db`; a reply with `ok: 0` is `Refused`.
    pub async fn command(&mut self, db: &str, command: Doc) -> Result<Doc, MongoError> {
        self.next = self.next.wrapping_add(1);
        let id = self.next;
        let message = encode_message(id, &command.with("$db", db));
        let exchange = async {
            self.stream.write_all(&message).await.ok()?;
            let mut head = [0u8; 16];
            self.stream.read_exact(&mut head).await.ok()?;
            let size = length(&head, 0)?;
            let reply_to = i32::from_le_bytes(take(&head, 8)?);
            let op = i32::from_le_bytes(take(&head, 12)?);
            if !(HEADER + 5..=MAX_MESSAGE).contains(&size) || op != OP_MSG || reply_to != id {
                return None;
            }
            let mut rest = vec![0u8; size - 16];
            self.stream.read_exact(&mut rest).await.ok()?;
            // Flag bits without checksum or more-to-come, then one body section.
            (rest[..4] == [0, 0, 0, 0] && rest[4] == 0).then_some(())?;
            Doc::decode(&rest[5..])
        };
        let reply = tokio::time::timeout(Duration::from_secs(10), exchange)
            .await
            .ok()
            .flatten()
            .ok_or(MongoError::Unreachable)?;
        if reply.num("ok") == Some(1.0) {
            Ok(reply)
        } else {
            Err(MongoError::Refused {
                code: reply.num("code").map_or(0, |c| c as i32),
                code_name: reply.str("codeName").unwrap_or_default().to_owned(),
            })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn bson_keeps_every_type_the_commands_use() {
        let doc = Doc::new()
            .with("text", "سلام")
            .with("int", 5)
            .with("big", Bson::Int64(1 << 40))
            .with("ok", Bson::Double(1.5))
            .with("yes", true)
            .with("none", Bson::Null)
            .with("list", vec![Bson::from("a"), Bson::from(2)])
            .with("nested", Doc::new().with("a", Doc::new().with("b", "c")))
            .with("bin", Bson::Binary(vec![1, 2, 3]))
            .with("oid", Bson::ObjectId([0xab; 12]))
            .with("at", Bson::DateTime(1_781_571_723_000))
            .with("ts", Bson::Timestamp(7));
        assert_eq!(Doc::decode(&doc.encode()), Some(doc));
        // The exact bytes of `{ ping: 1 }`.
        assert_eq!(
            Doc::new().with("ping", 1).encode(),
            [15, 0, 0, 0, 0x10, b'p', b'i', b'n', b'g', 0, 1, 0, 0, 0, 0]
        );
    }

    #[test]
    fn malformed_bson_is_refused_not_trusted() {
        let good = Doc::new().with("a", "b").encode();
        for cut in 0..good.len() {
            assert_eq!(Doc::decode(&good[..cut]), None, "cut at {cut}");
        }
        let mut long = good.clone();
        long[7] = 0x7f; // a string length past the document
        assert_eq!(Doc::decode(&long), None);
        let mut unknown = good;
        unknown[4] = 0x13; // decimal128 is not read
        assert_eq!(Doc::decode(&unknown), None);
    }

    #[test]
    fn scram_matches_the_rfc_7677_vector() {
        let scram = Scram::new("user", "pencil", "rOprNGfwEbeRWgbNEkqO");
        assert_eq!(scram.first(), "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
        let (last, server) = scram
            .respond("r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096")
            .unwrap();
        assert_eq!(
            last,
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        assert!(server_proves(
            "v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=",
            &server
        ));
        assert!(!server_proves("v=AAAA", &server));
        // A server nonce that does not extend the client's, or too few rounds, is refused.
        assert!(
            Scram::new("user", "pencil", "abc")
                .respond("r=xyz,s=AAAA,i=4096")
                .is_none()
        );
        assert!(
            Scram::new("user", "pencil", "abc")
                .respond("r=abcd,s=AAAA,i=1")
                .is_none()
        );
        assert_eq!(Scram::new("a=b,c", "p", "n").first(), "n,,n=a=3Db=2Cc,r=n");
    }

    /// Reads one OP_MSG from the socket: `(requestId, raw bytes, body)`.
    pub(crate) async fn read_message(
        s: &mut (impl AsyncReadExt + Unpin),
    ) -> Option<(i32, Vec<u8>, Doc)> {
        let mut head = [0u8; 4];
        s.read_exact(&mut head).await.ok()?;
        let size = i32::from_le_bytes(head) as usize;
        let mut rest = vec![0u8; size - 4];
        s.read_exact(&mut rest).await.ok()?;
        let mut raw = head.to_vec();
        raw.extend_from_slice(&rest);
        let id = i32::from_le_bytes(raw[4..8].try_into().unwrap());
        let doc = Doc::decode(&raw[HEADER..])?;
        Some((id, raw, doc))
    }

    pub(crate) async fn reply(s: &mut (impl AsyncWriteExt + Unpin), to: i32, doc: &Doc) {
        let mut m = encode_message(99, doc);
        m[8..12].copy_from_slice(&to.to_le_bytes());
        s.write_all(&m).await.unwrap();
    }

    pub(crate) type Users =
        std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>;
    pub(crate) type Answer = std::sync::Arc<dyn Fn(&Doc, bool) -> Doc + Send + Sync>;

    /// A mongod that checks real SCRAM-SHA-256 proofs against `users` (name to password) and
    /// answers the rest through `answer`, so the client is tested against the RFC arithmetic.
    /// Every request document is sent on the returned channel.
    pub(crate) async fn fake_mongod(
        users: Users,
        answer: Answer,
    ) -> (u16, tokio::sync::mpsc::UnboundedReceiver<Doc>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            let salt = b"0123456789abcdef";
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    return;
                };
                let (seen, users, answer) = (seen.clone(), users.clone(), answer.clone());
                tokio::spawn(async move {
                    let (mut bare, mut first, mut authed) = (String::new(), String::new(), false);
                    let mut salted = [0u8; 32];
                    while let Some((id, _, doc)) = read_message(&mut s).await {
                        let _ = seen.send(doc.clone());
                        let payload = match doc.get("payload") {
                            Some(Bson::Binary(b)) => String::from_utf8(b.clone()).unwrap(),
                            _ => String::new(),
                        };
                        let out = if doc.get("saslStart").is_some() {
                            bare = payload[3..].to_owned();
                            let user = bare.split(',').next().unwrap()[2..].to_owned();
                            let password = users
                                .lock()
                                .unwrap()
                                .get(&user)
                                .cloned()
                                .unwrap_or_default();
                            salted = salted_password(password.as_bytes(), salt, 4096);
                            let nonce = bare.split("r=").nth(1).unwrap();
                            first = format!("r={nonce}server,s={},i=4096", STANDARD.encode(salt));
                            Doc::new()
                                .with("conversationId", 1)
                                .with("done", false)
                                .with("payload", Bson::Binary(first.clone().into_bytes()))
                                .with("ok", Bson::Double(1.0))
                        } else if doc.get("saslContinue").is_some() && !authed {
                            let (without, proof) = payload.rsplit_once(",p=").unwrap();
                            let message = format!("{bare},{first},{without}");
                            let key = hmac(&salted, b"Client Key");
                            let sig = hmac(&Sha256::digest(key), message.as_bytes());
                            let want: Vec<u8> = key.iter().zip(sig).map(|(k, s)| k ^ s).collect();
                            if STANDARD.decode(proof).unwrap() != want {
                                Doc::new()
                                    .with("ok", Bson::Double(0.0))
                                    .with("code", 18)
                                    .with("codeName", "AuthenticationFailed")
                            } else {
                                authed = true;
                                let v = hmac(&hmac(&salted, b"Server Key"), message.as_bytes());
                                Doc::new()
                                    .with("conversationId", 1)
                                    .with("done", true)
                                    .with(
                                        "payload",
                                        Bson::Binary(
                                            format!("v={}", STANDARD.encode(v)).into_bytes(),
                                        ),
                                    )
                                    .with("ok", Bson::Double(1.0))
                            }
                        } else {
                            answer(&doc, authed)
                        };
                        reply(&mut s, id, &out).await;
                    }
                });
            }
        });
        (port, rx)
    }

    pub(crate) fn refusal(code: i32, name: &str) -> Doc {
        Doc::new()
            .with("ok", Bson::Double(0.0))
            .with("code", code)
            .with("codeName", name)
    }

    fn list(doc: &Doc, authed: bool) -> Doc {
        if doc.get("listDatabases").is_some() && !authed {
            return refusal(13, "Unauthorized");
        }
        Doc::new()
            .with(
                "databases",
                vec![Bson::Doc(
                    Doc::new()
                        .with("name", "shop")
                        .with("sizeOnDisk", Bson::Int64(8192)),
                )],
            )
            .with("ok", Bson::Double(1.0))
    }

    #[tokio::test]
    async fn a_command_is_one_exact_op_msg() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let (id, raw, _) = read_message(&mut s).await.unwrap();
            reply(&mut s, id, &Doc::new().with("ok", Bson::Double(1.0))).await;
            raw
        });
        let mut c = Client::connect(port, None, "n").await.unwrap();
        c.command("admin", Doc::new().with("ping", 1))
            .await
            .unwrap();
        let mut want = vec![
            51, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0xdd, 0x07, 0, 0, 0, 0, 0, 0, 0,
        ];
        want.extend_from_slice(&[30, 0, 0, 0, 0x10]);
        want.extend_from_slice(b"ping\0");
        want.extend_from_slice(&[1, 0, 0, 0, 0x02]);
        want.extend_from_slice(b"$db\0");
        want.extend_from_slice(&[6, 0, 0, 0]);
        want.extend_from_slice(b"admin\0\0");
        assert_eq!(server.await.unwrap(), want);
    }

    #[tokio::test]
    async fn a_unix_socket_carries_the_same_op_msg() {
        let dir = std::env::temp_dir().join(format!("xpanel-mongo-sock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bootstrap.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let (id, _, doc) = read_message(&mut s).await.unwrap();
            reply(&mut s, id, &Doc::new().with("ok", Bson::Double(1.0))).await;
            doc
        });
        let mut c = Client::connect_socket(path.to_str().unwrap(), None, "n")
            .await
            .unwrap();
        c.command("admin", Doc::new().with("ping", 1))
            .await
            .unwrap();
        assert_eq!(
            server.await.unwrap(),
            Doc::new().with("ping", 1).with("$db", "admin")
        );
        assert_eq!(
            Client::connect_socket(dir.join("none.sock").to_str().unwrap(), None, "n")
                .await
                .err(),
            Some(MongoError::Unreachable)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn signs_in_with_scram_and_runs_commands() {
        let users = Users::default();
        users
            .lock()
            .unwrap()
            .insert("xpanel-admin".to_owned(), "right-password".to_owned());
        let (port, _) = fake_mongod(users, std::sync::Arc::new(list)).await;
        let cred = Credential {
            user: "xpanel-admin",
            password: "right-password",
            source: "admin",
        };
        let mut c = Client::connect(port, Some(&cred), "clientnonce")
            .await
            .unwrap();
        let reply = c
            .command("admin", Doc::new().with("listDatabases", 1))
            .await
            .unwrap();
        let first = reply.array("databases")[0].as_doc().unwrap();
        assert_eq!(first.str("name"), Some("shop"));
        assert_eq!(first.num("sizeOnDisk"), Some(8192.0));

        let wrong = Credential {
            password: "wrong",
            ..cred
        };
        let refused = Client::connect(port, Some(&wrong), "n2")
            .await
            .err()
            .unwrap();
        assert_eq!(refused.code(), Some(18));
        let mut anonymous = Client::connect(port, None, "n3").await.unwrap();
        let err = anonymous
            .command("admin", Doc::new().with("listDatabases", 1))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some(13));
        assert_eq!(
            Client::connect(1, None, "n").await.err(),
            Some(MongoError::Unreachable)
        );
    }
}
