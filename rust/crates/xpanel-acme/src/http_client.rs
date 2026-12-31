//! Requests to the authority, through the server's curl: it trusts what the system trusts, and the
//! panel's programs carry no second TLS stack for it.

use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;

use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, Request, Response};
use http_body_util::BodyExt;
use instant_acme::{BodyWrapper, BytesResponse, HttpClient};
use tokio::io::AsyncWriteExt;

const CURL: &str = "/usr/bin/curl";
/// No answer of the authority is near this size.
const ANSWER_LIMIT: &str = "1048576";

pub(crate) struct Curl;

impl HttpClient for Curl {
    fn request(
        &self,
        request: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let Ok(body) = body.collect().await;
            let body = body.to_bytes();
            let answer = call(&parts.method, &parts.uri.to_string(), &body)
                .await
                .map_err(|e| other(e.into()))?;
            let (parts, body) = answer.into_parts();
            Ok(BytesResponse {
                parts,
                body: Box::new(body),
            })
        })
    }
}

fn other(e: Box<dyn std::error::Error + Send + Sync>) -> instant_acme::Error {
    instant_acme::Error::Other(e)
}

/// One request; a POST carries `body` as a signed ACME message.
pub(crate) async fn call(
    method: &Method,
    url: &str,
    body: &[u8],
) -> Result<Response<Bytes>, String> {
    let mut curl = tokio::process::Command::new(CURL);
    curl.args(["-q", "-sS", "--http1.1", "--proto", "=https"])
        .args(["--connect-timeout", "10", "--max-time", "60"])
        .args(["--max-filesize", ANSWER_LIMIT])
        .args(["-A", "xPanel"]);
    match *method {
        Method::HEAD => curl.arg("--head"),
        Method::POST => curl
            .args(["-H", "Content-Type: application/jose+json"])
            .args(["-i", "--data-binary", "@-"]),
        _ => curl.arg("-i"),
    };
    let mut child = curl
        .args(["--", url])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("curl could not start: {e}"))?;
    if let Some(mut input) = child.stdin.take() {
        // One that ended early says why itself.
        let _ = input.write_all(body).await;
    }
    let done = child
        .wait_with_output()
        .await
        .map_err(|e| format!("curl: {e}"))?;
    if !done.status.success() {
        return Err(format!(
            "the certificate authority could not be reached: {}",
            String::from_utf8_lossy(&done.stderr).trim()
        ));
    }
    parse(&done.stdout).ok_or_else(|| "the certificate authority sent no HTTP answer".to_owned())
}

/// The last answer in what `curl -i` printed: those with a status of 1xx come before it.
fn parse(mut raw: &[u8]) -> Option<Response<Bytes>> {
    loop {
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = std::str::from_utf8(&raw[..end]).ok()?;
        raw = &raw[end + 4..];
        let mut lines = head.split("\r\n");
        let status: u16 = lines.next()?.split(' ').nth(1)?.parse().ok()?;
        if status < 200 {
            continue;
        }
        let mut answer = Response::builder().status(status);
        for (name, value) in lines.filter_map(|line| line.split_once(':')) {
            let name = HeaderName::from_bytes(name.as_bytes()).ok()?;
            answer = answer.header(name, HeaderValue::from_str(value.trim()).ok()?);
        }
        return answer.body(Bytes::copy_from_slice(raw)).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_after_an_interim_one_is_read_with_its_headers_and_body() {
        let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Created\r\nReplay-Nonce: n-1\r\n\
            Location: https://ca.test/acct/1\r\n\r\n{\"a\":\"b\r\n\r\nc\"}";
        let answer = parse(raw).unwrap();
        assert_eq!(answer.status(), 201);
        assert_eq!(answer.headers()["replay-nonce"], "n-1");
        assert_eq!(answer.headers()["location"], "https://ca.test/acct/1");
        assert_eq!(&answer.body()[..], b"{\"a\":\"b\r\n\r\nc\"}");
        assert!(parse(b"HTTP/1.1 200 OK\r\nServer: x\r\n").is_none());
        assert!(parse(b"").is_none());
    }
}
