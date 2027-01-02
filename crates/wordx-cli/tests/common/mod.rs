use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

pub struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub fn create_unique(tag: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "wordx_{tag}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl std::ops::Deref for TempDirGuard {
    type Target = Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TempDirGuard {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "test fixture directory cleanup on drop"
    )]
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg_attr(test, allow(dead_code))]
pub fn run_wordx(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wordx"))
        .args(args)
        .output()
        .expect("failed to execute wordx binary")
}

#[cfg_attr(test, allow(dead_code))]
pub fn run_wordx_ok(args: &[&str]) -> Output {
    let out = run_wordx(args);
    assert!(
        out.status.success(),
        "wordx {:?} failed (status={}):\nstdout:\n{}\nstderr:\n{}",
        args,
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    out
}

#[cfg_attr(test, allow(dead_code))]
pub fn run_wordx_json(args: &[&str]) -> Value {
    let out = run_wordx_ok(args);
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid JSON from wordx {:?}: {e}\nstdout:\n{}",
            args,
            String::from_utf8_lossy(&out.stdout)
        )
    })
}
