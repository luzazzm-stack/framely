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

/// An SSD with at least this much free space is preferred for the models folder.
pub const SSD_MIN_FREE_GB: f64 = 100.0;

fn most_free<'a>(disks: impl Iterator<Item = &'a Disk>) -> Option<&'a Disk> {
    disks.max_by(|a, b| a.free_gb.partial_cmp(&b.free_gb).unwrap_or(std::cmp::Ordering::Equal))
}

/// `<drive>:\Framely\models`. The SSD with the most free space wins if it has at least
/// 100 GB free (models run much better from an SSD). Otherwise the drive with the most free space.
/// `disks` only holds NTFS/ReFS fixed drives (see `hardware::disks`).
pub fn default_models_dir(disks: &[Disk]) -> PathBuf {
    let best = most_free(disks.iter().filter(|d| d.ssd && d.free_gb >= SSD_MIN_FREE_GB)).or_else(|| most_free(disks.iter()));
    match best {
        Some(d) => Path::new(&d.mount).join("Framely").join("models"),
        None => app_root().join("models"),
    }
}

/// Does this folder already hold Framely models? A record in `.framely\installed`, or any file in a
/// model sub folder.
pub fn has_models(dir: &Path) -> bool {
    let nonempty = |p: PathBuf| std::fs::read_dir(p).map(|mut r| r.next().is_some()).unwrap_or(false);
    if nonempty(dir.join(".framely").join("installed")) {
        return true;
    }
    ["diffusion_models", "unet", "checkpoints", "text_encoders", "clip", "clip_vision", "vae", "loras"]
        .iter()
        .any(|sub| {
            std::fs::read_dir(dir.join(sub))
                .map(|r| r.flatten().any(|e| e.path().is_file()))
                .unwrap_or(false)
        })
}

/// An existing `<drive>:\Framely\models` that already holds models, on an eligible drive. Several:
/// the one with install records first, then SSD, then most free space.
pub fn existing_models_dir(disks: &[Disk]) -> Option<PathBuf> {
    let mut found: Vec<(bool, &Disk, PathBuf)> = disks
        .iter()
        .map(|d| (d, Path::new(&d.mount).join("Framely").join("models")))
        .filter(|(_, p)| has_models(p))
        .map(|(d, p)| (p.join(".framely").join("installed").is_dir(), d, p))
        .collect();
    found.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.ssd.cmp(&a.1.ssd))
            .then(b.1.free_gb.partial_cmp(&a.1.free_gb).unwrap_or(std::cmp::Ordering::Equal))
    });
    found.into_iter().next().map(|x| x.2)
}

/// The models folder when settings do not name one: keep a folder that already holds models
/// (an update must never lose a user's downloads), else the new SSD-preferred default.
pub fn resolve_models_dir(disks: &[Disk]) -> PathBuf {
    existing_models_dir(disks).unwrap_or_else(|| default_models_dir(disks))
}

/// Write `models_dir` into settings.json (other keys stay), without creating the models folder.
pub fn persist_models_dir_at(file: &Path, models_dir: &str) -> std::io::Result<()> {
    let mut v = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    v["models_dir"] = serde_json::json!(models_dir);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(file, serde_json::to_string_pretty(&v).unwrap_or_default())
}

/// Load settings from disk. Missing file or missing fields fall back to defaults
/// built from the detected hardware (all supported GPUs selected).
/// A missing `models_dir` is resolved once (existing models folder, else the default) and SAVED,
/// so a later change of the default rule can never move the folder by itself.
pub fn load(hw: &Hardware) -> Settings {
    load_at(hw, &settings_path())
}

pub fn load_at(hw: &Hardware, file: &Path) -> Settings {
    let defaults = Settings {
        models_dir: resolve_models_dir(&hw.disks).to_string_lossy().to_string(),
        output_dir: default_output_dir().to_string_lossy().to_string(),
        gpu_indices: hw.gpus.iter().filter(|g| g.supported).map(|g| g.index).collect(),
    };
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(_) => {
            if !file.exists() {
                let _ = persist_models_dir_at(file, &defaults.models_dir);
            }
            return defaults;
        }
    };
    // A damaged file is left alone (not overwritten).
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return defaults;
    };
    let get = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(|s| s.to_string());
    let gpu_indices = match v.get("gpu_indices").and_then(|x| x.as_array()) {
        Some(a) => a.iter().filter_map(|x| x.as_u64()).map(|x| x as u32).collect(),
        None => defaults.gpu_indices.clone(),
    };
    let models_dir = match get("models_dir") {
        Some(d) => d,
        None => {
            let _ = persist_models_dir_at(file, &defaults.models_dir);
            defaults.models_dir.clone()
        }
    };
    Settings {
        models_dir,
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

    fn disk(mount: &str, free: f64, ssd: bool) -> Disk {
        Disk { mount: mount.into(), free_gb: free, total_gb: free * 2.0, ssd }
    }

    #[test]
    fn picks_drive_with_most_free_space() {
        let disks = vec![disk("C:\\", 20.0, false), disk("D:\\", 800.0, false)];
        assert_eq!(default_models_dir(&disks), PathBuf::from("D:\\Framely\\models"));
    }

    #[test]
    fn prefers_ssd_with_100_gb_free_over_bigger_hdd() {
        // The real case: E: is a slow SATA hard disk with more space, D: is an NVMe SSD.
        let disks = vec![disk("C:\\", 30.0, true), disk("D:\\", 400.0, true), disk("E:\\", 1500.0, false)];
        assert_eq!(default_models_dir(&disks), PathBuf::from("D:\\Framely\\models"));
        // Two SSDs: the one with more free space.
        let two = vec![disk("C:\\", 150.0, true), disk("D:\\", 400.0, true), disk("E:\\", 1500.0, false)];
        assert_eq!(default_models_dir(&two), PathBuf::from("D:\\Framely\\models"));
    }

    #[test]
    fn ssd_with_less_than_100_gb_free_falls_back_to_most_free_space() {
        let disks = vec![disk("C:\\", 99.9, true), disk("E:\\", 1500.0, false)];
        assert_eq!(default_models_dir(&disks), PathBuf::from("E:\\Framely\\models"));
        // exactly 100 GB counts
        let ok = vec![disk("C:\\", 100.0, true), disk("E:\\", 1500.0, false)];
        assert_eq!(default_models_dir(&ok), PathBuf::from("C:\\Framely\\models"));
    }

    fn hw_with(disks: Vec<Disk>) -> Hardware {
        Hardware { gpus: vec![], ram_gb: 32.0, disks, os: String::new() }
    }

    /// Two fake NTFS "drives" inside a temp folder: `slow` (bigger, hard disk) and `fast` (SSD).
    fn two_drives(root: &Path) -> (Vec<Disk>, PathBuf, PathBuf) {
        let slow = root.join("E");
        let fast = root.join("D");
        std::fs::create_dir_all(&slow).unwrap();
        std::fs::create_dir_all(&fast).unwrap();
        let disks = vec![
            Disk { mount: fast.to_string_lossy().to_string(), free_gb: 400.0, total_gb: 900.0, ssd: true },
            Disk { mount: slow.to_string_lossy().to_string(), free_gb: 1500.0, total_gb: 2000.0, ssd: false },
        ];
        (disks, fast.join("Framely").join("models"), slow.join("Framely").join("models"))
    }

    #[test]
    fn update_keeps_an_existing_models_folder_and_saves_it() {
        // A 0.1.0 user: models on the big hard disk, settings.json without models_dir.
        let tmp = tempfile::tempdir().unwrap();
        let (disks, fast_models, slow_models) = two_drives(tmp.path());
        std::fs::create_dir_all(slow_models.join(".framely").join("installed")).unwrap();
        std::fs::write(slow_models.join(".framely").join("installed").join("wan.json"), "{}").unwrap();
        let file = tmp.path().join("settings.json");
        std::fs::write(&file, r#"{"output_dir":"X:\\Out","gpu_indices":[0]}"#).unwrap();
        let s = load_at(&hw_with(disks.clone()), &file);
        assert_eq!(PathBuf::from(&s.models_dir), slow_models, "must not jump to the new SSD default");
        assert_eq!(s.output_dir, "X:\\Out");
        // ... and it is saved: a later load keeps it even if the disk list changes.
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved["models_dir"].as_str().unwrap(), slow_models.to_string_lossy());
        assert_eq!(saved["output_dir"], "X:\\Out");
        let s2 = load_at(&hw_with(vec![]), &file);
        assert_eq!(PathBuf::from(&s2.models_dir), slow_models);
        assert!(!fast_models.exists(), "the default folder is not created by load");
    }

    #[test]
    fn model_files_without_records_also_count() {
        let tmp = tempfile::tempdir().unwrap();
        let (disks, _fast, slow_models) = two_drives(tmp.path());
        std::fs::create_dir_all(slow_models.join("diffusion_models")).unwrap();
        std::fs::write(slow_models.join("diffusion_models").join("x.safetensors"), b"x").unwrap();
        assert_eq!(existing_models_dir(&disks), Some(slow_models));
        // empty folders do not count
        let tmp2 = tempfile::tempdir().unwrap();
        let (disks2, _f, slow2) = two_drives(tmp2.path());
        std::fs::create_dir_all(slow2.join("diffusion_models")).unwrap();
        assert_eq!(existing_models_dir(&disks2), None);
    }

    #[test]
    fn new_user_gets_the_ssd_default_and_it_is_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let (disks, fast_models, _slow) = two_drives(tmp.path());
        let file = tmp.path().join("sub").join("settings.json");
        let s = load_at(&hw_with(disks.clone()), &file);
        assert_eq!(PathBuf::from(&s.models_dir), fast_models);
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved["models_dir"].as_str().unwrap(), fast_models.to_string_lossy());
        // Saved path wins over any later change of the rule.
        let mut other = disks;
        other[0].ssd = false;
        assert_eq!(PathBuf::from(load_at(&hw_with(other), &file).models_dir), fast_models);
    }

    #[test]
    fn a_damaged_settings_file_is_not_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let (disks, _f, _s) = two_drives(tmp.path());
        let file = tmp.path().join("settings.json");
        std::fs::write(&file, "{ not json").unwrap();
        let _ = load_at(&hw_with(disks), &file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not json");
    }
}
