use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.len() < 4 {
        return ExitCode::from(2);
    }
    let Some(cols) = args[1]
        .to_str()
        .and_then(xpanel_terminal_pty::parse_dimension)
    else {
        return ExitCode::from(2);
    };
    let Some(rows) = args[2]
        .to_str()
        .and_then(xpanel_terminal_pty::parse_dimension)
    else {
        return ExitCode::from(2);
    };
    let shell = args[3].clone();
    if !shell.to_string_lossy().starts_with('/') {
        return ExitCode::from(2);
    }
    let config = xpanel_terminal_pty::PtyBridgeConfig {
        cols,
        rows,
        shell,
        args: args[3..].to_vec(),
    };
    match xpanel_terminal_pty::run_pty_bridge(config) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(
            xpanel_terminal_pty::BridgeError::ProtocolError
            | xpanel_terminal_pty::BridgeError::InvalidArgs,
        ) => ExitCode::from(2),
        Err(xpanel_terminal_pty::BridgeError::SystemError(_)) => ExitCode::from(1),
    }
}
