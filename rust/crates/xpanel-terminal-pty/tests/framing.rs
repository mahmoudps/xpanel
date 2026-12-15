use std::io::{Read, Write};
use std::process::{Command, Stdio};
use xpanel_core::protocol::{
    PTY_HANGUP_GRACE_MS, PTY_MAX_DIMENSION, PTY_MAX_PAYLOAD, PTY_MAX_PENDING, PTY_MIN_DIMENSION,
    PtyFrameType,
};
use xpanel_terminal_pty::{
    BridgeError, FrameCommand, FrameDecodeResult, PtyBridgeConfig, decode_frame, parse_dimension,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum DecodedFrame {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

fn encode_input_frame(payload: &[u8]) -> Result<Vec<u8>, BridgeError> {
    if payload.is_empty() || payload.len() > PTY_MAX_PAYLOAD {
        return Err(BridgeError::ProtocolError);
    }
    let len = u16::try_from(payload.len()).map_err(|_| BridgeError::ProtocolError)?;
    let mut out = Vec::with_capacity(3 + payload.len());
    out.push(PtyFrameType::Input as u8);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn encode_resize_frame(cols: u16, rows: u16) -> Result<Vec<u8>, BridgeError> {
    if !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&cols)
        || !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&rows)
    {
        return Err(BridgeError::ProtocolError);
    }
    let mut out = Vec::with_capacity(7);
    out.push(PtyFrameType::Resize as u8);
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&cols.to_be_bytes());
    out.extend_from_slice(&rows.to_be_bytes());
    Ok(out)
}

/// Decodes as many complete `[type:u8][len:u16 BE][payload]` frames as are present in `buf`,
/// draining consumed bytes and returning `BridgeError::ProtocolError` on any invalid frame.
fn decode_frames_streaming(buf: &mut Vec<u8>) -> Result<Vec<DecodedFrame>, BridgeError> {
    let mut frames = Vec::new();
    while buf.len() >= 3 {
        let frame_type = buf[0];
        let payload_len = u16::from_be_bytes([buf[1], buf[2]]) as usize;
        if payload_len == 0
            || payload_len > PTY_MAX_PAYLOAD
            || frame_type > PtyFrameType::Resize as u8
            || (frame_type == PtyFrameType::Resize as u8 && payload_len != 4)
        {
            return Err(BridgeError::ProtocolError);
        }
        if buf.len() < 3 + payload_len {
            break;
        }
        let payload = &buf[3..3 + payload_len];
        if frame_type == PtyFrameType::Input as u8 {
            frames.push(DecodedFrame::Input(payload.to_vec()));
        } else {
            let cols = u16::from_be_bytes([payload[0], payload[1]]);
            let rows = u16::from_be_bytes([payload[2], payload[3]]);
            if !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&cols)
                || !(PTY_MIN_DIMENSION..=PTY_MAX_DIMENSION).contains(&rows)
            {
                return Err(BridgeError::ProtocolError);
            }
            frames.push(DecodedFrame::Resize { cols, rows });
        }
        buf.drain(..3 + payload_len);
    }
    Ok(frames)
}

#[test]
fn protocol_constants_match_pty_helper_contract() {
    assert_eq!(PtyFrameType::Input as u8, 0);
    assert_eq!(PtyFrameType::Resize as u8, 1);
    assert_eq!(PTY_MAX_PAYLOAD, 4096);
    assert_eq!(PTY_MIN_DIMENSION, 1);
    assert_eq!(PTY_MAX_DIMENSION, 1000);
    assert_eq!(PTY_MAX_PENDING, 64 * 1024);
    assert_eq!(PTY_HANGUP_GRACE_MS, 2000);
}

#[test]
fn binary_frame_encode_decode_roundtrip_and_streaming() {
    let input_min = encode_input_frame(b"a").expect("1-byte input valid");
    let max_payload = vec![b'z'; PTY_MAX_PAYLOAD];
    let input_max = encode_input_frame(&max_payload).expect("4096-byte input valid");
    let resize_min = encode_resize_frame(1, 1).expect("1x1 resize valid");
    let resize_std = encode_resize_frame(120, 40).expect("120x40 resize valid");
    let resize_max = encode_resize_frame(1000, 1000).expect("1000x1000 resize valid");

    let mut wire = Vec::new();
    wire.extend_from_slice(&input_min);
    wire.extend_from_slice(&resize_min);
    wire.extend_from_slice(&input_max);
    wire.extend_from_slice(&resize_std);
    wire.extend_from_slice(&resize_max);

    // Feed chunk-by-chunk across arbitrary boundaries (including splitting the 3-byte header)
    let mut rx_buf = Vec::new();
    let mut decoded = Vec::new();
    for chunk in wire.chunks(5) {
        rx_buf.extend_from_slice(chunk);
        decoded.extend(decode_frames_streaming(&mut rx_buf).expect("valid chunks"));
    }
    assert!(rx_buf.is_empty(), "all bytes must be consumed");
    assert_eq!(
        decoded,
        vec![
            DecodedFrame::Input(b"a".to_vec()),
            DecodedFrame::Resize { cols: 1, rows: 1 },
            DecodedFrame::Input(max_payload),
            DecodedFrame::Resize {
                cols: 120,
                rows: 40
            },
            DecodedFrame::Resize {
                cols: 1000,
                rows: 1000
            },
        ]
    );
}

#[test]
fn binary_frame_rejects_out_of_bounds_and_unknown_types() {
    assert_eq!(encode_input_frame(&[]), Err(BridgeError::ProtocolError));
    assert_eq!(
        encode_input_frame(&vec![b'x'; PTY_MAX_PAYLOAD + 1]),
        Err(BridgeError::ProtocolError)
    );
    assert_eq!(encode_resize_frame(0, 24), Err(BridgeError::ProtocolError));
    assert_eq!(encode_resize_frame(80, 0), Err(BridgeError::ProtocolError));
    assert_eq!(
        encode_resize_frame(1001, 24),
        Err(BridgeError::ProtocolError)
    );
    assert_eq!(
        encode_resize_frame(80, 1001),
        Err(BridgeError::ProtocolError)
    );

    let bad_wire_cases: &[&[u8]] = &[
        // Input with length 0
        &[0x00, 0x00, 0x00],
        // Input with length 4097 (0x1001)
        &[0x00, 0x10, 0x01, 0x41],
        // Unknown frame type 2
        &[0x02, 0x00, 0x01, 0x41],
        // Unknown frame type 255
        &[0xff, 0x00, 0x01, 0x41],
        // Resize with length 3 (!= 4)
        &[0x01, 0x00, 0x03, 0x00, 0x50, 0x00],
        // Resize with length 5 (!= 4)
        &[0x01, 0x00, 0x05, 0x00, 0x50, 0x00, 0x18, 0x00],
        // Resize with cols = 0
        &[0x01, 0x00, 0x04, 0x00, 0x00, 0x00, 0x18],
        // Resize with rows = 0
        &[0x01, 0x00, 0x04, 0x00, 0x50, 0x00, 0x00],
        // Resize with cols = 1001 (0x03e9)
        &[0x01, 0x00, 0x04, 0x03, 0xe9, 0x00, 0x18],
        // Resize with rows = 1001 (0x03e9)
        &[0x01, 0x00, 0x04, 0x00, 0x50, 0x03, 0xe9],
    ];

    for raw in bad_wire_cases {
        let mut buf = raw.to_vec();
        assert_eq!(
            decode_frames_streaming(&mut buf),
            Err(BridgeError::ProtocolError),
            "expected protocol error for frame {raw:02x?}"
        );
        assert_eq!(
            decode_frame(raw),
            FrameDecodeResult::ProtocolError,
            "crate decode_frame must reject invalid frame {raw:02x?}"
        );
    }

    assert_eq!(decode_frame(&[]), FrameDecodeResult::NeedMore);
    assert_eq!(decode_frame(&[0, 0, 2, b'a']), FrameDecodeResult::NeedMore);
    assert_eq!(
        decode_frame(&[0, 0, 2, b'h', b'i']),
        FrameDecodeResult::Frame {
            command: FrameCommand::Input(b"hi"),
            consumed: 5,
        }
    );
    assert_eq!(
        decode_frame(&[1, 0, 4, 0, 80, 0, 24]),
        FrameDecodeResult::Frame {
            command: FrameCommand::Resize { cols: 80, rows: 24 },
            consumed: 7,
        }
    );
}

#[test]
fn parse_dimension_enforces_1_to_1000_bounds() {
    assert_eq!(parse_dimension("1"), Some(1));
    assert_eq!(parse_dimension("24"), Some(24));
    assert_eq!(parse_dimension("80"), Some(80));
    assert_eq!(parse_dimension("1000"), Some(1000));

    for bad in ["0", "1001", "65535", "-1", "", "80 ", " 80", "abc", "80px"] {
        assert_eq!(parse_dimension(bad), None, "expected None for {bad:?}");
    }

    let _cfg = PtyBridgeConfig {
        cols: 80,
        rows: 24,
        shell: "/bin/sh".into(),
        args: vec!["/bin/sh".into()],
    };
}

#[test]
fn binary_invalid_cli_args_exit_with_code_2() {
    let bin = env!("CARGO_BIN_EXE_xpanel-terminal-pty");
    let cases: &[&[&str]] = &[
        &[],
        &["80", "24"],
        &["0", "24", "/bin/sh"],
        &["1001", "24", "/bin/sh"],
        &["80", "0", "/bin/sh"],
        &["80", "1001", "/bin/sh"],
        &["abc", "24", "/bin/sh"],
        &["80", "24", "bin/sh"],
    ];

    for args in cases {
        let output = Command::new(bin)
            .args(*args)
            .stdin(Stdio::null())
            .output()
            .expect("spawn xpanel-terminal-pty");
        assert_eq!(
            output.status.code(),
            Some(2),
            "expected exit code 2 for args {args:?}, got {:?}",
            output.status.code()
        );
    }
}

#[test]
fn binary_invalid_stdin_frames_exit_with_code_2() {
    let bin = env!("CARGO_BIN_EXE_xpanel-terminal-pty");
    let oversized_input = {
        let mut frame = vec![0x00, 0x10, 0x01]; // type=0, len=4097
        frame.extend(std::iter::repeat_n(b'a', PTY_MAX_PAYLOAD + 1));
        frame
    };

    let bad_frames: Vec<(&str, Vec<u8>)> = vec![
        ("zero-len-input", vec![0x00, 0x00, 0x00]),
        ("unknown-type-2", vec![0x02, 0x00, 0x01, b'x']),
        ("bad-resize-len-2", vec![0x01, 0x00, 0x02, 0x00, 0x50]),
        (
            "resize-cols-0",
            vec![0x01, 0x00, 0x04, 0x00, 0x00, 0x00, 0x18],
        ),
        (
            "resize-cols-1001",
            vec![0x01, 0x00, 0x04, 0x03, 0xe9, 0x00, 0x18],
        ),
        (
            "resize-rows-1001",
            vec![0x01, 0x00, 0x04, 0x00, 0x50, 0x03, 0xe9],
        ),
        ("oversized-input-4097", oversized_input),
    ];

    for (label, bytes) in bad_frames {
        let mut child = Command::new(bin)
            .args(["80", "24", "/bin/sh", "-c", "sleep 2"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn xpanel-terminal-pty");
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "invalid frame {label} must exit with code 2, got {:?} (stderr={})",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn binary_valid_input_resize_and_eof_relays_pty_output() {
    let bin = env!("CARGO_BIN_EXE_xpanel-terminal-pty");
    let mut child = Command::new(bin)
        .args([
            "80",
            "24",
            "/bin/sh",
            "-c",
            "read line; printf 'ECHO:%s\\n' \"$line\"; stty size",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn xpanel-terminal-pty");

    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(&encode_resize_frame(120, 40).unwrap())
        .unwrap();
    stdin
        .write_all(&encode_input_frame(b"hello-pty\n").unwrap())
        .unwrap();
    stdin.flush().unwrap();

    // Wait for the shell to finish relaying stdout (closing the PTY slave) before closing stdin.
    let mut stdout_bytes = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout_bytes)
        .unwrap();
    drop(stdin);

    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected clean shell exit 0, got {:?} (stderr={})",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    assert!(
        stdout.contains("ECHO:hello-pty"),
        "expected PTY stdout to relay echoed line, got: {stdout:?}"
    );
    assert!(
        stdout.contains("40 120"),
        "expected TIOCSWINSZ resize to 40 rows x 120 cols, got: {stdout:?}"
    );
}
