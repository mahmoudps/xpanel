use std::ffi::CStr;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use xpanel_cli::{
    CliIo, EXIT_USAGE, resolve_command, run_cli_api, send_unix_http_request, socket_path_for,
};

struct StdCliIo;

impl CliIo for StdCliIo {
    fn write_stdout(&mut self, bytes: &[u8]) {
        let mut out = io::stdout().lock();
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }

    fn write_stderr(&mut self, text: &str) {
        let mut err = io::stderr().lock();
        let _ = err.write_all(text.as_bytes());
        let _ = err.flush();
    }

    fn read_stdin(&mut self) -> io::Result<String> {
        let mut buf = String::new();
        io::stdin().lock().read_to_string(&mut buf)?;
        Ok(buf)
    }

    fn default_account(&self) -> Option<String> {
        current_os_username()
    }

    fn stderr_is_terminal(&self) -> bool {
        io::stderr().is_terminal()
    }
}

fn current_os_username() -> Option<String> {
    // SAFETY: geteuid has no preconditions and always succeeds on Linux.
    let uid = unsafe { libc::geteuid() };
    let mut size = 4096usize;
    while size <= 65536 {
        let mut buf = vec![0u8; size];
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: pwd is valid uninitialized storage, buf is a mutable buffer of `size` bytes,
        // and result receives a pointer into pwd or null.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 {
            if result.is_null() {
                break;
            }
            // SAFETY: getpwuid_r succeeded with non-null result; pw_name is NUL-terminated in buf.
            let c_name = unsafe { CStr::from_ptr((*result).pw_name) };
            if let Ok(name) = c_name.to_str()
                && !name.is_empty()
            {
                return Some(name.to_string());
            }
            break;
        }
        if rc == libc::ERANGE {
            size *= 2;
            continue;
        }
        break;
    }
    std::env::var("USER").ok().filter(|s| !s.is_empty())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut all_args = std::env::args();
    let arg0 = all_args.next();
    let rest: Vec<String> = all_args.collect();
    let env_command = std::env::var("XPANEL_CLI_COMMAND").ok();

    let (command, args) = match resolve_command(arg0.as_deref(), &rest, env_command.as_deref()) {
        Ok(resolved) => resolved,
        Err(err) => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "{}", err.message);
            return ExitCode::from(EXIT_USAGE as u8);
        }
    };

    let socket_dir = std::env::var("XPANEL_CLI_SOCKET_DIR").ok();
    let socket_path = socket_path_for(command, socket_dir.as_deref());
    let mut cli_io = StdCliIo;

    let code = run_cli_api(command, args, &mut cli_io, |call| {
        let path = socket_path.clone();
        async move { send_unix_http_request(&path, &call).await }
    })
    .await;

    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
