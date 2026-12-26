//! nginx ends TLS and passes each request to Apache over loopback HTTP, with `X-Forwarded-Proto`
//! set by nginx itself. Without this module `%{HTTPS}` in a site's `.htaccess` is always `off`, so
//! the usual "send visitors to HTTPS" rule redirects an HTTPS visitor to the same page for ever,
//! and Apache's own redirects (a folder without its slash) point to `http://`.
//!
//! The module answers three questions Apache asks its modules: is this connection TLS, what is
//! the scheme, and what is the scheme's port. The layouts are those of Apache 2.4 (module magic
//! 20120211), which every 2.4 release keeps; Apache refuses the module when its own differ.
//!
//! It also gives a request the file rights of the site's account before Apache looks for its file.
//! mpm-itk becomes the account only after that walk, which reads each `.htaccess` on the way and
//! would read it with a right to every file.

mod account;

use std::ffi::{CStr, OsStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const DECLINED: c_int = -1;
/// `APR_HOOK_FIRST`: before `mod_setenvif` and `mod_rewrite` look at the request.
const FIRST: c_int = 0;
/// `AP_EXPR_FLAG_DONT_VARY`: reading the header adds no `Vary` to the answer.
const DONT_VARY: c_uint = 2;

type Pool = c_void;
type Request = c_void;
type Connection = c_void;
type Names = *const *const c_char;

/// `ap_expr_info_t`
#[repr(C)]
struct Expression {
    root: *mut c_void,
    filename: *const c_char,
    line: c_uint,
    flags: c_uint,
    module_index: c_int,
}

/// `module`
#[repr(C)]
pub struct Module {
    version: c_int,
    minor_version: c_int,
    module_index: c_int,
    name: *const c_char,
    handle: *mut c_void,
    next: *mut Module,
    magic: c_ulong,
    rewrite_args: *const c_void,
    create_dir_config: *const c_void,
    merge_dir_config: *const c_void,
    create_server_config: *const c_void,
    merge_server_config: *const c_void,
    commands: *const c_void,
    register_hooks: Option<unsafe extern "C" fn(*mut Pool)>,
    flags: c_int,
}

unsafe extern "C" {
    fn ap_hook_post_read_request(
        f: unsafe extern "C" fn(*mut Request) -> c_int,
        before: Names,
        after: Names,
        order: c_int,
    );
    fn ap_hook_map_to_storage(
        f: unsafe extern "C" fn(*mut Request) -> c_int,
        before: Names,
        after: Names,
        order: c_int,
    );
    fn ap_document_root(request: *mut Request) -> *const c_char;
    fn apr_dynamic_fn_register(
        name: *const c_char,
        f: unsafe extern "C" fn(*mut Connection) -> c_int,
    );
    fn ap_hook_http_scheme(
        f: unsafe extern "C" fn(*const Request) -> *const c_char,
        before: Names,
        after: Names,
        order: c_int,
    );
    fn ap_hook_default_port(
        f: unsafe extern "C" fn(*const Request) -> u16,
        before: Names,
        after: Names,
        order: c_int,
    );
    fn ap_expr_parse(
        pool: *mut Pool,
        temporary: *mut Pool,
        info: *mut Expression,
        text: *const c_char,
        lookup: unsafe extern "C" fn(*mut c_void) -> c_int,
    ) -> *const c_char;
    fn ap_expr_lookup_default(parameters: *mut c_void) -> c_int;
    fn ap_expr_exec(
        request: *mut Request,
        expression: *const Expression,
        error: *mut *const c_char,
    ) -> c_int;
}

/// Apache links its modules into a list and numbers them here while it reads its configuration.
#[unsafe(no_mangle)]
pub static mut xpanel_https_module: Module = Module {
    version: 20_120_211,
    minor_version: 0,
    module_index: -1,
    name: c"mod_xpanel_https".as_ptr(),
    handle: null_mut(),
    next: null_mut(),
    magic: 0x4150_3234,
    rewrite_args: null(),
    create_dir_config: null(),
    merge_dir_config: null(),
    create_server_config: null(),
    merge_server_config: null(),
    commands: null(),
    register_hooks: Some(register_hooks),
    flags: 0,
};

/// The parsed question; its nodes live in the configuration pool, which outlives every request.
struct Question(Expression);
// SAFETY: written once while Apache starts, only read afterwards.
unsafe impl Send for Question {}
unsafe impl Sync for Question {}

static QUESTION: OnceLock<Question> = OnceLock::new();
/// The request in hand came over HTTPS. A process of the prefork and itk MPMs, the only ones
/// xPanel runs, serves one request at a time.
static HTTPS: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn register_hooks(pool: *mut Pool) {
    // SAFETY: as below.
    unsafe { ap_hook_map_to_storage(take_account_rights, null(), null(), FIRST) };
    let mut expression = Expression {
        root: null_mut(),
        filename: c"mod_xpanel_https".as_ptr(),
        line: 0,
        flags: DONT_VARY,
        module_index: -1,
    };
    // SAFETY: Apache calls this once per load with its configuration pool; the callbacks have
    // the signatures its hooks declare and live as long as the module.
    unsafe {
        let refused = ap_expr_parse(
            pool,
            pool,
            &raw mut expression,
            c"%{HTTP:X-Forwarded-Proto} == 'https'".as_ptr(),
            ap_expr_lookup_default,
        );
        if !refused.is_null() || QUESTION.set(Question(expression)).is_err() {
            eprintln!("mod_xpanel_https: Apache refused the question; HTTPS stays unknown to it");
            return;
        }
        ap_hook_post_read_request(note_request, null(), null(), FIRST);
        // Every 2.4 release asks this function; the hook of the same purpose came with 2.4.51.
        apr_dynamic_fn_register(c"ssl_is_https".as_ptr(), connection_is_tls);
        ap_hook_http_scheme(scheme, null(), null(), FIRST);
        ap_hook_default_port(port, null(), null(), FIRST);
    }
}

unsafe extern "C" fn note_request(request: *mut Request) -> c_int {
    let mut error = null();
    let https = QUESTION.get().is_some_and(|q| {
        // SAFETY: `request` is the live request Apache passes, and the expression is parsed.
        unsafe { ap_expr_exec(request, &raw const q.0, &raw mut error) == 1 }
    });
    HTTPS.store(https, Ordering::Relaxed);
    DECLINED
}

/// Takes the right to read every file, which mpm-itk leaves its processes, from this one.
fn give_up_reading_every_file() {
    const VERSION_3: u32 = 0x2008_0522;
    const CAP_DAC_READ_SEARCH: u32 = 1 << 2;
    let mut head = [VERSION_3, 0];
    // Effective, permitted and inheritable rights, the low half of each first.
    let mut rights = [0u32; 6];
    // SAFETY: both arrays have the layout and the length version 3 of the call asks for.
    unsafe {
        if libc::syscall(libc::SYS_capget, head.as_mut_ptr(), rights.as_mut_ptr()) == 0 {
            rights[0] &= !CAP_DAC_READ_SEARCH;
            rights[1] &= !CAP_DAC_READ_SEARCH;
            libc::syscall(libc::SYS_capset, head.as_mut_ptr(), rights.as_ptr());
        }
    }
}

/// The process serves one connection and then ends. It keeps these rights until mpm-itk makes it the
/// account; the next request of the connection takes those of its own site. Once it is an account
/// the calls change nothing, and mpm-itk ends the connection at a request for another one.
unsafe extern "C" fn take_account_rights(request: *mut Request) -> c_int {
    give_up_reading_every_file();
    // SAFETY: Apache passes the live request; its document root is a string of the configuration.
    let root = unsafe { ap_document_root(request) };
    if root.is_null() {
        return DECLINED;
    }
    // SAFETY: not null, and it ends in a zero byte.
    let root = unsafe { CStr::from_ptr(root) };
    if let Some(uid) = account::owner(Path::new(OsStr::from_bytes(root.to_bytes()))) {
        // SAFETY: the process has one thread, so nothing else uses the static entry.
        unsafe {
            let user = libc::getpwuid(uid);
            if !user.is_null() {
                libc::setfsgid((*user).pw_gid);
            }
            libc::setfsuid(uid);
        }
    }
    DECLINED
}

unsafe extern "C" fn connection_is_tls(_: *mut Connection) -> c_int {
    c_int::from(HTTPS.load(Ordering::Relaxed))
}

unsafe extern "C" fn scheme(_: *const Request) -> *const c_char {
    if HTTPS.load(Ordering::Relaxed) {
        c"https".as_ptr()
    } else {
        null()
    }
}

unsafe extern "C" fn port(_: *const Request) -> u16 {
    if HTTPS.load(Ordering::Relaxed) {
        443
    } else {
        0
    }
}
