//! Phase 4A Node-API (`napi-rs`) bindings exporting the 7 functions matching
//! `apps/agent/src/peer-identity.ts` and `apps/agent/src/peer-identity-source.ts`:
//! `openListener`, `acceptPeer`, `verifyListenerSocket`, `closeListener`,
//! `closeFd`, `getSocketPeerCred`, `getUnixSocketPeer`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::{c_int, c_void};
use std::os::fd::{IntoRawFd, RawFd};
use std::path::PathBuf;
use std::ptr;

use napi::JsValue;
use napi::bindgen_prelude::{
    Env, Error, FromNapiValue, Result as NapiResult, Status, Unknown, ValueType,
};
use napi::sys::{
    Status as SysStatus, napi_call_function, napi_close_handle_scope, napi_create_external,
    napi_create_reference, napi_delete_reference, napi_env, napi_get_global,
    napi_get_reference_value, napi_get_uv_event_loop, napi_get_value_external,
    napi_handle_scope, napi_open_handle_scope, napi_ref, napi_typeof, napi_value,
    napi_valuetype, uv_loop_s,
};
use napi_derive::napi;

use crate::linux::PeerKernelError;
use crate::{ListenerConfig, PeerListener};

fn native_error(code: &str, message: &str) -> Error {
    Error::new(Status::GenericFailure, format!("{code}: {message}"))
}

fn from_kernel_error(err: PeerKernelError) -> Error {
    native_error(err.native_code, err.message)
}

const UV_READABLE: c_int = 1;

#[repr(C)]
struct UvLoop {
    _opaque: [u8; 0],
}

#[repr(C)]
struct UvHandle {
    data: *mut c_void,
}

#[repr(C)]
struct UvPoll {
    data: *mut c_void,
    _opaque: [u8; 4088],
}

type UvPollCb = unsafe extern "C" fn(handle: *mut UvPoll, status: c_int, events: c_int);
type UvCloseCb = unsafe extern "C" fn(handle: *mut UvHandle);

unsafe extern "C" {
    fn uv_poll_init(loop_: *mut UvLoop, handle: *mut UvPoll, fd: c_int) -> c_int;
    fn uv_poll_start(handle: *mut UvPoll, events: c_int, cb: UvPollCb) -> c_int;
    fn uv_poll_stop(handle: *mut UvPoll) -> c_int;
    fn uv_close(handle: *mut UvHandle, close_cb: UvCloseCb);
}

#[napi(object)]
pub struct JsKernelPeerCredentials {
    pub uid: u32,
    pub gid: u32,
    pub pid: i32,
}

#[napi(object)]
pub struct JsAcceptedPeer {
    pub fd: i32,
    pub uid: u32,
    pub gid: u32,
    pub pid: i32,
}

#[napi(object)]
pub struct JsUnixSocketPeerRelation {
    pub socket_inode: u32,
    pub peer_inode: u32,
    pub cookie_lo: u32,
    pub cookie_hi: u32,
}

struct ListenerState {
    env: napi_env,
    listener: RefCell<PeerListener>,
    closed: Cell<bool>,
    cb_ref: Cell<napi_ref>,
    poll: Cell<*mut UvPoll>,
}

thread_local! {
    static ACTIVE_LISTENERS: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

fn register_listener(ptr: *mut ListenerState) {
    ACTIVE_LISTENERS.with(|set| {
        set.borrow_mut().insert(ptr as usize);
    });
}

fn unregister_listener(ptr: *mut ListenerState) {
    ACTIVE_LISTENERS.with(|set| {
        set.borrow_mut().remove(&(ptr as usize));
    });
}

fn is_registered_listener(ptr: *mut ListenerState) -> bool {
    !ptr.is_null() && ACTIVE_LISTENERS.with(|set| set.borrow().contains(&(ptr as usize)))
}

unsafe extern "C" fn on_poll_closed(handle: *mut UvHandle) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle.cast::<UvPoll>()) });
    }
}

unsafe extern "C" fn on_poll_readable(handle: *mut UvPoll, _status: c_int, _events: c_int) {
    if handle.is_null() {
        return;
    }
    let state_ptr = unsafe { (*handle).data }.cast::<ListenerState>();
    if !is_registered_listener(state_ptr) {
        return;
    }
    let (env, cb_ref) = {
        let state = unsafe { &*state_ptr };
        if state.closed.get() || state.env.is_null() || state.cb_ref.get().is_null() {
            return;
        }
        (state.env, state.cb_ref.get())
    };

    let mut scope: napi_handle_scope = ptr::null_mut();
    if unsafe { napi_open_handle_scope(env, &mut scope) } != SysStatus::napi_ok || scope.is_null() {
        return;
    }

    let mut cb: napi_value = ptr::null_mut();
    let mut global: napi_value = ptr::null_mut();
    if unsafe { napi_get_reference_value(env, cb_ref, &mut cb) } == SysStatus::napi_ok
        && unsafe { napi_get_global(env, &mut global) } == SysStatus::napi_ok
        && !cb.is_null()
        && !global.is_null()
    {
        let _ = unsafe {
            napi_call_function(env, global, cb, 0, ptr::null(), ptr::null_mut())
        };
    }

    let _ = unsafe { napi_close_handle_scope(env, scope) };
}

fn close_listener_state(env: napi_env, state: &ListenerState) {
    if state.closed.get() {
        return;
    }
    state.closed.set(true);

    let poll_ptr = state.poll.get();
    if !poll_ptr.is_null() {
        unsafe {
            (*poll_ptr).data = ptr::null_mut();
            uv_poll_stop(poll_ptr);
        }
    }

    state.listener.borrow_mut().close();

    let cb_ref = state.cb_ref.replace(ptr::null_mut());
    if !env.is_null() && !cb_ref.is_null() {
        let _ = unsafe { napi_delete_reference(env, cb_ref) };
    }

    let poll_to_close = state.poll.replace(ptr::null_mut());
    if !poll_to_close.is_null() {
        unsafe {
            uv_close(poll_to_close.cast::<UvHandle>(), on_poll_closed);
        }
    }
}

unsafe extern "C" fn finalize_listener(
    env: napi_env,
    finalize_data: *mut c_void,
    _finalize_hint: *mut c_void,
) {
    let state_ptr = finalize_data.cast::<ListenerState>();
    if state_ptr.is_null() {
        return;
    }
    unregister_listener(state_ptr);
    let state = unsafe { Box::from_raw(state_ptr) };
    close_listener_state(env, &state);
}

fn extract_listener_ptr(env: napi_env, listener: &Unknown<'_>) -> Option<*mut ListenerState> {
    let mut raw_ptr: *mut c_void = ptr::null_mut();
    let status = unsafe { napi_get_value_external(env, listener.raw(), &mut raw_ptr) };
    if status != SysStatus::napi_ok || raw_ptr.is_null() {
        return None;
    }
    let state_ptr = raw_ptr.cast::<ListenerState>();
    if is_registered_listener(state_ptr) {
        Some(state_ptr)
    } else {
        None
    }
}

fn parse_js_fd(fd: f64) -> Option<RawFd> {
    if !fd.is_finite() || fd.fract() != 0.0 || fd < 0.0 || fd > (i32::MAX as f64) {
        return None;
    }
    Some(fd as RawFd)
}

#[napi(js_name = "openListener")]
pub fn open_listener<'env>(
    env: Env,
    socket_path: String,
    gid: u32,
    mode: u32,
    backlog: i32,
    on_readable: Unknown<'env>,
) -> NapiResult<Unknown<'env>> {
    let mut cb_type: napi_valuetype = 0;
    let typeof_status = unsafe { napi_typeof(env.raw(), on_readable.raw(), &mut cb_type) };
    if typeof_status != SysStatus::napi_ok || cb_type != (ValueType::Function as napi_valuetype) {
        return Err(native_error(
            "PRECONDITION_FAILED",
            "openListener requires socketPath, gid, mode, backlog, and onReadable",
        ));
    }

    let mut uv_loop: *mut uv_loop_s = ptr::null_mut();
    if unsafe { napi_get_uv_event_loop(env.raw(), &mut uv_loop) } != SysStatus::napi_ok
        || uv_loop.is_null()
    {
        return Err(native_error(
            "PRECONDITION_FAILED",
            "unable to acquire libuv event loop",
        ));
    }

    let listener = PeerListener::open_native(&ListenerConfig {
        socket_path: PathBuf::from(socket_path),
        gid,
        mode,
        backlog,
    })
    .map_err(from_kernel_error)?;

    let listen_fd = listener
        .as_raw_fd()
        .ok_or_else(|| native_error("PRECONDITION_FAILED", "unable to acquire listener FD"))?;

    let mut cb_ref: napi_ref = ptr::null_mut();
    if unsafe { napi_create_reference(env.raw(), on_readable.raw(), 1, &mut cb_ref) }
        != SysStatus::napi_ok
        || cb_ref.is_null()
    {
        return Err(native_error(
            "PRECONDITION_FAILED",
            "unable to initialize libuv poll watcher for agent socket",
        ));
    }

    let poll_box = Box::new(UvPoll {
        data: ptr::null_mut(),
        _opaque: [0u8; 4088],
    });
    let poll_ptr = Box::into_raw(poll_box);

    if unsafe { uv_poll_init(uv_loop.cast::<UvLoop>(), poll_ptr, listen_fd) } != 0 {
        drop(unsafe { Box::from_raw(poll_ptr) });
        let _ = unsafe { napi_delete_reference(env.raw(), cb_ref) };
        return Err(native_error(
            "PRECONDITION_FAILED",
            "unable to initialize libuv poll watcher for agent socket",
        ));
    }

    let state_ptr = Box::into_raw(Box::new(ListenerState {
        env: env.raw(),
        listener: RefCell::new(listener),
        closed: Cell::new(false),
        cb_ref: Cell::new(cb_ref),
        poll: Cell::new(poll_ptr),
    }));
    register_listener(state_ptr);

    unsafe {
        (*poll_ptr).data = state_ptr.cast::<c_void>();
    }

    if unsafe { uv_poll_start(poll_ptr, UV_READABLE, on_poll_readable) } != 0 {
        unregister_listener(state_ptr);
        let state = unsafe { Box::from_raw(state_ptr) };
        close_listener_state(env.raw(), &state);
        return Err(native_error(
            "PRECONDITION_FAILED",
            "unable to start libuv poll watcher for agent socket",
        ));
    }

    let mut external_val: napi_value = ptr::null_mut();
    if unsafe {
        napi_create_external(
            env.raw(),
            state_ptr.cast::<c_void>(),
            Some(finalize_listener),
            ptr::null_mut(),
            &mut external_val,
        )
    } != SysStatus::napi_ok
        || external_val.is_null()
    {
        unregister_listener(state_ptr);
        let state = unsafe { Box::from_raw(state_ptr) };
        close_listener_state(env.raw(), &state);
        return Err(native_error(
            "PRECONDITION_FAILED",
            "unable to wrap native listener handle",
        ));
    }

    unsafe { Unknown::from_napi_value(env.raw(), external_val) }
}

#[napi(js_name = "acceptPeer")]
pub fn accept_peer(env: Env, listener: Unknown<'_>) -> NapiResult<Option<JsAcceptedPeer>> {
    let Some(state_ptr) = extract_listener_ptr(env.raw(), &listener) else {
        return Err(native_error(
            "PRECONDITION_FAILED",
            "agent socket listener is not active",
        ));
    };
    let state = unsafe { &*state_ptr };
    if state.closed.get() {
        return Err(native_error(
            "PRECONDITION_FAILED",
            "agent socket listener is not active",
        ));
    }

    let accepted = state
        .listener
        .borrow()
        .accept_native()
        .map_err(from_kernel_error)?;

    Ok(accepted.map(|peer| JsAcceptedPeer {
        fd: peer.fd.into_raw_fd(),
        uid: peer.cred.uid,
        gid: peer.cred.gid,
        pid: peer.cred.pid,
    }))
}

#[napi(js_name = "verifyListenerSocket")]
pub fn verify_listener_socket(env: Env, listener: Unknown<'_>) -> bool {
    let Some(state_ptr) = extract_listener_ptr(env.raw(), &listener) else {
        return false;
    };
    let state = unsafe { &*state_ptr };
    if state.closed.get() {
        return false;
    }
    state.listener.borrow().verify_socket()
}

#[napi(js_name = "closeListener")]
pub fn close_listener(env: Env, listener: Unknown<'_>) {
    if let Some(state_ptr) = extract_listener_ptr(env.raw(), &listener) {
        let state = unsafe { &*state_ptr };
        close_listener_state(env.raw(), state);
    }
}

#[napi(js_name = "closeFd")]
pub fn close_fd(fd: f64) {
    if let Some(raw_fd) = parse_js_fd(fd) {
        crate::close_fd(raw_fd);
    }
}

#[napi(js_name = "getSocketPeerCred")]
pub fn get_socket_peer_cred(fd: f64) -> NapiResult<JsKernelPeerCredentials> {
    let raw_fd = parse_js_fd(fd).ok_or_else(|| {
        native_error(
            "PRECONDITION_FAILED",
            "getSocketPeerCred requires a valid file descriptor",
        )
    })?;
    let cred = crate::linux::get_socket_peer_cred_native(raw_fd).map_err(from_kernel_error)?;
    Ok(JsKernelPeerCredentials {
        uid: cred.uid,
        gid: cred.gid,
        pid: cred.pid,
    })
}

#[napi(js_name = "getUnixSocketPeer")]
pub fn get_unix_socket_peer(fd: f64) -> NapiResult<JsUnixSocketPeerRelation> {
    if unsafe { libc::getuid() != 0 || libc::geteuid() != 0 }
        || !fd.is_finite()
        || fd < 0.0
        || fd > (i32::MAX as f64)
    {
        return Err(native_error(
            "PRECONDITION_FAILED",
            "a root-owned connected Unix socket FD is required",
        ));
    }
    let raw_fd = parse_js_fd(fd).ok_or_else(|| {
        native_error(
            "UNIX_SOCKET_RELATION_UNAVAILABLE",
            "the held Unix socket has no verified live kernel peer relation",
        )
    })?;
    let relation =
        crate::linux::get_unix_socket_peer_native(raw_fd).map_err(from_kernel_error)?;
    Ok(JsUnixSocketPeerRelation {
        socket_inode: relation.socket_inode,
        peer_inode: relation.peer_inode,
        cookie_lo: relation.cookie_lo,
        cookie_hi: relation.cookie_hi,
    })
}
