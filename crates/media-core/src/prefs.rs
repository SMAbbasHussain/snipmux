use crate::subtitle::CaptionStylePreset;
use crate::timeline::CutMode;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_RECENT_FILES: usize = 8;
static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persistent cross-session user preferences stored as lightweight JSON in the platform config directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPreferences {
    pub volume: f32,
    pub muted: bool,
    pub cut_mode: CutMode,
    pub preview_cuts_only: bool,
    pub hw_decode: bool,
    pub hw_encode: bool,
    pub show_timeline_thumbnails: bool,
    pub export_container: String,
    pub caption_style: CaptionStylePreset,
    pub whisper_language: String,
    pub whisper_use_gpu: bool,
    pub filename_template: String,
    pub recent_files: Vec<PathBuf>,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            cut_mode: CutMode::default(),
            preview_cuts_only: false,
            hw_decode: false,
            hw_encode: false,
            show_timeline_thumbnails: true,
            export_container: "mp4".to_string(),
            caption_style: CaptionStylePreset::BroadcastClean,
            whisper_language: "en".to_string(),
            whisper_use_gpu: true,
            filename_template: "{name}_seg{num}_{label}".to_string(),
            recent_files: Vec::new(),
        }
    }
}

/// Platform-standard config directory for SnipMux preferences and crash-recovery autosaves.
pub fn default_config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join("snipmux");
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("snipmux");
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home).join(".config").join("snipmux");
        }
    }
    std::env::temp_dir().join("snipmux_config")
}

pub fn default_prefs_path() -> PathBuf {
    default_config_dir().join("prefs.json")
}

pub fn default_autosave_path() -> PathBuf {
    default_config_dir().join("autosave.snipmux.json")
}

impl AppPreferences {
    pub fn load_default() -> Self {
        Self::load_from(&default_prefs_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let cleaned = raw.trim_start_matches('\u{FEFF}');
        let mut prefs: Self = serde_json::from_str(cleaned).unwrap_or_default();
        prefs.volume = if prefs.volume.is_finite() {
            prefs.volume.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if prefs.export_container.trim().is_empty() {
            prefs.export_container = "mp4".to_string();
        }
        if prefs.filename_template.trim().is_empty() {
            prefs.filename_template = "{name}_seg{num}_{label}".to_string();
        }
        prefs.recent_files.truncate(MAX_RECENT_FILES);
        prefs
    }

    pub fn save_default(&self) -> std::io::Result<()> {
        self.save_to(&default_prefs_path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
        let base_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("prefs.json");
        let tmp = path.with_file_name(format!("{base_name}.{}.{seq}.tmp", std::process::id()));
        if let Err(err) = std::fs::write(&tmp, body.as_bytes()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        if std::fs::rename(&tmp, path).is_err() {
            // Back up existing file before swapping so a transient lock never deletes prefs.
            let bak = path.with_file_name(format!("{base_name}.{}.{seq}.bak", std::process::id()));
            let backed_up = path.exists() && std::fs::rename(path, &bak).is_ok();
            match std::fs::rename(&tmp, path) {
                Ok(()) => {
                    if backed_up {
                        let _ = std::fs::remove_file(&bak);
                    }
                }
                Err(err) => {
                    if backed_up {
                        let _ = std::fs::rename(&bak, path);
                    }
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    /// Inserts `path` at the top of `recent_files`, deduplicating existing entries and capping at `MAX_RECENT_FILES`.
    pub fn record_recent(&mut self, path: PathBuf) {
        if path.as_os_str().is_empty() {
            return;
        }
        self.recent_files.retain(|existing| {
            #[cfg(windows)]
            {
                !paths_eq_windows(existing, &path)
            }
            #[cfg(not(windows))]
            {
                existing != &path
            }
        });
        self.recent_files.insert(0, path);
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    pub fn clear_recent(&mut self) {
        self.recent_files.clear();
    }
}

#[cfg(windows)]
fn paths_eq_windows(a: &Path, b: &Path) -> bool {
    let sa = a.to_string_lossy();
    let sb = b.to_string_lossy();
    if sa.len() != sb.len() {
        return false;
    }
    sa.bytes().zip(sb.bytes()).all(|(ba, bb)| {
        let na = if ba == b'/' {
            b'\\'
        } else {
            ba.to_ascii_lowercase()
        };
        let nb = if bb == b'/' {
            b'\\'
        } else {
            bb.to_ascii_lowercase()
        };
        na == nb
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_preferences_roundtrip_recent_dedup_and_corrupt_fallback() {
        let dir = std::env::temp_dir().join(format!("snipmux_prefs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("prefs.json");

        // Missing file yields defaults.
        let def = AppPreferences::load_from(&path);
        assert_eq!(def.volume, 1.0);
        assert!(def.recent_files.is_empty());

        // Record recents beyond MAX_RECENT_FILES and deduplicate.
        let mut prefs = AppPreferences {
            volume: 0.65,
            muted: true,
            preview_cuts_only: true,
            hw_decode: true,
            export_container: "mkv".into(),
            ..AppPreferences::default()
        };
        for i in 0..12 {
            prefs.record_recent(PathBuf::from(format!("clip_{i}.mp4")));
        }
        assert_eq!(prefs.recent_files.len(), MAX_RECENT_FILES);
        assert_eq!(prefs.recent_files[0], PathBuf::from("clip_11.mp4"));

        // Re-opening an older clip moves it to index 0 without duplicating.
        prefs.record_recent(PathBuf::from("clip_5.mp4"));
        assert_eq!(prefs.recent_files.len(), MAX_RECENT_FILES);
        assert_eq!(prefs.recent_files[0], PathBuf::from("clip_5.mp4"));

        prefs.save_to(&path).unwrap();
        let reloaded = AppPreferences::load_from(&path);
        assert_eq!(reloaded, prefs);

        // Corrupt JSON falls back gracefully to defaults without panicking.
        std::fs::write(&path, b"{ not valid json").unwrap();
        let fallback = AppPreferences::load_from(&path);
        assert_eq!(fallback.volume, 1.0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
