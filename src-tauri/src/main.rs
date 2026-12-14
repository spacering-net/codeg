// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// rustc's asynchronous unwind tables keep most functions out of Apple's
// compact unwind format, so an unoptimized build of this binary carries more
// `__eh_frame` than the 16 MB ld can index, and every dev link on macOS warns
// "__eh_frame section too large". The only cost is slower unwinding in debug
// builds. Release builds stay far below the limit, so linker messages remain
// on there. Drop this once rustc files the message as informational
// (rust-lang/rust#159105).
#![cfg_attr(debug_assertions, allow(linker_messages))]

fn main() {
    // Bound allocator/runtime fan-out before the first thread and the webview
    // exist. A 20-core host otherwise gives glibc up to 8 arenas per core and
    // tokio one worker per core; a desktop app with a handful of I/O-bound
    // tasks does not need either, and the extra arenas/workers are resident
    // memory in the app AND inherited by every WebKit/agent child. Respect an
    // operator's explicit values.
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            std::env::set_var("MALLOC_ARENA_MAX", "4");
        }
    }
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
        std::env::set_var("TOKIO_WORKER_THREADS", "4");
    }
    // WebKitGTK's DMA-BUF renderer keeps a large GPU/shmem footprint per web
    // process (measured: WebKitWebProcess 339 -> 245 MiB PSS, GPU 188 -> 0 MiB,
    // cgroup 938 -> 408 MiB on the reference machine). The non-DMA-BUF path is
    // a supported fallback and keeps accelerated compositing; set
    // CODEG_KEEP_WEBKIT_DMABUF=1 to opt back in for a machine where the
    // DMA-BUF path is known good and faster.
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("CODEG_KEEP_WEBKIT_DMABUF").is_none()
            && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
        {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }

    // When called as a git credential helper, handle it immediately and exit.
    // This avoids starting the full Tauri GUI runtime.
    if std::env::args().any(|a| a == "--credential-helper") {
        // Subprocess mode, before the desktop logging init in `run()`: install a
        // stderr-only subscriber so helper diagnostics aren't dropped, while
        // stdout stays the git credential protocol channel.
        let _log_guard = codeg_lib::logging::init::init_stderr_only();
        codeg_lib::git_credential::run_credential_helper();
        return;
    }

    codeg_lib::run()
}
