use crate::MediaEngineError;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPaths {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl ToolPaths {
    /// Discovers `ffmpeg` and `ffprobe` in priority order:
    /// 1. Explicit `override_dir`
    /// 2. `SNIPMUX_FFMPEG` / `SNIPMUX_FFPROBE` environment variables
    /// 3. Bundled next to the running SnipMux executable
    /// 4. System `PATH`
    /// 5. Common OS installation directories (Windows AppData/WinGet, Linux `/usr/bin`)
    pub fn discover(override_dir: Option<&Path>) -> Result<Self, MediaEngineError> {
        let ffmpeg = find_binary("ffmpeg", "SNIPMUX_FFMPEG", override_dir)
            .ok_or_else(|| MediaEngineError::ToolNotFound("ffmpeg".into()))?;
        let ffprobe = find_binary("ffprobe", "SNIPMUX_FFPROBE", override_dir)
            .ok_or_else(|| MediaEngineError::ToolNotFound("ffprobe".into()))?;
        Ok(Self { ffmpeg, ffprobe })
    }
}

/// Configures a `tokio::process::Command` so Windows GUI runs never flash console windows
/// and child processes are always terminated if their handle is dropped.
pub fn configure_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.kill_on_drop(true);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.is_file()
            && std::fs::metadata(path)
                .map(|m| (m.permissions().mode() & 0o111) != 0)
                .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn find_binary(base: &str, env_key: &str, override_dir: Option<&Path>) -> Option<PathBuf> {
    let file_name = exe_name(base);

    if let Some(dir) = override_dir {
        let candidate = dir.join(&file_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    if let Ok(val) = std::env::var(env_key) {
        let p = PathBuf::from(val);
        if is_executable_file(&p) {
            return Some(p);
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join(&file_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join(&file_name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    for dir in platform_fallback_dirs() {
        let candidate = dir.join(&file_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }

    None
}

fn platform_fallback_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local_app_data);
            dirs.push(base.join("ffmpeg").join("bin"));
            let winget_pkgs = base.join("Microsoft").join("WinGet").join("Packages");
            if let Ok(entries) = std::fs::read_dir(&winget_pkgs) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.contains("ffmpeg")
                        && let Ok(sub) = std::fs::read_dir(entry.path())
                    {
                        for s in sub.flatten() {
                            let bin = s.path().join("bin");
                            if bin.is_dir() {
                                dirs.push(bin);
                            }
                        }
                    }
                }
            }
        }
        dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
    }
    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
    }
    dirs
}
