//! Tells Postfix how to encrypt the way to another mail domain (MTA-STS). `xpanel-sendmail
//! --mail-tls` hands each question to the agent, started by its socket and gone when nobody asks.
//!
//! Postfix holds back every message whose question fails, so there is always an answer: while the
//! agent is away, the policies it kept go on counting, and a domain without one gets its mail as
//! without MTA-STS.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use xpanel_os::mta_sts::{AGENT_SOCKET, KEPT, Kept, QUEUE, asked_domain};

/// The agent answers within 20 seconds, and Postfix waits 100.
const PATIENCE: Duration = Duration::from_secs(30);
const QUESTION_MAX: usize = 1024;
/// Every name of the longest policy fits.
const ANSWER_MAX: usize = 64 * 1024;

/// One text of socketmap_table(5): `<length>:<text>,`.
fn receive(from: &mut impl Read, max: usize) -> io::Result<Option<String>> {
    let wrong = || io::Error::from(io::ErrorKind::InvalidData);
    let mut length = 0;
    let mut digits = 0;
    loop {
        let mut one = [0];
        if from.read(&mut one)? == 0 {
            return if digits == 0 { Ok(None) } else { Err(wrong()) };
        }
        match one[0] {
            digit @ b'0'..=b'9' if digits < 6 => {
                length = length * 10 + usize::from(digit - b'0');
                digits += 1;
            }
            b':' if digits > 0 && length <= max => break,
            _ => return Err(wrong()),
        }
    }
    let mut text = vec![0; length + 1];
    from.read_exact(&mut text)?;
    if text.pop() != Some(b',') {
        return Err(wrong());
    }
    String::from_utf8(text).map(Some).map_err(|_| wrong())
}

fn send(to: &mut impl Write, text: &str) -> io::Result<()> {
    to.write_all(format!("{}:{text},", text.len()).as_bytes())
}

/// Serves one connection. `ask` passes a question on, `kept` gives the policy held for a domain.
fn converse<S: Read + Write>(
    stream: &mut S,
    ask: impl Fn(&str) -> io::Result<String>,
    kept: impl Fn(&str) -> Option<String>,
) -> io::Result<()> {
    while let Some(question) = receive(stream, QUESTION_MAX)? {
        let said = ask(&question).unwrap_or_else(|_| {
            let key = question.split_once(' ').map_or("", |(_, key)| key);
            match asked_domain(key).and_then(|domain| kept(&domain)) {
                Some(policy) => format!("OK {policy}"),
                None => "NOTFOUND ".to_owned(),
            }
        });
        send(stream, &said)?;
    }
    Ok(())
}

fn ask_agent(socket: &Path, question: &str) -> io::Result<String> {
    let mut agent = UnixStream::connect(socket)?;
    agent.set_read_timeout(Some(PATIENCE))?;
    agent.set_write_timeout(Some(PATIENCE))?;
    send(&mut agent, question)?;
    receive(&mut agent, ANSWER_MAX)?
        .filter(|said| said.starts_with("OK ") || said.starts_with("NOTFOUND "))
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn kept_policy(file: &Path, domain: &str, now: i64) -> Option<String> {
    let read = std::fs::read(file).ok()?;
    let mut all: BTreeMap<String, Kept> = serde_json::from_slice(&read).ok()?;
    let kept = all.remove(domain).filter(|k| now < k.ends())?;
    kept.policy.postfix()
}

fn talk(mut stream: UnixStream) -> io::Result<()> {
    let queue = Path::new(QUEUE);
    converse(
        &mut stream,
        |question| ask_agent(&queue.join(AGENT_SOCKET), question),
        |domain| {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            kept_policy(&queue.join(KEPT), domain, now)
        },
    )
}

pub fn serve() -> io::Result<()> {
    crate::footer::serve_socket(talk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    const QUESTIONS: &[u8] = b"15:mta-sts a.test.,14:mta-sts b.test,19:mta-sts [mx.a.test],";

    fn answers(ask: impl Fn(&str) -> io::Result<String>, file: &Path) -> String {
        let (mut ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(QUESTIONS).unwrap();
        theirs.shutdown(std::net::Shutdown::Write).unwrap();
        converse(&mut ours, ask, |domain| kept_policy(file, domain, 1000)).unwrap();
        drop(ours);
        let mut said = String::new();
        theirs.read_to_string(&mut said).unwrap();
        said
    }

    #[test]
    fn postfix_has_an_answer_while_the_agent_is_away() {
        let folder = std::env::temp_dir().join(format!("mail-tls-{}", rand::random::<u64>()));
        std::fs::create_dir(&folder).unwrap();
        let (file, socket) = (folder.join("kept.json"), folder.join("agent.sock"));
        let kept = r#"{"a.test":{"id":"1","fetchedAt":500,"policy":{"mode":"enforce","mx":["mx.a.test"],"maxAge":600}},"b.test":{"id":"1","fetchedAt":300,"policy":{"mode":"enforce","mx":["mx.b.test"],"maxAge":600}}}"#;
        std::fs::write(&file, kept).unwrap();

        // Nobody listens: what is still valid counts, the rest goes as without a policy.
        let held = "OK secure match=mx.a.test servername=hostname";
        let away = format!("{}:{held},9:NOTFOUND ,9:NOTFOUND ,", held.len());
        assert_eq!(answers(|q| ask_agent(&socket, q), &file), away);

        // A socket whose program is gone, and one that says something else.
        let listener = UnixListener::bind(&socket).unwrap();
        let agent = std::thread::spawn(move || {
            for said in ["NOTFOUND ", "OK secure match=new.b.test", "TEMP no"] {
                let (mut stream, _) = listener.accept().unwrap();
                receive(&mut stream, QUESTION_MAX).unwrap().unwrap();
                send(&mut stream, said).unwrap();
            }
        });
        assert_eq!(
            answers(|q| ask_agent(&socket, q), &file),
            "9:NOTFOUND ,26:OK secure match=new.b.test,9:NOTFOUND ,"
        );
        agent.join().unwrap();
        assert_eq!(answers(|q| ask_agent(&socket, q), &file), away);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_text_out_of_bounds_ends_the_connection() {
        for wrong in [&b"9999:"[..], b"1234567:", b":x,", b"3:abcd", b"5"] {
            assert!(receive(&mut &wrong[..], QUESTION_MAX).is_err(), "{wrong:?}");
        }
        assert_eq!(receive(&mut &b""[..], QUESTION_MAX).unwrap(), None);
    }
}
