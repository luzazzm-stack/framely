//! Settings and folder layout.
//!
//! %LOCALAPPDATA%\Framely\{engine, logs, tmp, settings.json}
//! Env `FRAMELY_HOME` overrides the root (used by tests and dev).

use crate::hardware::{Disk, Hardware};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Settings {
    pub models_dir: String,
    pub output_dir: String,
    #[serde(default)]
    pub gpu_indices: Vec<u32>,
}

pub fn app_root() -> PathBuf {
    if let Ok(p) = std::env::var("FRAMELY_HOME") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(p) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(p).join("Framely");
    }
    std::env::temp_dir().join("Framely")
}

pub fn engine_dir() -> PathBuf {
    app_root().join("engine")
}
pub fn logs_dir() -> PathBuf {
    app_root().join("logs")
}
pub fn tmp_dir() -> PathBuf {
    app_root().join("tmp")
}
pub fn settings_path() -> PathBuf {
    app_root().join("settings.json")
}

pub fn default_output_dir() -> PathBuf {
    let base = std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("Videos").join("Framely")
}

/// `<drive with most free space>:\Framely\models`.
pub fn default_models_dir(disks: &[Disk]) -> PathBuf {
    let best = disks
        .iter()
        .max_by(|a, b| a.free_gb.partial_cmp(&b.free_gb).unwrap_or(std::cmp::Ordering::Equal));
    match best {
        Some(d) => Path::new(&d.mount).join("Framely").join("models"),
        None => app_root().join("models"),
    }
}

/// Load settings from disk. Missing file or missing fields fall back to defaults
/// built from the detected hardware (all supported GPUs selected).
pub fn load(hw: &Hardware) -> Settings {
    let defaults = Settings {
        models_dir: default_models_dir(&hw.disks).to_string_lossy().to_string(),
        output_dir: default_output_dir().to_string_lossy().to_string(),
        gpu_indices: hw.gpus.iter().filter(|g| g.supported).map(|g| g.index).collect(),
    };
    let Ok(text) = std::fs::read_to_string(settings_path()) else {
        return defaults;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return defaults;
    };
    let get = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());
    let gpu_indices = match v.get("gpu_indices").and_then(|x| x.as_array()) {
        Some(a) => a.iter().filter_map(|x| x.as_u64()).map(|x| x as u32).collect(),
        None => defaults.gpu_indices.clone(),
    };
    Settings {
        models_dir: get("models_dir").unwrap_or(defaults.models_dir),
        output_dir: get("output_dir").unwrap_or(defaults.output_dir),
        gpu_indices,
    }
}

pub fn save(s: &Settings) -> Result<(), String> {
    if s.models_dir.trim().is_empty() || s.output_dir.trim().is_empty() {
        return Err("models_dir and output_dir must not be empty".into());
    }
    std::fs::create_dir_all(app_root()).map_err(|e| format!("cannot create app folder: {e}"))?;
    // Make sure the user-picked folders exist (and are writable) now, not at first download.
    std::fs::create_dir_all(&s.models_dir).map_err(|e| format!("cannot create models folder: {e}"))?;
    std::fs::create_dir_all(&s.output_dir).map_err(|e| format!("cannot create output folder: {e}"))?;
    let text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(settings_path(), text).map_err(|e| format!("cannot save settings: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_drive_with_most_free_space() {
        let disks = vec![
            Disk { mount: "C:\\".into(), free_gb: 20.0, total_gb: 200.0 },
            Disk { mount: "D:\\".into(), free_gb: 800.0, total_gb: 1000.0 },
        ];
        assert_eq!(default_models_dir(&disks), PathBuf::from("D:\\Framely\\models"));
    }
}
