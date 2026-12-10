use std::borrow::Cow;
use std::fs;
use std::path::PathBuf;

use gpui::{AssetSource, Result, SharedString};
use include_dir::{include_dir, Dir};

/// SVG icons baked into the binary (icon fallback when loose `assets/` is missing).
static EMBEDDED_ICONS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets/icons");

/// Title-bar logos. Paths stay `brand/logo.png` / `brand/logo-light.png`.
static EMBEDDED_LOGO_DARK: &[u8] = include_bytes!("../assets/brand/logo.png");
static EMBEDDED_LOGO_LIGHT: &[u8] = include_bytes!("../assets/brand/logo-light.png");

/// Embedded PNG bytes for the sidebar brand mark (dark / light theme).
pub(crate) fn embedded_logo_bytes(is_dark: bool) -> &'static [u8] {
    if is_dark {
        EMBEDDED_LOGO_DARK
    } else {
        EMBEDDED_LOGO_LIGHT
    }
}

/// Loads SVG/icons and other static files from the project `assets/` directory.
///
/// Resolution order:
/// 1. Compile-time embedded icons + title-bar logos — zero heap copy, zero disk I/O
/// 2. `<exe-dir>/assets/` — release installs (cargo-packager copies `assets`)
/// 3. `CARGO_MANIFEST_DIR/assets` — local `cargo run` / `cargo build` from the repo
pub struct Assets {
    base: PathBuf,
}

impl Assets {
    pub fn new() -> Self {
        let exe_side = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("assets")));
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");

        let base = if exe_side.as_ref().is_some_and(|p| p.exists()) {
            exe_side.unwrap()
        } else {
            manifest
        };

        Self { base }
    }

    fn load_embedded(path: &str) -> Option<Cow<'static, [u8]>> {
        if let Some(rest) = path.strip_prefix("icons/") {
            return EMBEDDED_ICONS
                .get_file(rest)
                .map(|file| Cow::Borrowed(file.contents()));
        }
        match path {
            "brand/logo.png" => Some(Cow::Borrowed(EMBEDDED_LOGO_DARK)),
            "brand/logo-light.png" => Some(Cow::Borrowed(EMBEDDED_LOGO_LIGHT)),
            _ => None,
        }
    }

    fn list_embedded(path: &str) -> Vec<SharedString> {
        if path.is_empty() || path == "." {
            return ["icons", "brand"]
                .into_iter()
                .map(SharedString::from)
                .collect();
        }
        if path == "brand" {
            return ["logo.png", "logo-light.png"]
                .into_iter()
                .map(SharedString::from)
                .collect();
        }
        let dir = if path == "icons" {
            Some(&EMBEDDED_ICONS)
        } else {
            path.strip_prefix("icons/")
                .and_then(|rest| EMBEDDED_ICONS.get_dir(rest))
        };
        let Some(dir) = dir else {
            return Vec::new();
        };
        dir.entries()
            .iter()
            .filter_map(|entry| {
                let name = entry.path().file_name()?.to_str()?;
                Some(SharedString::from(name.to_owned()))
            })
            .collect()
    }
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        // Serve embedded icons/brand assets directly from static rodata (zero
        // heap allocation, zero filesystem syscall), falling back to disk only
        // for any non-embedded asset.
        if let Some(bytes) = Self::load_embedded(path) {
            return Ok(Some(bytes));
        }
        let full = self.base.join(path);
        match fs::read(&full) {
            Ok(bytes) => Ok(Some(Cow::Owned(bytes))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let full = self.base.join(path);
        match fs::read_dir(&full) {
            Ok(entries) => Ok(entries
                .filter_map(|entry| {
                    entry
                        .ok()
                        .and_then(|e| e.file_name().into_string().ok())
                        .map(SharedString::from)
                })
                .collect()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::list_embedded(path)),
            Err(err) => Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AssetSource;

    #[test]
    fn embedded_icons_include_nav_and_empty_state_svgs() {
        for path in [
            "icons/inbox.svg",
            "icons/arrow-down.svg",
            "icons/download.svg",
            "icons/circle-check.svg",
            "icons/circle-x.svg",
            "icons/settings.svg",
            "icons/plus.svg",
            "icons/empty-box.svg",
            "icons/monitor.svg",
        ] {
            let bytes = Assets::load_embedded(path)
                .unwrap_or_else(|| panic!("missing embedded asset: {path}"));
            assert!(
                !bytes.is_empty(),
                "embedded asset {path} should not be empty"
            );
            let text = std::str::from_utf8(&bytes).expect("svg is utf-8");
            assert!(
                text.contains("<svg"),
                "embedded asset {path} should look like an SVG"
            );
        }
    }

    #[test]
    fn embedded_brand_logos_include_theme_variants() {
        for path in ["brand/logo.png", "brand/logo-light.png"] {
            let bytes = Assets::load_embedded(path)
                .unwrap_or_else(|| panic!("missing embedded asset: {path}"));
            assert!(
                !bytes.is_empty(),
                "embedded asset {path} should not be empty"
            );
            assert_eq!(&bytes[..4], b"\x89PNG", "{path} should be a PNG");
        }
    }

    #[test]
    fn unused_assets_are_not_embedded() {
        for path in [
            "brand/icon.ico",
            "brand/icon-256.png",
            "brand/icon-1024.png",
            "windows/app.manifest",
        ] {
            assert!(
                Assets::load_embedded(path).is_none(),
                "{path} is packager / install metadata only and must not be embedded"
            );
        }
    }

    #[test]
    fn asset_source_load_falls_back_to_embedded() {
        let assets = Assets {
            base: PathBuf::from("__no_such_assets_dir__"),
        };
        let loaded = assets
            .load("icons/inbox.svg")
            .expect("load should not error")
            .expect("embedded fallback should find inbox.svg");
        assert!(!loaded.is_empty());
    }
}
