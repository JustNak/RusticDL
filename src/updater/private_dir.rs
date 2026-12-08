//! Per-run private directory for update downloads and for staging the helper.
//!
//! The updater binary compiles this same file (`#[path]` in `apps/updater`) so
//! the app and the helper share one implementation.

use std::fs::{File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::io::Read;
use std::path::{Path, PathBuf};

/// Old shared directory name. Tests plant a symlink here; production never uses it.
#[cfg(test)]
pub(crate) const LEGACY_RUN_DIR_NAME: &str = "rusticdl-update";

const RUN_DIR_PREFIX: &str = "rusticdl-update-";
const RANDOM_BYTES: usize = 16;

/// Directory removed on drop, including when the owner returns an error.
pub(crate) struct RunDirGuard {
    path: PathBuf,
}

impl RunDirGuard {
    pub(crate) fn create(parent: &Path) -> Result<Self, String> {
        Ok(Self {
            path: create_private_run_dir(parent)?,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for RunDirGuard {
    fn drop(&mut self) {
        let _ = cleanup_run_dir(&self.path);
    }
}

/// Create `parent/rusticdl-update-<128 bits>` exclusively. A collision, including
/// a pre-planted symlink, is skipped. The legacy fixed name is never used.
pub(crate) fn create_private_run_dir(parent: &Path) -> Result<PathBuf, String> {
    let mut last_error = String::from("Could not create a private update directory.");
    for _ in 0..8 {
        let path = parent.join(random_run_name()?);
        match create_exclusive_private_dir(&path) {
            Ok(()) => return Ok(path),
            Err(err)
                if err.contains("already exists") || err.contains("refusing to follow symlink") =>
            {
                last_error = err;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_error)
}

/// `mkdir` the path and fail if anything is already there. On unix the mode is
/// `0700`. A symlink is not followed.
fn create_exclusive_private_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => harden_private_dir(path),
            Err(err) => dir_create_error(path, &err),
        }
    }
    #[cfg(not(unix))]
    {
        match std::fs::create_dir(path) {
            Ok(()) => Ok(()),
            Err(err) => dir_create_error(path, &err),
        }
    }
}

/// Create a regular file with `O_CREAT|O_EXCL` (and `O_NOFOLLOW` on unix).
/// An existing symlink yields `refusing to follow symlink` and is not opened.
pub(crate) fn create_new_file(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        // `create_new` is already `O_EXCL`. `O_NOFOLLOW` makes a symlink fail
        // closed on platforms where that flag is what rejects the final component.
        options.custom_flags(libc::O_NOFOLLOW);
    }
    match options.open(path) {
        Ok(file) => Ok(file),
        Err(err) => {
            if is_symlink(path) {
                Err(format!("refusing to follow symlink: {}", path.display()))
            } else if err.kind() == io::ErrorKind::AlreadyExists {
                Err(format!("already exists: {}", path.display()))
            } else {
                Err(format!("Could not create {}: {err}", path.display()))
            }
        }
    }
}

/// Remove a run directory we created. A symlink at `path` is left in place
/// (the target is not deleted). Child symlinks are unlinked, not followed.
pub(crate) fn cleanup_run_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("refusing to follow symlink: {}", path.display()))
        }
        Ok(meta) if meta.is_dir() => remove_real_dir(path),
        Ok(_) => Err(format!(
            "refusing to remove non-directory update path: {}",
            path.display()
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("Could not inspect {}: {err}", path.display())),
    }
}

// Tests pin the directory name so they can name the path before the call.
// Production leaves this unset and always draws a fresh name.
#[cfg(test)]
thread_local! {
    static FIXED_RUN_NAME: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
#[allow(dead_code)] // called from the updater crate, which compiles this file via #[path]
pub(crate) fn set_fixed_run_name(name: Option<&'static str>) {
    FIXED_RUN_NAME.with(|slot| slot.set(name));
}

fn random_run_name() -> Result<String, String> {
    #[cfg(test)]
    if let Some(name) = FIXED_RUN_NAME.with(|slot| slot.get()) {
        return Ok(name.to_string());
    }
    let mut bytes = [0u8; RANDOM_BYTES];
    fill_random(&mut bytes)?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut name = String::with_capacity(RUN_DIR_PREFIX.len() + RANDOM_BYTES * 2);
    name.push_str(RUN_DIR_PREFIX);
    for byte in bytes {
        name.push(HEX[(byte >> 4) as usize] as char);
        name.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Ok(name)
}

fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        let mut file = File::open("/dev/urandom")
            .map_err(|err| format!("Could not generate a private update directory name: {err}"))?;
        file.read_exact(buf)
            .map_err(|err| format!("Could not generate a private update directory name: {err}"))?;
        Ok(())
    }
    #[cfg(windows)]
    {
        fill_random_windows(buf)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = buf;
        Err("Could not generate a private update directory name.".into())
    }
}

#[cfg(windows)]
fn fill_random_windows(buf: &mut [u8]) -> Result<(), String> {
    #[link(name = "advapi32")]
    extern "system" {
        fn SystemFunction036(random_buffer: *mut u8, random_buffer_length: u32) -> u8;
    }
    if buf.len() > u32::MAX as usize {
        return Err("Could not generate a private update directory name.".into());
    }
    // SAFETY: `buf` is a valid writable region of `buf.len()` bytes, and that
    // length fits in `u32`. `SystemFunction036` (`RtlGenRandom`) writes exactly
    // that many bytes or returns zero.
    let ok = unsafe { SystemFunction036(buf.as_mut_ptr(), buf.len() as u32) };
    if ok == 0 {
        Err("Could not generate a private update directory name.".into())
    } else {
        Ok(())
    }
}

fn dir_create_error(path: &Path, err: &io::Error) -> Result<(), String> {
    if is_symlink(path) {
        Err(format!("refusing to follow symlink: {}", path.display()))
    } else if err.kind() == io::ErrorKind::AlreadyExists {
        Err(format!("already exists: {}", path.display()))
    } else {
        Err(format!(
            "Could not create update directory {}: {err}",
            path.display()
        ))
    }
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

#[cfg(unix)]
fn harden_private_dir(path: &Path) -> Result<(), String> {
    let result = fchmod_dir_0700(path);
    if result.is_err() {
        // `remove_dir` does not follow a symlink (it fails with ENOTDIR).
        let _ = std::fs::remove_dir(path);
    }
    result
}

#[cfg(unix)]
fn fchmod_dir_0700(path: &Path) -> Result<(), String> {
    let fd = open_dir_nofollow(path)?;
    // SAFETY: `fd` is the directory opened above. `0o700` is a valid mode.
    let rc = unsafe { libc::fchmod(fd, 0o700) };
    let chmod_err = io::Error::last_os_error();
    unsafe { libc::close(fd) };
    if rc != 0 {
        return Err(format!("Could not set update directory mode: {chmod_err}"));
    }
    Ok(())
}

/// Open `path` as a directory without following a final-component symlink.
/// The caller closes the returned fd.
#[cfg(unix)]
fn open_dir_nofollow(path: &Path) -> Result<std::os::unix::io::RawFd, String> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        format!(
            "update directory path contains an interior nul: {}",
            path.display()
        )
    })?;
    // SAFETY: `c_path` is NUL-terminated. `O_NOFOLLOW|O_DIRECTORY` opens the
    // directory inode or fails if the final component is a symlink.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(format!("refusing to follow symlink: {}", path.display()));
        }
        return Err(format!(
            "Could not open update directory {}: {err}",
            path.display()
        ));
    }
    Ok(fd)
}

fn remove_real_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    reject_symlink_dir(path)?;

    for entry in std::fs::read_dir(path)
        .map_err(|err| format!("Could not read {}: {err}", path.display()))?
    {
        let entry = entry.map_err(|err| format!("Could not read {}: {err}", path.display()))?;
        let child = entry.path();
        let child_meta = std::fs::symlink_metadata(&child)
            .map_err(|err| format!("Could not inspect {}: {err}", child.display()))?;
        if child_meta.file_type().is_symlink() || !child_meta.is_dir() {
            // `remove_file` on a symlink unlinks the link and does not follow it.
            std::fs::remove_file(&child)
                .map_err(|err| format!("Could not remove {}: {err}", child.display()))?;
        } else {
            remove_real_dir(&child)?;
        }
    }
    std::fs::remove_dir(path).map_err(|err| format!("Could not remove {}: {err}", path.display()))
}

#[cfg(unix)]
fn reject_symlink_dir(path: &Path) -> Result<(), String> {
    let fd = open_dir_nofollow(path)?;
    unsafe { libc::close(fd) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "rusticdl-pridir-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir(&path).expect("scratch");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn two_runs_get_different_private_dirs() {
        let scratch = Scratch::new("two");
        let parent = scratch.path();
        let first = create_private_run_dir(parent).expect("first run dir");
        let second = create_private_run_dir(parent).expect("second run dir");
        assert_ne!(
            first,
            second,
            "per-run directories must differ: {} vs {}",
            first.display(),
            second.display()
        );
        for dir in [&first, &second] {
            let name = dir.file_name().unwrap().to_string_lossy();
            assert_ne!(name, LEGACY_RUN_DIR_NAME);
            assert!(
                name.starts_with("rusticdl-update-"),
                "expected rusticdl-update- prefix, got {name} at {}",
                dir.display()
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::symlink_metadata(dir).unwrap().permissions().mode() & 0o777;
                assert_eq!(
                    mode,
                    0o700,
                    "private dir {} mode is {mode:o}",
                    dir.display()
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn legacy_fixed_path_symlink_is_not_followed() {
        use std::io::Write;
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("legacy");
        let parent = scratch.path();
        let secret = parent.join("secret");
        std::fs::create_dir(&secret).unwrap();
        let asset = secret.join("RusticDL-linux-x64.tar.gz");
        std::fs::write(&asset, b"SECRET").unwrap();
        let legacy = parent.join(LEGACY_RUN_DIR_NAME);
        symlink(&secret, &legacy).unwrap();

        let dir = create_private_run_dir(parent).expect("private dir");
        assert_ne!(dir, legacy, "reused legacy path {}", legacy.display());
        let name = dir.file_name().unwrap().to_string_lossy();
        assert!(
            name.starts_with("rusticdl-update-"),
            "expected private prefix, got {name} at {}",
            dir.display()
        );
        let download = dir.join("RusticDL-linux-x64.tar.gz");
        {
            let mut file = create_new_file(&download).expect("create download");
            file.write_all(b"payload").unwrap();
        }
        assert_eq!(
            std::fs::read(&asset).unwrap(),
            b"SECRET",
            "followed symlink and clobbered {}",
            asset.display()
        );
        assert!(
            std::fs::symlink_metadata(&legacy)
                .unwrap()
                .file_type()
                .is_symlink(),
            "legacy path is no longer a symlink: {}",
            legacy.display()
        );
        cleanup_run_dir(&dir).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn guessed_dir_symlink_is_not_followed() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("guessed");
        let parent = scratch.path();

        let secret_dir = parent.join("secret-dir");
        std::fs::create_dir(&secret_dir).unwrap();
        let marker = secret_dir.join("RusticDL-windows-x64-setup.exe");
        std::fs::write(&marker, b"SECRET").unwrap();
        let guessed_link = parent.join("rusticdl-update-guessed");
        symlink(&secret_dir, &guessed_link).unwrap();
        let err = match create_exclusive_private_dir(&guessed_link) {
            Ok(()) => panic!(
                "expected refusing to follow symlink for {}, got success",
                guessed_link.display()
            ),
            Err(err) => err,
        };
        assert!(
            err.contains("refusing to follow symlink"),
            "expected refusing to follow symlink, got {err}"
        );
        assert!(
            err.contains(&guessed_link.display().to_string()),
            "expected path {}, got {err}",
            guessed_link.display()
        );
        assert_eq!(std::fs::read(&marker).unwrap(), b"SECRET");

        let secret_file = parent.join("secret-file");
        std::fs::write(&secret_file, b"SECRET").unwrap();
        let guessed_dir = parent.join("rusticdl-update-guesseddir");
        std::fs::create_dir(&guessed_dir).unwrap();
        let planted = guessed_dir.join("RusticDL-linux-x64.tar.gz");
        symlink(&secret_file, &planted).unwrap();
        let err = match create_exclusive_private_dir(&guessed_dir) {
            Ok(()) => panic!(
                "expected already exists for {}, got success",
                guessed_dir.display()
            ),
            Err(err) => err,
        };
        assert!(
            err.contains("already exists"),
            "expected already exists, got {err}"
        );
        assert!(
            err.contains(&guessed_dir.display().to_string()),
            "expected path {}, got {err}",
            guessed_dir.display()
        );
        let err = match create_new_file(&planted) {
            Ok(_) => panic!(
                "expected refusing to follow symlink for {}, got success",
                planted.display()
            ),
            Err(err) => err,
        };
        assert!(
            err.contains("refusing to follow symlink"),
            "expected refusing to follow symlink, got {err}"
        );
        assert!(
            err.contains(&planted.display().to_string()),
            "expected path {}, got {err}",
            planted.display()
        );
        assert_eq!(std::fs::read(&secret_file).unwrap(), b"SECRET");
        assert_eq!(std::fs::read(&marker).unwrap(), b"SECRET");
    }

    #[cfg(unix)]
    #[test]
    fn run_dir_is_cleaned_up_without_following_symlinks() {
        use std::io::Write;
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("cleanup");
        let parent = scratch.path();

        let dir = create_private_run_dir(parent).unwrap();
        let outside = parent.join("outside-secret");
        std::fs::write(&outside, b"SECRET").unwrap();
        symlink(&outside, dir.join("planted")).unwrap();
        {
            let mut file = create_new_file(&dir.join("payload.bin")).unwrap();
            file.write_all(b"data").unwrap();
        }
        cleanup_run_dir(&dir).expect("cleanup real dir");
        assert!(!dir.exists(), "run dir cleaned up: {}", dir.display());
        assert_eq!(std::fs::read(&outside).unwrap(), b"SECRET");

        let secret_dir = parent.join("secret-dir");
        std::fs::create_dir(&secret_dir).unwrap();
        let marker = secret_dir.join("marker");
        std::fs::write(&marker, b"SECRET").unwrap();
        let link = parent.join("link-to-secret");
        symlink(&secret_dir, &link).unwrap();
        let err = match cleanup_run_dir(&link) {
            Ok(()) => panic!(
                "expected refusing to follow symlink for {}, got success",
                link.display()
            ),
            Err(err) => err,
        };
        assert!(
            err.contains("refusing to follow symlink"),
            "expected refusing to follow symlink, got {err}"
        );
        assert!(
            err.contains(&link.display().to_string()),
            "expected path {}, got {err}",
            link.display()
        );
        assert_eq!(std::fs::read(&marker).unwrap(), b"SECRET");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "cleanup removed the symlink {}",
            link.display()
        );
    }
}
