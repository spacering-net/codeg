//! The platform names each vendor uses for its builds.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Os {
    Macos,
    Linux,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Arch {
    X64,
    Arm64,
}

/// A build target: OS, architecture, and whether the C library is musl.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Platform {
    pub os: Os,
    pub arch: Arch,
    pub musl: bool,
}

impl Platform {
    /// This computer; `None` on a platform no vendor builds for.
    pub fn current() -> Option<Self> {
        let os = if cfg!(target_os = "macos") {
            Os::Macos
        } else if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(windows) {
            Os::Windows
        } else {
            return None;
        };
        let arch = if cfg!(target_arch = "x86_64") {
            Arch::X64
        } else if cfg!(target_arch = "aarch64") {
            Arch::Arm64
        } else {
            return None;
        };
        let musl = os == Os::Linux && (cfg!(target_env = "musl") || musl_loader_present(arch));
        Some(Self { os, arch, musl })
    }

    pub fn exe_suffix(self) -> &'static str {
        if self.os == Os::Windows {
            ".exe"
        } else {
            ""
        }
    }

    /// `name` as an executable file name here (`codex.exe` on Windows).
    pub fn exe(self, name: &str) -> String {
        format!("{name}{}", self.exe_suffix())
    }

    /// Claude's platform key in its release manifest (`darwin-arm64`,
    /// `linux-x64-musl`, `win32-x64`).
    pub fn claude_key(self) -> String {
        let os = match self.os {
            Os::Macos => "darwin",
            Os::Linux => "linux",
            Os::Windows => "win32",
        };
        let arch = match self.arch {
            Arch::X64 => "x64",
            Arch::Arm64 => "arm64",
        };
        let musl = if self.musl { "-musl" } else { "" };
        format!("{os}-{arch}{musl}")
    }

    /// Codex's Rust target triple. Its Linux builds are musl only, and run on
    /// glibc too.
    pub fn codex_triple(self) -> &'static str {
        match (self.os, self.arch) {
            (Os::Macos, Arch::Arm64) => "aarch64-apple-darwin",
            (Os::Macos, Arch::X64) => "x86_64-apple-darwin",
            (Os::Linux, Arch::Arm64) => "aarch64-unknown-linux-musl",
            (Os::Linux, Arch::X64) => "x86_64-unknown-linux-musl",
            (Os::Windows, Arch::Arm64) => "aarch64-pc-windows-msvc",
            (Os::Windows, Arch::X64) => "x86_64-pc-windows-msvc",
        }
    }

    /// The npm package holding Codex's native binary for this platform.
    pub fn codex_npm_package(self) -> String {
        let os = match self.os {
            Os::Macos => "darwin",
            Os::Linux => "linux",
            Os::Windows => "win32",
        };
        let arch = match self.arch {
            Arch::X64 => "x64",
            Arch::Arm64 => "arm64",
        };
        format!("@openai/codex-{os}-{arch}")
    }

    /// Pi's standalone release asset; `None` on musl, which Pi doesn't build
    /// for (Codeg installs its npm package there).
    pub fn pi_asset(self) -> Option<String> {
        let arch = match self.arch {
            Arch::X64 => "x64",
            Arch::Arm64 => "arm64",
        };
        match self.os {
            Os::Macos => Some(format!("pi-darwin-{arch}.tar.gz")),
            Os::Linux if self.musl => None,
            Os::Linux => Some(format!("pi-linux-{arch}.tar.gz")),
            Os::Windows => Some(format!("pi-windows-{arch}.zip")),
        }
    }

    /// OpenCode's release asset. Its usual x64 builds need a processor with
    /// AVX2 ([`has_avx2`]); the baseline ones don't.
    pub(crate) fn opencode_asset(self, avx2: bool) -> String {
        let (os, extension) = match self.os {
            Os::Macos => ("darwin", "zip"),
            Os::Linux => ("linux", "tar.gz"),
            Os::Windows => ("windows", "zip"),
        };
        let arch = match self.arch {
            Arch::X64 if avx2 => "x64",
            Arch::X64 => "x64-baseline",
            Arch::Arm64 => "arm64",
        };
        let musl = if self.musl { "-musl" } else { "" };
        format!("opencode-{os}-{arch}{musl}.{extension}")
    }

    pub(crate) fn as_label(self) -> String {
        self.claude_key()
    }
}

/// Whether this computer runs x64 builds that use AVX2. An x64 Codeg that an
/// Apple Silicon Mac translates is told what the translation can do.
pub(crate) fn has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        true
    }
}

/// Whether this is a musl system (Alpine and the like): musl's loader is
/// installed and glibc's isn't. A glibc system with musl installed beside it
/// runs the glibc builds.
fn musl_loader_present(arch: Arch) -> bool {
    let (name, glibc_loader) = match arch {
        Arch::X64 => ("x86_64", "/lib64/ld-linux-x86-64.so.2"),
        Arch::Arm64 => ("aarch64", "/lib/ld-linux-aarch64.so.1"),
    };
    let musl = Path::new(&format!("/lib/ld-musl-{name}.so.1")).exists()
        || Path::new(&format!("/lib/libc.musl-{name}.so.1")).exists();
    musl && !Path::new(glibc_loader).exists()
}
