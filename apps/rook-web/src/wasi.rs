//! What the C and C++ linked into the module (Luau, zstd) ask of their
//! host. They're compiled by wasi-sdk against wasi-libc, whose system
//! calls are WASI imports (`wasi_snapshot_preview1`); a browser has no
//! WASI. wasi-libc declares each import as an undefined symbol named
//! `__imported_wasi_snapshot_preview1_<call>`, and the linker turns a
//! symbol into an import only if nothing defines it, so defining them
//! here answers them inside the module: no JavaScript shim, and the
//! wasm-bindgen glue stays as generated. `build.sh` fails the build if
//! any WASI import is left.
//!
//! The answers are what a sandbox without files gives: stdout and stderr
//! go to the browser console, the clocks are the page's, the environment
//! is empty and everything else is `EBADF`/`ENOSYS`.

// Raw pointers from C, by definition: each function below documents what
// it trusts of its arguments.
#![allow(unsafe_code)]

use std::sync::{Mutex, OnceLock, PoisonError};

use rook_platform::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::stdio::Lines;

const SUCCESS: i32 = 0;
const EBADF: i32 = 8;
const EINVAL: i32 = 28;
const ENOSYS: i32 = 52;

/// WASI's `ciovec`: a buffer to write.
#[repr(C)]
struct Ciovec {
    buf: *const u8,
    len: usize,
}

/// Unfinished lines written to stdout (0) and stderr (1).
static PENDING: Mutex<[Lines; 2]> = Mutex::new([Lines::new(), Lines::new()]);

/// # Safety
///
/// wasi-libc passes `iovs` pointing at `count` ciovecs, each pointing at
/// `len` readable bytes (any pointer when `len` is 0), and `written`
/// pointing at a writable `usize`.
#[unsafe(no_mangle)]
unsafe extern "C" fn __imported_wasi_snapshot_preview1_fd_write(
    fd: i32,
    iovs: *const Ciovec,
    count: usize,
    written: *mut usize,
) -> i32 {
    let stream = match fd {
        1 => 0,
        2 => 1,
        _ => return EBADF,
    };
    let mut total: usize = 0;
    let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
    for i in 0..count {
        // SAFETY: as the caller promises, above.
        let iov = unsafe { &*iovs.add(i) };
        if iov.len == 0 {
            // Its pointer may be anything, so no slice is made of it.
            continue;
        }
        let Some(sum) = total.checked_add(iov.len) else {
            return EINVAL;
        };
        total = sum;
        // SAFETY: as the caller promises, above; `len` isn't 0.
        let bytes = unsafe { std::slice::from_raw_parts(iov.buf, iov.len) };
        for line in pending[stream].push(bytes) {
            if stream == 0 {
                web_sys::console::log_1(&line.into());
            } else {
                web_sys::console::error_1(&line.into());
            }
        }
    }
    // SAFETY: as the caller promises, above.
    unsafe { *written = total };
    SUCCESS
}

/// The page's clocks: the wall clock for `CLOCK_REALTIME` (0), and time
/// since the module started for `CLOCK_MONOTONIC` (1). The CPU-time clocks
/// (2, process; 3, thread) are approximated by that monotonic time: the
/// page has one thread and no CPU-time clock, so it's the time that
/// passed, not CPU spent (Luau's `os.clock` reads it).
///
/// # Safety
///
/// `time` points at a writable `u64`.
#[unsafe(no_mangle)]
unsafe extern "C" fn __imported_wasi_snapshot_preview1_clock_time_get(
    id: u32,
    _precision: u64,
    time: *mut u64,
) -> i32 {
    static START: OnceLock<Instant> = OnceLock::new();
    let since = match id {
        0 => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
        1..=3 => START.get_or_init(Instant::now).elapsed(),
        _ => return EINVAL,
    };
    let nanos = u64::try_from(since.as_nanos()).unwrap_or(u64::MAX);
    // SAFETY: as the caller promises, above.
    unsafe { *time = nanos };
    SUCCESS
}

/// No environment: no variables, taking no bytes.
///
/// # Safety
///
/// Both point at writable `usize`s.
#[unsafe(no_mangle)]
unsafe extern "C" fn __imported_wasi_snapshot_preview1_environ_sizes_get(
    count: *mut usize,
    bytes: *mut usize,
) -> i32 {
    // SAFETY: as the caller promises, above.
    unsafe {
        *count = 0;
        *bytes = 0;
    }
    SUCCESS
}

/// Nothing to copy: the environment is empty.
#[unsafe(no_mangle)]
extern "C" fn __imported_wasi_snapshot_preview1_environ_get(_: i32, _: i32) -> i32 {
    SUCCESS
}

/// Bytes from the page's random source (`crypto.getRandomValues`).
///
/// # Safety
///
/// `buf` points at `len` writable bytes, which may be uninitialized.
#[unsafe(no_mangle)]
unsafe extern "C" fn __imported_wasi_snapshot_preview1_random_get(buf: *mut u8, len: usize) -> i32 {
    if len == 0 {
        return SUCCESS;
    }
    // SAFETY: as the caller promises, above; viewed as maybe-uninitialized
    // bytes, which `fill_uninit` only writes.
    let out =
        unsafe { std::slice::from_raw_parts_mut(buf.cast::<std::mem::MaybeUninit<u8>>(), len) };
    match getrandom03::fill_uninit(out) {
        Ok(_) => SUCCESS,
        Err(_) => EINVAL,
    }
}

/// There are no files: stdio's descriptors can't be closed, described
/// (so stdio treats them as plain streams) or sought.
#[unsafe(no_mangle)]
extern "C" fn __imported_wasi_snapshot_preview1_fd_close(_: i32) -> i32 {
    EBADF
}

#[unsafe(no_mangle)]
extern "C" fn __imported_wasi_snapshot_preview1_fd_fdstat_get(_: i32, _: i32) -> i32 {
    EBADF
}

#[unsafe(no_mangle)]
extern "C" fn __imported_wasi_snapshot_preview1_fd_seek(_: i32, _: i64, _: i32, _: i32) -> i32 {
    EBADF
}

/// Sleeping: the page's one thread can't.
#[unsafe(no_mangle)]
extern "C" fn __imported_wasi_snapshot_preview1_poll_oneoff(_: i32, _: i32, _: i32, _: i32) -> i32 {
    ENOSYS
}

/// `exit` or `abort` from C: the module can't go on.
#[unsafe(no_mangle)]
extern "C" fn __imported_wasi_snapshot_preview1_proc_exit(code: i32) -> ! {
    panic!("the C runtime exited with {code}")
}
