//! The only `unsafe` code in the crate, kept deliberately tiny.
//!
//! Three things cannot be expressed through the safe `llama-cpp-2` API:
//!
//! * installing a llama.cpp/ggml log callback that feeds the `log` facade
//!   (the binding only offers a `tracing` bridge);
//! * owning a model and its context in one movable value (the binding ties the
//!   context to a borrow of the model, which would make [`crate::Model`]
//!   self-referential), see [`Engine`];
//! * querying a few C helpers the binding does not wrap (`llama_ftype_name`,
//!   the CPU features ggml was compiled for, and `sysctlbyname` for the Apple
//!   Silicon performance-core count).
#![allow(unsafe_code, reason = "FFI boundary; every block carries a SAFETY comment")]

use std::ffi::{CStr, c_char, c_void};
use std::mem::ManuallyDrop;
use std::ptr::NonNull;

use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::model::LlamaModel;

use crate::logging::{self, NativeLevel};

/// Routes every llama.cpp and ggml log message to [`logging::forward`].
///
/// Must be called before the backend is initialised so that no message ever
/// reaches llama.cpp's default sink (stderr).
pub(crate) fn install_log_callback() {
    // SAFETY: `log_callback` is a valid `extern "C"` function for the whole
    // program lifetime and ignores its (null) user-data pointer.
    unsafe {
        llama_cpp_sys_2::llama_log_set(Some(log_callback), std::ptr::null_mut());
        llama_cpp_sys_2::ggml_log_set(Some(log_callback), std::ptr::null_mut());
    }
}

unsafe extern "C" fn log_callback(
    level: llama_cpp_sys_2::ggml_log_level,
    text: *const c_char,
    _user_data: *mut c_void,
) {
    if text.is_null() {
        return;
    }
    // SAFETY: llama.cpp passes a NUL-terminated string that stays valid for
    // the duration of the callback.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    let level = match level {
        llama_cpp_sys_2::GGML_LOG_LEVEL_ERROR => NativeLevel::Error,
        llama_cpp_sys_2::GGML_LOG_LEVEL_WARN => NativeLevel::Warn,
        llama_cpp_sys_2::GGML_LOG_LEVEL_INFO => NativeLevel::Info,
        llama_cpp_sys_2::GGML_LOG_LEVEL_CONT => NativeLevel::Continuation,
        _ => NativeLevel::Debug,
    };
    // A panic must never unwind into C (it would abort the process); a
    // misbehaving logger simply loses this message.
    let _ = std::panic::catch_unwind(|| logging::forward(level, &text));
}

/// Human-readable name of a GGUF `general.file_type` value, e.g. `"Q4_K - Medium"`.
pub(crate) fn ftype_name(ftype: u32) -> String {
    // `llama_ftype` is a C enum: unsigned with GCC and Clang, signed with MSVC.
    // A value too large for the latter wraps to a negative, unknown one.
    #[allow(
        clippy::unnecessary_cast,
        clippy::cast_possible_wrap,
        reason = "which of the two applies depends on the target"
    )]
    let ftype = ftype as llama_cpp_sys_2::llama_ftype;
    // SAFETY: `llama_ftype_name` maps any value (unknown ones included) to a
    // pointer to a static NUL-terminated string.
    let name = unsafe { llama_cpp_sys_2::llama_ftype_name(ftype) };
    if name.is_null() {
        return String::from("unknown");
    }
    // SAFETY: non-null static string, see above.
    unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
}

/// x86 instruction-set extensions llama.cpp's CPU backend was compiled to
/// require, as `(name, required)` pairs; names match `is_x86_feature_detected!`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) fn compiled_x86_features() -> [(&'static str, bool); 6] {
    // SAFETY: these functions take no arguments and return a compile-time
    // constant; their bodies contain no extended instructions.
    unsafe {
        [
            ("avx", llama_cpp_sys_2::ggml_cpu_has_avx() != 0),
            ("avx2", llama_cpp_sys_2::ggml_cpu_has_avx2() != 0),
            ("fma", llama_cpp_sys_2::ggml_cpu_has_fma() != 0),
            ("f16c", llama_cpp_sys_2::ggml_cpu_has_f16c() != 0),
            ("bmi2", llama_cpp_sys_2::ggml_cpu_has_bmi2() != 0),
            ("avx512f", llama_cpp_sys_2::ggml_cpu_has_avx512() != 0),
        ]
    }
}

/// Reads an integer `sysctl` value by name (macOS only).
#[cfg(target_os = "macos")]
pub(crate) fn sysctl_u32(name: &CStr) -> Option<u32> {
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> i32;
    }
    let mut value: i32 = 0;
    let mut len = std::mem::size_of::<i32>();
    // SAFETY: `name` is NUL-terminated, `value`/`len` describe a writable
    // buffer of the size the kernel is told about, and no new value is set.
    let status = unsafe {
        sysctlbyname(
            name.as_ptr(),
            std::ptr::from_mut(&mut value).cast::<c_void>(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 || len != std::mem::size_of::<i32>() {
        return None;
    }
    u32::try_from(value).ok()
}

/// A llama model together with the one inference context created from it.
///
/// `LlamaContext<'a>` borrows the model it was created from, so storing both
/// in one struct needs a model reference that outlives any local borrow. The
/// ownership pattern is chosen so that no `Box` is ever moved or used after a
/// reference has been derived from it (which Stacked/Tree Borrows would
/// invalidate, `Box` being `noalias`):
///
/// 1. the model is moved into a `Box` that is immediately leaked
///    ([`Box::leak`]) into a `NonNull`; from then on the allocation is owned
///    through that raw pointer only;
/// 2. the shared reference handed to `new_context` (and later to callers) is
///    derived from the raw pointer, which stays valid and never moves;
/// 3. in `Drop`, the context (which holds the borrow) is destroyed first, and
///    only then is the `Box` rebuilt with [`Box::from_raw`] from the same raw
///    pointer and dropped; no reference derived earlier is used afterwards.
///
/// The `'static` lifetime of the stored context is a promise this type keeps:
/// the context is private, only ever lent out for the duration of a `&mut self`
/// borrow, and freed before the model. (`cargo miri` is not available for this
/// toolchain, and the pattern involves llama.cpp FFI miri cannot execute; the
/// argument above is the standard "leak and reclaim" ownership idiom.)
pub(crate) struct Engine {
    context: ManuallyDrop<LlamaContext<'static>>,
    model: NonNull<LlamaModel>,
}

// SAFETY: `Engine` uniquely owns both the model allocation (via `model`) and
// the context. `LlamaModel` is `Send + Sync` and `LlamaContext` is `Send`, so
// moving the pair to another thread is as sound as moving them separately.
// `Engine` stays `!Sync` (the context and `NonNull` are not `Sync`).
unsafe impl Send for Engine {}

impl Engine {
    /// Creates the inference context for `model`.
    ///
    /// # Errors
    ///
    /// Returns the binding's error when llama.cpp cannot create the context
    /// (typically because its buffers do not fit in memory); the model is
    /// freed in that case.
    pub(crate) fn new(
        model: LlamaModel,
        backend: &LlamaBackend,
        params: LlamaContextParams,
    ) -> Result<Self, llama_cpp_2::LlamaContextLoadError> {
        let model = NonNull::from(Box::leak(Box::new(model)));
        // SAFETY: `model` points to a live, uniquely owned allocation that is
        // only freed in `Drop` (or below on failure) after every reference
        // derived from it is gone; see the type-level documentation.
        let model_ref: &'static LlamaModel = unsafe { model.as_ref() };
        match model_ref.new_context(backend, params) {
            Ok(context) => Ok(Self { context: ManuallyDrop::new(context), model }),
            Err(error) => {
                // SAFETY: no context was created, so nothing borrows the
                // model; the pointer came from `Box::leak` above.
                drop(unsafe { Box::from_raw(model.as_ptr()) });
                Err(error)
            }
        }
    }

    /// The loaded model.
    pub(crate) fn model(&self) -> &LlamaModel {
        // SAFETY: the allocation lives until `Drop`; the returned borrow is
        // tied to `&self`.
        unsafe { self.model.as_ref() }
    }

    /// Simultaneous access to the model and its context.
    pub(crate) fn parts(&mut self) -> (&LlamaModel, &mut LlamaContext<'static>) {
        // SAFETY: as in `model`; the context field is disjoint from the model
        // allocation.
        (unsafe { self.model.as_ref() }, &mut self.context)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the context is dropped exactly once, here, before the model
        // it borrows; it is never accessed again.
        unsafe { ManuallyDrop::drop(&mut self.context) };
        // SAFETY: the pointer came from `Box::leak` in `new`, the allocation
        // has not been freed, and the only borrower (the context) is gone.
        drop(unsafe { Box::from_raw(self.model.as_ptr()) });
    }
}
