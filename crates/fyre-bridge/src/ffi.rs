//! Raw C ABI bindings and safe RAII wrappers for the shared Zig `crane-mock` static library.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::slice;

pub const CRANE_MOCK_OK: c_int = 0;
pub const CRANE_HOST_MODE_LOCAL_VML: u32 = 0;

pub const CRANE_EVENT_RENDER_COMMIT: u32 = 1;
pub const CRANE_EVENT_NAVIGATION: u32 = 2;
pub const CRANE_EVENT_DIALOG_REQUEST: u32 = 3;
pub const CRANE_EVENT_CONSOLE: u32 = 4;
pub const CRANE_EVENT_NAVIGATION_FAILURE: u32 = 5;
pub const CRANE_EVENT_CONNECTION_STATE: u32 = 6;
pub const CRANE_EVENT_FONT_FACE: u32 = 7;

pub const CRANE_QUERY_TAB_TREE: u32 = 3;
pub const CRANE_QUERY_TAB_HISTORY: u32 = 4;

/// Opaque handle to a stateful `crane_mock_host_t`.
#[repr(C)]
pub struct CraneMockHost {
    _private: [u8; 0],
}

/// Borrowed byte slice matching `crane_bytes_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CraneBytes {
    pub ptr: *const u8,
    pub len: usize,
}

impl CraneBytes {
    #[must_use]
    pub const fn empty() -> Self {
        Self { ptr: ptr::null(), len: 0 }
    }

    #[must_use]
    pub const fn from_slice(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            Self::empty()
        } else {
            Self { ptr: bytes.as_ptr(), len: bytes.len() }
        }
    }

    #[must_use]
    pub const fn from_str(text: &str) -> Self {
        Self::from_slice(text.as_bytes())
    }

    /// Views a valid borrowed `crane_bytes_t` passed by C as a Rust byte slice.
    ///
    /// # Safety
    /// When `self.len > 0`, `self.ptr` must point to `self.len` readable bytes valid for `'a`.
    #[must_use]
    pub unsafe fn as_slice<'a>(self) -> &'a [u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            // SAFETY: Caller guarantees `self.ptr` is valid for `self.len` bytes for `'a`.
            unsafe { slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

/// Owned byte buffer returned by `crane_mock_*` matching `crane_owned_bytes_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CraneOwnedBytes {
    pub ptr: *mut u8,
    pub len: usize,
}

impl CraneOwnedBytes {
    #[must_use]
    pub const fn empty() -> Self {
        Self { ptr: ptr::null_mut(), len: 0 }
    }
}

/// RAII guard for a `crane_owned_bytes_t` buffer freeing via `crane_bytes_free` on `Drop`.
pub struct OwnedBytes(CraneOwnedBytes);

impl OwnedBytes {
    #[must_use]
    pub const fn from_raw(raw: CraneOwnedBytes) -> Self {
        Self(raw)
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        if self.0.ptr.is_null() || self.0.len == 0 {
            &[]
        } else {
            // SAFETY: `crane-mock` allocated `self.0.len` initialized bytes until `Drop`.
            unsafe { slice::from_raw_parts(self.0.ptr, self.0.len) }
        }
    }

    #[must_use]
    pub fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(self.as_slice()).into_owned()
    }
}

impl Drop for OwnedBytes {
    fn drop(&mut self) {
        if !self.0.ptr.is_null() && self.0.len > 0 {
            // SAFETY: Buffer was allocated by `crane-mock` and is freed exactly once here.
            unsafe { crane_bytes_free(self.0) };
            self.0 = CraneOwnedBytes::empty();
        }
    }
}

/// Allocates a `CraneOwnedBytes` buffer via `crane_alloc_bytes` and copies `bytes` into it.
#[must_use]
pub fn alloc_crane_bytes(bytes: &[u8]) -> CraneOwnedBytes {
    if bytes.is_empty() {
        return CraneOwnedBytes::empty();
    }
    // SAFETY: `crane_alloc_bytes` allocates `bytes.len()` writable bytes or returns `{NULL, 0}`.
    let out = unsafe { crane_alloc_bytes(bytes.len()) };
    if out.ptr.is_null() || out.len < bytes.len() {
        if !out.ptr.is_null() && out.len > 0 {
            // SAFETY: Free unexpectedly short buffer.
            unsafe { crane_bytes_free(out) };
        }
        return CraneOwnedBytes::empty();
    }
    // SAFETY: `out.ptr` is valid for `bytes.len()` non-overlapping writable bytes.
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), out.ptr, bytes.len()) };
    out
}

pub type CraneSupportsProbeFn =
    unsafe extern "C" fn(ctx: *mut c_void, modifier_statement: CraneBytes) -> bool;
pub type CraneMockEventFn =
    unsafe extern "C" fn(ctx: *mut c_void, kind: u32, tab_id: u64, payload: CraneBytes);
pub type CraneDynamicRouteFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    url: CraneBytes,
    accept_header: CraneBytes,
    parsed_profile_wire: CraneBytes,
) -> CraneOwnedBytes;
pub type CraneDestroyCtxFn = unsafe extern "C" fn(ctx: *mut c_void);

#[repr(C)]
pub struct CraneMockHostOptions {
    pub struct_size: u32,
    pub mode: u32,
    pub dialect: CraneBytes,
    pub on_event: Option<CraneMockEventFn>,
    pub event_ctx: *mut c_void,
}

unsafe extern "C" {
    pub fn crane_bytes_free(bytes: CraneOwnedBytes);
    pub fn crane_alloc_bytes(len: usize) -> CraneOwnedBytes;
    pub fn crane_mock_version() -> *const c_char;

    pub fn crane_vml_parse_ex(
        vml: CraneBytes,
        io_next_node_id: *mut u64,
        extract_envelope: bool,
        out_wire: *mut CraneOwnedBytes,
        out_err: *mut CraneOwnedBytes,
        out_err_line: *mut u32,
        out_err_col: *mut u32,
    ) -> c_int;
    pub fn crane_vml_serialize(node_wire: CraneBytes, out_vml: *mut CraneOwnedBytes) -> c_int;

    pub fn crane_vss_strip_comments(css: CraneBytes, out_clean: *mut CraneOwnedBytes) -> c_int;
    pub fn crane_vss_resolve_url_ex(
        raw_url: CraneBytes,
        base_url: CraneBytes,
        allow_data_scheme: bool,
        out_resolved: *mut CraneOwnedBytes,
    ) -> c_int;
    pub fn crane_vss_parse(
        css: CraneBytes,
        base_url: CraneBytes,
        out_wire: *mut CraneOwnedBytes,
    ) -> c_int;
    pub fn crane_vss_parse_inline_style(
        style_text: CraneBytes,
        out_wire: *mut CraneOwnedBytes,
    ) -> c_int;
    pub fn crane_vss_resolve(
        request_wire: CraneBytes,
        probe_fn: Option<CraneSupportsProbeFn>,
        probe_ctx: *mut c_void,
        out_wire: *mut CraneOwnedBytes,
    ) -> c_int;

    pub fn crane_accept_parse_detailed(
        header: CraneBytes,
        dialect_filter: CraneBytes,
        out_profile_wire: *mut CraneOwnedBytes,
        out_quality: *mut f64,
    ) -> c_int;
    pub fn crane_accept_format(
        profile_wire: CraneBytes,
        out_header: *mut CraneOwnedBytes,
    ) -> c_int;

    pub fn crane_mock_host_create(options: *const CraneMockHostOptions) -> *mut CraneMockHost;
    pub fn crane_mock_host_destroy(host: *mut CraneMockHost);
    pub fn crane_mock_host_set_delegate(
        host: *mut CraneMockHost,
        on_event: Option<CraneMockEventFn>,
        event_ctx: *mut c_void,
    );
    pub fn crane_mock_host_start(host: *mut CraneMockHost) -> c_int;
    pub fn crane_mock_host_register_route(
        host: *mut CraneMockHost,
        path_or_url: CraneBytes,
        vml: CraneBytes,
        offline_cached: bool,
    ) -> c_int;
    pub fn crane_mock_host_register_dynamic_route(
        host: *mut CraneMockHost,
        path_or_url: CraneBytes,
        handler: Option<CraneDynamicRouteFn>,
        handler_ctx: *mut c_void,
        destroy_ctx: Option<CraneDestroyCtxFn>,
        offline_cached: bool,
    ) -> c_int;
    pub fn crane_mock_host_register_stylesheet(
        host: *mut CraneMockHost,
        path_or_url: CraneBytes,
        content_type: CraneBytes,
        body: CraneBytes,
        offline_cached: bool,
    ) -> c_int;
    pub fn crane_mock_host_unregister_stylesheet(host: *mut CraneMockHost, path_or_url: CraneBytes);
    pub fn crane_mock_host_create_tab(
        host: *mut CraneMockHost,
        initial_url: CraneBytes,
        out_tab_id: *mut u64,
    ) -> c_int;
    pub fn crane_mock_host_close_tab(host: *mut CraneMockHost, tab_id: u64);
    pub fn crane_mock_host_navigate(host: *mut CraneMockHost, tab_id: u64, url: CraneBytes);
    pub fn crane_mock_host_reload(host: *mut CraneMockHost, tab_id: u64);
    pub fn crane_mock_host_go_history(host: *mut CraneMockHost, tab_id: u64, delta: i64);
    pub fn crane_mock_host_dispatch_input(
        host: *mut CraneMockHost,
        tab_id: u64,
        input_wire: CraneBytes,
    );
    pub fn crane_mock_host_respond_dialog(
        host: *mut CraneMockHost,
        request_id: u64,
        response_wire: CraneBytes,
    );
    pub fn crane_mock_host_load_vml_ex(
        host: *mut CraneMockHost,
        tab_id: u64,
        url: CraneBytes,
        vml: CraneBytes,
        presentation_hint: u8,
        out_commit_wire: *mut CraneOwnedBytes,
    ) -> c_int;
    pub fn crane_mock_host_allocate_node_ids(
        host: *mut CraneMockHost,
        tab_id: u64,
        count: u64,
        out_base_id: *mut u64,
    ) -> c_int;
    pub fn crane_mock_host_emit_ops(
        host: *mut CraneMockHost,
        tab_id: u64,
        ops_wire: CraneBytes,
        has_explicit_sequence: bool,
        explicit_sequence: u64,
        out_commit_wire: *mut CraneOwnedBytes,
    ) -> c_int;
    pub fn crane_mock_host_emit_navigation_failure(
        host: *mut CraneMockHost,
        tab_id: u64,
        failure_wire: CraneBytes,
    );
    pub fn crane_mock_host_emit_dialog(host: *mut CraneMockHost, dialog_wire: CraneBytes);
    pub fn crane_mock_host_set_client_profile(host: *mut CraneMockHost, profile_wire: CraneBytes);
    pub fn crane_mock_host_set_dialect_capabilities(
        host: *mut CraneMockHost,
        capabilities_wire: CraneBytes,
        probe_fn: Option<CraneSupportsProbeFn>,
        probe_ctx: *mut c_void,
        destroy_ctx: Option<CraneDestroyCtxFn>,
    );
    pub fn crane_mock_host_set_simulated_offline(host: *mut CraneMockHost, offline: bool);
    pub fn crane_mock_host_is_simulated_offline(host: *mut CraneMockHost) -> bool;
    pub fn crane_mock_host_query(
        host: *mut CraneMockHost,
        query_kind: u32,
        tab_id: u64,
        out_wire: *mut CraneOwnedBytes,
    ) -> c_int;
}

#[derive(Debug, Clone)]
pub struct VmlFfiError {
    pub message: String,
    pub line: u32,
    pub col: u32,
}

#[must_use]
pub fn mock_version() -> &'static str {
    // SAFETY: `crane_mock_version` returns a static NUL-terminated ASCII string.
    unsafe {
        let ptr = crane_mock_version();
        if ptr.is_null() { "" } else { CStr::from_ptr(ptr).to_str().unwrap_or("") }
    }
}

pub fn vml_parse_ex(
    vml: &str,
    next_node_id: &mut u64,
    extract_envelope: bool,
) -> Result<OwnedBytes, VmlFfiError> {
    let (mut out_wire, mut out_err) = (CraneOwnedBytes::empty(), CraneOwnedBytes::empty());
    let (mut line, mut col) = (0u32, 0u32);
    // SAFETY: Output pointers are valid stack locals; `vml` lives for the call.
    let status = unsafe {
        crane_vml_parse_ex(
            CraneBytes::from_str(vml),
            next_node_id,
            extract_envelope,
            &mut out_wire,
            &mut out_err,
            &mut line,
            &mut col,
        )
    };
    let (wire_guard, err_guard) = (OwnedBytes::from_raw(out_wire), OwnedBytes::from_raw(out_err));
    if status == CRANE_MOCK_OK {
        Ok(wire_guard)
    } else {
        Err(VmlFfiError { message: err_guard.to_string_lossy(), line, col })
    }
}

pub fn vml_serialize(node_wire: &[u8]) -> Result<String, c_int> {
    let mut out = CraneOwnedBytes::empty();
    // SAFETY: `node_wire` and `out` are valid for the call.
    let status = unsafe { crane_vml_serialize(CraneBytes::from_slice(node_wire), &mut out) };
    let guard = OwnedBytes::from_raw(out);
    if status == CRANE_MOCK_OK { Ok(guard.to_string_lossy()) } else { Err(status) }
}

pub fn vss_strip_comments(css: &str) -> Result<String, c_int> {
    let mut out = CraneOwnedBytes::empty();
    // SAFETY: `css` and `out` are valid for the call.
    let status = unsafe { crane_vss_strip_comments(CraneBytes::from_str(css), &mut out) };
    let guard = OwnedBytes::from_raw(out);
    if status == CRANE_MOCK_OK { Ok(guard.to_string_lossy()) } else { Err(status) }
}

#[must_use]
pub fn vss_resolve_url_ex(raw_url: &str, base_url: &str, allow_data: bool) -> Option<String> {
    let mut out = CraneOwnedBytes::empty();
    // SAFETY: Slices and out-pointer are valid for the call.
    let status = unsafe {
        crane_vss_resolve_url_ex(
            CraneBytes::from_str(raw_url),
            CraneBytes::from_str(base_url),
            allow_data,
            &mut out,
        )
    };
    let guard = OwnedBytes::from_raw(out);
    (status == CRANE_MOCK_OK).then(|| guard.to_string_lossy())
}

pub fn vss_parse(css: &str, base_url: &str) -> Result<OwnedBytes, c_int> {
    let mut out = CraneOwnedBytes::empty();
    // SAFETY: Slices and out-pointer are valid for the call.
    let status = unsafe {
        crane_vss_parse(CraneBytes::from_str(css), CraneBytes::from_str(base_url), &mut out)
    };
    let guard = OwnedBytes::from_raw(out);
    if status == CRANE_MOCK_OK { Ok(guard) } else { Err(status) }
}

pub fn vss_parse_inline_style(style_text: &str) -> Result<OwnedBytes, c_int> {
    let mut out = CraneOwnedBytes::empty();
    // SAFETY: Slice and out-pointer are valid for the call.
    let status = unsafe { crane_vss_parse_inline_style(CraneBytes::from_str(style_text), &mut out) };
    let guard = OwnedBytes::from_raw(out);
    if status == CRANE_MOCK_OK { Ok(guard) } else { Err(status) }
}

struct StackProbeCtx<'a> {
    func: &'a dyn Fn(&str) -> bool,
}

unsafe extern "C" fn stack_probe_trampoline(ctx: *mut c_void, stmt: CraneBytes) -> bool {
    if ctx.is_null() {
        return false;
    }
    // SAFETY: `ctx` points to a live `StackProbeCtx` for the synchronous `crane_vss_resolve` call.
    let state = unsafe { &*(ctx.cast::<StackProbeCtx<'_>>()) };
    std::str::from_utf8(unsafe { stmt.as_slice() }).is_ok_and(|t| (state.func)(t))
}

pub fn vss_resolve(
    request_wire: &[u8],
    probe: Option<&dyn Fn(&str) -> bool>,
) -> Result<OwnedBytes, c_int> {
    let mut out = CraneOwnedBytes::empty();
    let status = if let Some(func) = probe {
        let mut ctx = StackProbeCtx { func };
        // SAFETY: `ctx` outlives the synchronous `crane_vss_resolve` call.
        unsafe {
            crane_vss_resolve(
                CraneBytes::from_slice(request_wire),
                Some(stack_probe_trampoline),
                (&mut ctx as *mut StackProbeCtx<'_>).cast::<c_void>(),
                &mut out,
            )
        }
    } else {
        // SAFETY: Slice and out-pointer are valid for the call.
        unsafe { crane_vss_resolve(CraneBytes::from_slice(request_wire), None, ptr::null_mut(), &mut out) }
    };
    let guard = OwnedBytes::from_raw(out);
    if status == CRANE_MOCK_OK { Ok(guard) } else { Err(status) }
}

#[must_use]
pub fn accept_parse_detailed(header: &str, dialect_filter: &str) -> Option<(OwnedBytes, f64)> {
    let mut out = CraneOwnedBytes::empty();
    let mut quality = 0.0f64;
    // SAFETY: Slices and out-pointers are valid for the call.
    let status = unsafe {
        crane_accept_parse_detailed(
            CraneBytes::from_str(header),
            CraneBytes::from_str(dialect_filter),
            &mut out,
            &mut quality,
        )
    };
    let guard = OwnedBytes::from_raw(out);
    (status == CRANE_MOCK_OK).then_some((guard, quality))
}

pub fn accept_format(profile_wire: &[u8]) -> Result<String, c_int> {
    let mut out = CraneOwnedBytes::empty();
    // SAFETY: Slice and out-pointer are valid for the call.
    let status = unsafe { crane_accept_format(CraneBytes::from_slice(profile_wire), &mut out) };
    let guard = OwnedBytes::from_raw(out);
    if status == CRANE_MOCK_OK { Ok(guard.to_string_lossy()) } else { Err(status) }
}
