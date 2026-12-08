//! `ulnclaw desktop` — build and launch the native desktop app
//! (the ulnclaw port of hermes `cmd_gui` / `hermes desktop`).
//!
//! "desktop" is canonical (installers tell users to run it, so it must be
//! the name --help shows); "gui" is a kept alias. By default this installs
//! workspace Node dependencies, builds the current OS's unpacked Electron
//! app when the content stamp changed, then launches that packaged artifact.
//!
//! Launch modes (hermes flag parity):
//! - default: stamp-checked build + packaged launch
//! - `--source`: `npm start` against `desktop-electron/` instead of the package
//! - `--build-only`: build, do not launch (installer `--update` flow)
//! - `--skip-build`: launch the existing unpacked app from
//!   `desktop-electron/release` without touching the stamp
//! - `--force-build`: full rebuild even when the stamp matches

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Compile-time repository root (`CARGO_MANIFEST_DIR` of this crate).
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The desktop workspace directory.
pub fn desktop_dir(root: &Path) -> PathBuf {
    root.join("desktop-electron")
}

/// Candidate packaged desktop executable paths in priority order.
pub fn binary_candidates(root: &Path) -> Vec<PathBuf> {
    let release = desktop_dir(root).join("release");
    vec![
        release.join("win-unpacked").join("ulnclaw-desktop.exe"),
        release.join("linux-unpacked").join("ulnclaw-desktop"),
        release
            .join("mac-unpacked")
            .join("ulnclaw desktop.app")
            .join("Contents")
            .join("MacOS")
            .join("ulnclaw desktop"),
        release
            .join("mac")
            .join("ulnclaw desktop.app")
            .join("Contents")
            .join("MacOS")
            .join("ulnclaw desktop"),
    ]
}

/// True when a local desktop renderer build is present
/// (hermes `_desktop_dist_exists`).
pub fn dist_exists(root: &Path) -> bool {
    desktop_dir(root).join("dist").join("index.html").is_file()
}

/// Resolve the desktop executable: explicit override → env var → candidates.
pub fn resolve_binary(explicit: Option<&Path>, root: &Path) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        if path.exists() {
            return Ok(path.to_path_buf());
        }
        return Err(format!("desktop binary not found: {}", path.display()));
    }
    if let Some(env_path) = std::env::var_os("ULNCLAW_DESKTOP_BINARY") {
        let path = PathBuf::from(env_path);
        if path.exists() {
            return Ok(path);
        }
        return Err(format!(
            "ULNCLAW_DESKTOP_BINARY points to a missing file: {}",
            path.display()
        ));
    }
    for candidate in binary_candidates(root) {
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "No built desktop GUI found. Build it first:\n{}\n\
         or point --binary / ULNCLAW_DESKTOP_BINARY at an existing binary.",
        build_instructions()
    ))
}

/// Build instructions shown when no desktop executable exists.
pub fn build_instructions() -> String {
    "  cd desktop-electron\n  npm install\n  npm run dist".to_string()
}

// ---------------------------------------------------------------------------
// Content stamp (hermes desktop build/stamp reuse)
// ---------------------------------------------------------------------------

fn stamp_path(root: &Path) -> PathBuf {
    desktop_dir(root).join(".ulnclaw-desktop-stamp")
}

/// Hash of the renderer + main-process sources (hermes content stamp): a
/// matching stamp skips the rebuild.
fn content_stamp(root: &Path) -> String {
    use std::collections::hash_map::DefaultHasher;
    let mut hasher = DefaultHasher::new();
    let desktop = desktop_dir(root);
    // Directories whose contents decide the build.
    for sub in ["src", "electron"] {
        hash_dir(&mut hasher, &desktop.join(sub), 0);
    }
    for file in ["package.json", "package-lock.json", "electron-builder.yml", "vite.config.ts"] {
        let path = desktop.join(file);
        if let Ok(meta) = std::fs::metadata(&path) {
            path.hash(&mut hasher);
            meta.len().hash(&mut hasher);
            if let Ok(modified) = meta.modified() {
                modified.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0).hash(&mut hasher);
            }
        }
    }
    format!("{:016x}", hasher.finish())
}

fn hash_dir(hasher: &mut impl Hasher, dir: &Path, depth: u32) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            // node_modules / dist / release never decide a rebuild.
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "node_modules" | "dist" | "release" | ".git") {
                continue;
            }
            hash_dir(hasher, &path, depth + 1);
        } else {
            path.hash(hasher);
            meta.len().hash(hasher);
            // Content too: a same-length edit (a -> b) must change the stamp.
            if meta.len() <= 1_048_576 {
                if let Ok(bytes) = std::fs::read(&path) {
                    bytes.hash(hasher);
                }
            }
        }
    }
}

fn read_stamp(root: &Path) -> Option<String> {
    std::fs::read_to_string(stamp_path(root)).ok().map(|s| s.trim().to_string())
}

fn write_stamp(root: &Path, stamp: &str) {
    let _ = std::fs::write(stamp_path(root), stamp);
}

/// Whether a build is needed: forced, no binary, or the stamp changed.
pub fn build_needed(root: &Path, force: bool) -> bool {
    if force {
        return true;
    }
    if binary_candidates(root).iter().any(|c| c.exists()) {
        return read_stamp(root).as_deref() != Some(content_stamp(root).as_str());
    }
    true
}

// ---------------------------------------------------------------------------
// Build + launch
// ---------------------------------------------------------------------------

fn npm_available() -> bool {
    std::process::Command::new("npm")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `npm install` + `npm run dist` in desktop-electron. Returns the build log
/// tail on failure.
pub fn build(root: &Path) -> Result<(), String> {
    let desktop = desktop_dir(root);
    if !desktop.join("package.json").exists() {
        return Err(format!(
            "desktop-electron/ source not found at {}",
            desktop.display()
        ));
    }
    if !npm_available() {
        return Err(
            "npm is not installed or not on PATH; install Node.js to build the desktop app".into(),
        );
    }
    if !desktop.join("node_modules").exists() {
        run_npm(&desktop, &["install", "--no-audit", "--no-fund"])?;
    }
    run_npm(&desktop, &["run", "dist"])?;
    write_stamp(root, &content_stamp(root));
    Ok(())
}

fn run_npm(dir: &Path, args: &[&str]) -> Result<(), String> {
    let output = std::process::Command::new("npm")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("failed to run npm {}: {e}", args.join(" ")))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: String = stderr.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
    Err(format!(
        "npm {} failed ({}):\n{}",
        args.join(" "),
        output.status,
        if tail.is_empty() { "(no stderr)" } else { &tail }
    ))
}

/// Spawn the desktop GUI detached; returns the child PID.
pub fn launch(binary: &Path) -> Result<u32, String> {
    let child = std::process::Command::new(binary)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch {}: {e}", binary.display()))?;
    Ok(child.id())
}

/// Spawn the unpackaged Electron app (`npm start`) in desktop-electron.
pub fn launch_dev(root: &Path) -> Result<u32, String> {
    let desktop = desktop_dir(root);
    if !desktop.join("package.json").exists() {
        return Err(format!(
            "desktop-electron/ source not found at {}",
            desktop.display()
        ));
    }
    let child = std::process::Command::new("npm")
        .arg("start")
        .current_dir(&desktop)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to start desktop dev server: {e}"))?;
    Ok(child.id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_changes_when_source_changes() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("desktop-electron").join("src")).unwrap();
        std::fs::write(dir.join("desktop-electron").join("package.json"), "{}").unwrap();
        std::fs::write(dir.join("desktop-electron").join("src").join("main.ts"), "a").unwrap();
        let first = content_stamp(&dir);
        std::fs::write(dir.join("desktop-electron").join("src").join("main.ts"), "b").unwrap();
        let second = content_stamp(&dir);
        assert_ne!(first, second, "a source edit must change the stamp");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stamp_ignores_node_modules_and_dist() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-stamp2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("desktop-electron").join("src")).unwrap();
        std::fs::create_dir_all(dir.join("desktop-electron").join("node_modules").join("x")).unwrap();
        std::fs::write(dir.join("desktop-electron").join("package.json"), "{}").unwrap();
        std::fs::write(dir.join("desktop-electron").join("src").join("main.ts"), "a").unwrap();
        let first = content_stamp(&dir);
        std::fs::write(dir.join("desktop-electron").join("node_modules").join("x").join("y.js"), "junk").unwrap();
        let second = content_stamp(&dir);
        assert_eq!(first, second, "node_modules must not decide a rebuild");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_needed_without_a_binary() {
        let dir = std::env::temp_dir().join(format!("ulnclaw-bn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(build_needed(&dir, false));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
