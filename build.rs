//! Embed Windows version resources so Task Manager / Explorer show "RusticDL".
//!
//! UAC / DPI manifests for the main app come from GPUI (`windows-manifest`).
//! The dedicated updater embeds its own asInvoker manifest — see
//! `apps/updater/build.rs` and `assets/windows/app.manifest`.

fn main() {
    // Nightly CI stamps a unique version via RUSTICDL_VERSION without rewriting Cargo.toml
    // (so cargo-packager / Windows ProductVersion stay on the stable x.y.z triple).
    let version = std::env::var("RUSTICDL_VERSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into()));
    println!("cargo:rerun-if-env-changed=RUSTICDL_VERSION");
    println!("cargo:rustc-env=RUSTICDL_VERSION={version}");
    let sha = git_sha();
    println!("cargo:rerun-if-env-changed=RUSTICDL_GIT_SHA");
    // No rerun-if-changed=.git/HEAD. On a branch that file stays
    // "ref: refs/heads/..." when the commit moves, which would freeze the SHA.
    // With no path here, Cargo re-runs this script when a package file changes.
    println!("cargo:rustc-env=RUSTICDL_GIT_SHA={sha}");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "RusticDL");
    res.set("FileDescription", "RusticDL");
    res.set("CompanyName", "JustNak");
    res.set("LegalCopyright", "Copyright (c) JustNak");
    res.set("InternalName", "rusticdl");
    res.set("OriginalFilename", "rusticdl.exe");
    res.set_icon("assets/brand/icon.ico");

    if let Err(error) = res.compile() {
        // Don't fail cross-tooling environments that lack a resource compiler.
        println!("cargo:warning=winresource failed to embed version info: {error}");
    }
}

fn git_sha() -> String {
    if let Some(sha) = std::env::var("RUSTICDL_GIT_SHA")
        .ok()
        .and_then(|value| build_token(&value))
    {
        return sha;
    }
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output();
    match output {
        Ok(out) if out.status.success() => String::from_utf8(out.stdout)
            .ok()
            .and_then(|value| build_token(&value))
            .unwrap_or_else(|| "unknown".to_string()),
        _ => "unknown".to_string(),
    }
}

/// A single cargo `rustc-env` token. Empty, or anything with a space or quote, is rejected.
fn build_token(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\\')
    {
        None
    } else {
        Some(value.to_string())
    }
}
