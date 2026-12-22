//! Model file downloads: concurrency 2, cancel, resume. Installed state lives in
//! `<models_dir>\.framely\installed\<model_id>.json`.

use crate::catalog::{Catalog, FileSpec, Variant};
use crate::hardware;
use crate::net;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::Semaphore;

pub const MAX_CONCURRENT_FILES: usize = 2;
/// Left free on the models drive: Windows (paging file) and other apps must keep working.
pub const DISK_RESERVE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone)]
struct Marker {
    variant_id: String,
    files: Vec<MarkerFile>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
struct MarkerFile {
    dest: String,
    #[serde(default)]
    size: u64,
}

fn marker_dir(models_dir: &Path) -> PathBuf {
    models_dir.join(".framely").join("installed")
}

fn marker_path(models_dir: &Path, model_id: &str) -> PathBuf {
    marker_dir(models_dir).join(format!("{}.json", sanitize_id(model_id)))
}

fn sanitize_id(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect()
}

fn read_marker(models_dir: &Path, model_id: &str) -> Option<Marker> {
    let t = std::fs::read_to_string(marker_path(models_dir, model_id)).ok()?;
    serde_json::from_str(&t).ok()
}

/// Every file of this version is on disk with the size the catalog gives. False for an installed
/// model after the catalog changed one of its files.
pub fn files_present(models_dir: &Path, variant: &Variant) -> bool {
    variant.files.iter().all(|f| {
        std::fs::metadata(models_dir.join(&f.dest)).is_ok_and(|m| f.size == 0 || m.len() == f.size)
    })
}

/// The variant that is installed for this model, only if all its files are still on disk.
pub fn installed_variant(models_dir: &Path, model_id: &str) -> Option<String> {
    let m = read_marker(models_dir, model_id)?;
    for f in &m.files {
        let meta = std::fs::metadata(models_dir.join(&f.dest)).ok()?;
        if f.size > 0 && meta.len() != f.size {
            return None;
        }
    }
    Some(m.variant_id)
}

/// Reject absolute paths and `..` in catalog file destinations.
pub fn safe_dest(models_dir: &Path, dest: &str) -> Result<PathBuf, String> {
    let p = Path::new(dest);
    // has_root catches `/x` and `\\x`, which Path::join would treat as a new root on Windows.
    let bad = p.is_absolute()
        || p.has_root()
        || dest.contains(':')
        || p.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::Prefix(_)));
    if bad || dest.trim().is_empty() {
        return Err(format!("unsafe file path in catalog: {dest}"));
    }
    Ok(models_dir.join(p))
}

/// One key per file on disk (Windows paths ignore case).
fn file_key(dest: &str) -> String {
    dest.replace('\\', "/").to_lowercase()
}

/// Bytes these downloads still have to write: whole files that are there and the part files count.
pub fn remaining_bytes<'a>(downloads: impl Iterator<Item = (&'a Path, &'a FileSpec)>) -> u64 {
    let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let mut per_file: HashMap<String, u64> = HashMap::new();
    for (models_dir, f) in downloads {
        let dest = models_dir.join(&f.dest);
        let left = if f.size > 0 && len(&dest) == f.size { 0 } else { f.size.saturating_sub(len(&net::part_path(&dest))) };
        // Two models that share a file write it once.
        per_file.insert(file_key(&dest.to_string_lossy()), left);
    }
    per_file.values().sum()
}

pub fn check_space(needed: u64, free: u64) -> Result<(), String> {
    if needed == 0 || needed.saturating_add(DISK_RESERVE_BYTES) <= free {
        return Ok(());
    }
    let gb = |b: u64| b as f64 / crate::util::GIB;
    Err(format!(
        "Not enough free space on the drive of your models folder: {:.1} GB still to download (with downloads already running), {:.1} GB free, and Framely leaves {:.0} GB free for Windows. Free some space or choose another models folder in Settings.",
        gb(needed),
        gb(free),
        gb(DISK_RESERVE_BYTES)
    ))
}

struct Active {
    cancel: Arc<AtomicBool>,
    models_dir: PathBuf,
    files: Vec<FileSpec>,
}

#[derive(Default)]
pub struct DownloadManager {
    sem: Option<Arc<Semaphore>>,
    active: Mutex<HashMap<String, Active>>,
}

impl DownloadManager {
    pub fn new() -> Self {
        Self {
            sem: Some(Arc::new(Semaphore::new(MAX_CONCURRENT_FILES))),
            active: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_active(&self, model_id: &str) -> bool {
        self.active.lock().unwrap().contains_key(model_id)
    }

    pub fn cancel(&self, model_id: &str) {
        if let Some(a) = self.active.lock().unwrap().get(model_id) {
            a.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn cancel_all(&self) {
        for a in self.active.lock().unwrap().values() {
            a.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Mark a download as running, if it is not already and it fits on the drive.
    fn register(
        &self,
        model_id: &str,
        models_dir: &Path,
        files: &[FileSpec],
        free: Option<u64>,
    ) -> Result<Arc<AtomicBool>, String> {
        let mut active = self.active.lock().unwrap();
        if active.contains_key(model_id) {
            return Err("This model is already downloading.".into());
        }
        let drive = hardware::drive_letter(models_dir);
        let running = active
            .values()
            .filter(|a| a.models_dir == models_dir || (drive.is_some() && hardware::drive_letter(&a.models_dir) == drive))
            .flat_map(|a| a.files.iter().map(move |f| (a.models_dir.as_path(), f)));
        if let Some(free) = free {
            check_space(remaining_bytes(running.chain(files.iter().map(|f| (models_dir, f)))), free)?;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        active.insert(
            model_id.to_string(),
            Active { cancel: cancel.clone(), models_dir: models_dir.to_path_buf(), files: files.to_vec() },
        );
        Ok(cancel)
    }

    /// Remove a model's files (see `delete_files`), never a file that a running download uses.
    /// The lock is held meanwhile, so no download can start between the check and the delete.
    pub fn delete_model(&self, models_dir: &Path, model_id: &str, catalog_files: &[String]) -> Result<(), String> {
        let active = self.active.lock().unwrap();
        if active.contains_key(model_id) {
            return Err("This model is downloading. Cancel the download first.".into());
        }
        let in_use: HashSet<String> =
            active.values().flat_map(|a| a.files.iter().map(|f| file_key(&f.dest))).collect();
        delete_files(models_dir, model_id, catalog_files, in_use)
    }

    /// Validate, then download in the background. Events: download-progress / download-done / download-error.
    pub fn install(
        self: &Arc<Self>,
        app: AppHandle,
        client: reqwest::Client,
        catalog: &Catalog,
        models_dir: PathBuf,
        model_id: &str,
        variant_id: &str,
    ) -> Result<(), String> {
        let model = catalog
            .models
            .iter()
            .find(|m| m.id == model_id)
            .ok_or_else(|| format!("Unknown model: {model_id}"))?;
        let variant: Variant = model
            .variants
            .iter()
            .find(|v| v.id == variant_id)
            .cloned()
            .ok_or_else(|| format!("Unknown variant {variant_id} for {model_id}"))?;
        if variant.files.is_empty() {
            return Err("This version has no files to download.".into());
        }
        for f in &variant.files {
            safe_dest(&models_dir, &f.dest)?;
        }
        let cancel = self.register(model_id, &models_dir, &variant.files, hardware::free_bytes(&models_dir))?;
        let this = self.clone();
        let model_id = model_id.to_string();
        tokio::spawn(async move {
            let res = this
                .run(&app, &client, &models_dir, &model_id, &variant, cancel.clone())
                .await;
            this.active.lock().unwrap().remove(&model_id);
            match res {
                Ok(()) => {
                    let _ = app.emit("download-done", json!({ "model_id": model_id }));
                }
                Err(msg) => {
                    let cancelled = msg == net::CANCELLED;
                    let _ = app.emit(
                        "download-error",
                        json!({ "model_id": model_id, "message": if cancelled { "Download cancelled. Progress is kept, you can resume.".to_string() } else { msg }, "cancelled": cancelled }),
                    );
                }
            }
        });
        Ok(())
    }

    async fn run(
        &self,
        app: &AppHandle,
        client: &reqwest::Client,
        models_dir: &Path,
        model_id: &str,
        variant: &Variant,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), String> {
        let sem = self.sem.clone().ok_or("download manager not ready")?;
        let n = variant.files.len();
        let done: Arc<Vec<AtomicU64>> = Arc::new((0..n).map(|_| AtomicU64::new(0)).collect());
        let totals: Arc<Vec<AtomicU64>> =
            Arc::new(variant.files.iter().map(|f| AtomicU64::new(f.size)).collect());
        let tracker = Arc::new(Mutex::new(SpeedTracker::new()));
        let first_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let futs = variant.files.iter().enumerate().map(|(i, f)| {
            let sem = sem.clone();
            let cancel = cancel.clone();
            let done = done.clone();
            let totals = totals.clone();
            let tracker = tracker.clone();
            let first_error = first_error.clone();
            let app = app.clone();
            let model_id = model_id.to_string();
            let dest = models_dir.join(&f.dest);
            let f: FileSpec = f.clone();
            async move {
                // A download waiting for its turn must also react to Cancel (and keep its place).
                let acquire = sem.acquire();
                tokio::pin!(acquire);
                let _permit = loop {
                    if cancel.load(Ordering::SeqCst) {
                        return;
                    }
                    tokio::select! {
                        p = &mut acquire => break p.ok(),
                        _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                    }
                };
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let res = net::download_file(
                    client,
                    &f.url,
                    &dest,
                    if f.sha256.is_empty() { None } else { Some(f.sha256.as_str()) },
                    if f.size == 0 { None } else { Some(f.size) },
                    &cancel,
                    |d, t| {
                        done[i].store(d, Ordering::Relaxed);
                        if let Some(t) = t {
                            totals[i].store(t, Ordering::Relaxed);
                        }
                        let bytes: u64 = done.iter().map(|x| x.load(Ordering::Relaxed)).sum();
                        let total: u64 = totals.iter().map(|x| x.load(Ordering::Relaxed)).sum();
                        let mut tr = tracker.lock().unwrap();
                        if let Some((speed, eta)) = tr.sample(bytes, total) {
                            let _ = app.emit(
                                "download-progress",
                                json!({
                                    "model_id": model_id, "bytes": bytes, "total": total,
                                    "speed_bps": speed, "eta_s": eta
                                }),
                            );
                        }
                    },
                )
                .await;
                if let Err(e) = res {
                    let mut fe = first_error.lock().unwrap();
                    if fe.is_none() && !net::is_cancelled(&e) {
                        *fe = Some(format!("{}: {e}", f.dest));
                    }
                    // Stop the sibling files.
                    cancel.store(true, Ordering::SeqCst);
                }
            }
        });
        join_all(futs).await;

        if let Some(e) = first_error.lock().unwrap().clone() {
            return Err(e);
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(net::CANCELLED.to_string());
        }
        // Final 100% tick.
        let total: u64 = totals.iter().map(|x| x.load(Ordering::Relaxed)).sum();
        let _ = app.emit(
            "download-progress",
            json!({ "model_id": model_id, "bytes": total, "total": total, "speed_bps": 0, "eta_s": 0 }),
        );
        write_marker(models_dir, model_id, variant)
    }
}

fn write_marker(models_dir: &Path, model_id: &str, variant: &Variant) -> Result<(), String> {
    let marker = Marker {
        variant_id: variant.id.clone(),
        files: variant
            .files
            .iter()
            .map(|f| MarkerFile { dest: f.dest.clone(), size: f.size })
            .collect(),
    };
    std::fs::create_dir_all(marker_dir(models_dir)).map_err(|e| e.to_string())?;
    std::fs::write(
        marker_path(models_dir, model_id),
        serde_json::to_string_pretty(&marker).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("cannot save install record: {e}"))
}

/// Delete the model's files and its record. An installed model: the files in its record, and any half
/// downloaded (`.part`) file of this model. No record (cancelled or failed download): what there is of
/// `catalog_files`, the model's files in the catalog.
/// Files of another installed model, and `in_use` (running downloads), are kept.
fn delete_files(
    models_dir: &Path,
    model_id: &str,
    catalog_files: &[String],
    in_use: HashSet<String>,
) -> Result<(), String> {
    let marker = read_marker(models_dir, model_id);
    let files: Vec<String> = match &marker {
        Some(m) => m.files.iter().map(|f| f.dest.clone()).collect(),
        None => catalog_files.to_vec(),
    };
    let mut shared = in_use;
    if let Ok(rd) = std::fs::read_dir(marker_dir(models_dir)) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == format!("{}.json", sanitize_id(model_id)) {
                continue;
            }
            if let Ok(t) = std::fs::read_to_string(e.path()) {
                if let Ok(m) = serde_json::from_str::<Marker>(&t) {
                    shared.extend(m.files.into_iter().map(|f| file_key(&f.dest)));
                }
            }
        }
    }
    for f in &files {
        if shared.contains(&file_key(f)) {
            continue;
        }
        let _ = std::fs::remove_file(safe_dest(models_dir, f)?);
    }
    // Half downloads are never part of an install (e.g. a cancelled update), so all of them can go.
    for f in files.iter().chain(catalog_files) {
        if shared.contains(&file_key(f)) {
            continue;
        }
        let p = safe_dest(models_dir, f)?;
        let _ = std::fs::remove_file(net::part_path(&p));
        let _ = std::fs::remove_file(net::part_meta_path(&p));
    }
    match marker {
        Some(_) => std::fs::remove_file(marker_path(models_dir, model_id)).map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

/// Throttles progress events (every 300 ms) and smooths the speed.
struct SpeedTracker {
    last: Instant,
    last_bytes: u64,
    speed: f64,
    first: bool,
}

impl SpeedTracker {
    fn new() -> Self {
        Self { last: Instant::now(), last_bytes: 0, speed: 0.0, first: true }
    }

    /// Returns Some((speed_bps, eta_s)) when an event should be sent.
    fn sample(&mut self, bytes: u64, total: u64) -> Option<(u64, u64)> {
        let now = Instant::now();
        let dt = now.duration_since(self.last);
        if !self.first && dt < Duration::from_millis(300) {
            return None;
        }
        if self.first {
            self.first = false;
            self.last = now;
            self.last_bytes = bytes;
            return Some((0, 0));
        }
        let inst = bytes.saturating_sub(self.last_bytes) as f64 / dt.as_secs_f64().max(0.001);
        self.speed = if self.speed == 0.0 { inst } else { self.speed * 0.7 + inst * 0.3 };
        self.last = now;
        self.last_bytes = bytes;
        let eta = if self.speed > 1.0 { (total.saturating_sub(bytes) as f64 / self.speed) as u64 } else { 0 };
        Some((self.speed as u64, eta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant() -> Variant {
        Variant {
            id: "fp16".into(),
            label: "fp16".into(),
            min_vram_gb: 8.0,
            rec_vram_gb: 12.0,
            min_ram_gb: 16.0,
            rec_ram_gb: 32.0,
            files: vec![
                FileSpec { url: "u".into(), dest: "diffusion_models/a.safetensors".into(), size: 3, sha256: "".into() },
                FileSpec { url: "u".into(), dest: "vae/shared.safetensors".into(), size: 2, sha256: "".into() },
            ],
            workflow: Default::default(),
            defaults: serde_json::Value::Null,
            extra: Default::default(),
        }
    }

    #[test]
    fn dest_must_stay_inside_models_dir() {
        let d = Path::new("D:\\models");
        assert!(safe_dest(d, "vae/x.safetensors").is_ok());
        assert!(safe_dest(d, "../x").is_err());
        assert!(safe_dest(d, "C:\\Windows\\x").is_err());
        assert!(safe_dest(d, "/abs").is_err());
    }

    #[test]
    fn marker_install_and_delete_keep_shared_files() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path();
        let v = variant();
        for f in &v.files {
            let p = md.join(&f.dest);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![0u8; f.size as usize]).unwrap();
        }
        assert_eq!(installed_variant(md, "m1"), None);
        write_marker(md, "m1", &v).unwrap();
        assert_eq!(installed_variant(md, "m1").as_deref(), Some("fp16"));

        // Second model shares the VAE.
        let mut v2 = variant();
        v2.files = vec![v.files[1].clone()];
        write_marker(md, "m2", &v2).unwrap();

        DownloadManager::new().delete_model(md, "m1", &[]).unwrap();
        assert!(!md.join("diffusion_models/a.safetensors").exists());
        assert!(md.join("vae/shared.safetensors").exists());
        assert_eq!(installed_variant(md, "m1"), None);
        assert_eq!(installed_variant(md, "m2").as_deref(), Some("fp16"));

        // File removed by hand -> no longer "installed".
        std::fs::remove_file(md.join("vae/shared.safetensors")).unwrap();
        assert_eq!(installed_variant(md, "m2"), None);
    }

    fn put(md: &Path, rel: &str, len: usize) {
        let p = md.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![0u8; len]).unwrap();
    }

    fn files(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn removing_a_model_keeps_what_a_running_download_uses() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path();
        let v = variant();
        put(md, "diffusion_models/a.safetensors", 3);
        put(md, "vae/shared.safetensors", 2);
        write_marker(md, "wan-5b", &v).unwrap();
        // Another model is downloading and already has the shared file.
        let dm = DownloadManager::new();
        dm.register("wan-a14b", md, &v.files[1..], None).unwrap();
        dm.delete_model(md, "wan-5b", &[]).unwrap();
        assert!(!md.join("diffusion_models/a.safetensors").exists());
        assert!(md.join("vae/shared.safetensors").exists(), "the running download needs it");
        // The downloading model itself cannot be removed.
        assert!(dm.delete_model(md, "wan-a14b", &[]).unwrap_err().contains("downloading"));
    }

    #[test]
    fn a_cancelled_download_can_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path();
        // Installed model with a shared file; a second model was cancelled half way.
        let mut installed = variant();
        installed.files.remove(0);
        put(md, "vae/shared.safetensors", 2);
        write_marker(md, "small", &installed).unwrap();
        put(md, "diffusion_models/done.safetensors", 9);
        put(md, "diffusion_models/half.safetensors.part", 5);
        put(md, "diffusion_models/half.safetensors.part.meta", 1);
        put(md, "text_encoders/busy.safetensors.part", 4);
        put(md, "checkpoints/unrelated.safetensors", 4);
        let dm = DownloadManager::new();
        let busy = FileSpec { url: "u".into(), dest: "text_encoders/busy.safetensors".into(), size: 8, sha256: "".into() };
        dm.register("other", md, &[busy], None).unwrap();
        let catalog = files(&[
            "diffusion_models/done.safetensors",
            "diffusion_models/half.safetensors",
            "VAE/shared.safetensors",
            "text_encoders/busy.safetensors",
        ]);
        dm.delete_model(md, "big", &catalog).unwrap();
        for gone in ["diffusion_models/done.safetensors", "diffusion_models/half.safetensors.part", "diffusion_models/half.safetensors.part.meta"] {
            assert!(!md.join(gone).exists(), "{gone}");
        }
        for kept in ["vae/shared.safetensors", "text_encoders/busy.safetensors.part", "checkpoints/unrelated.safetensors"] {
            assert!(md.join(kept).exists(), "{kept}");
        }
        assert_eq!(installed_variant(md, "small").as_deref(), Some("fp16"));
        // A catalog path outside the models folder is refused.
        assert!(dm.delete_model(md, "bad", &files(&["../x"])).is_err());
    }

    #[test]
    fn removing_an_installed_model_also_removes_a_cancelled_update() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path();
        let v = variant();
        put(md, "diffusion_models/a.safetensors", 3);
        put(md, "vae/shared.safetensors", 2);
        write_marker(md, "m1", &v).unwrap();
        put(md, "diffusion_models/a_v2.safetensors.part", 5);
        // A complete file that is not in the record is not Framely's to delete here.
        put(md, "diffusion_models/other_version.safetensors", 4);
        let catalog = files(&["diffusion_models/a_v2.safetensors", "diffusion_models/other_version.safetensors"]);
        DownloadManager::new().delete_model(md, "m1", &catalog).unwrap();
        assert!(!md.join("diffusion_models/a_v2.safetensors.part").exists());
        assert!(!md.join("diffusion_models/a.safetensors").exists());
        assert!(md.join("diffusion_models/other_version.safetensors").exists());
    }

    #[test]
    fn download_is_refused_when_it_does_not_fit() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path();
        let gib = 1024 * 1024 * 1024;
        let spec = |dest: &str, size: u64| FileSpec { url: "u".into(), dest: dest.into(), size, sha256: "".into() };
        let dm = DownloadManager::new();
        let err = dm.register("h3", md, &[spec("d/a", 37 * gib)], Some(20 * gib)).unwrap_err();
        assert!(err.contains("Not enough free space"), "{err}");
        assert!(!dm.is_active("h3"), "a refused download is not left as running");
        // The reserve counts: 16 GB into 20 GB free leaves less than 5 GB.
        assert!(dm.register("x", md, &[spec("d/x", 16 * gib)], Some(20 * gib)).is_err());
        // A running download's missing bytes count too, a file both share only once.
        dm.register("one", md, &[spec("d/one", 10 * gib), spec("d/shared", 4 * gib)], Some(30 * gib)).unwrap();
        assert!(dm.register("two", md, &[spec("d/two", 12 * gib)], Some(30 * gib)).is_err());
        dm.register("three", md, &[spec("d/shared", 4 * gib), spec("d/three", gib)], Some(30 * gib)).unwrap();
    }

    #[test]
    fn bytes_already_on_disk_are_not_needed_again() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path();
        put(md, "d/whole", 100);
        put(md, "d/half.part", 60);
        let spec = |dest: &str| FileSpec { url: "u".into(), dest: dest.into(), size: 100, sha256: "".into() };
        let all = [spec("d/whole"), spec("d/half"), spec("d/none")];
        assert_eq!(remaining_bytes(all.iter().map(|f| (md, f))), 40 + 100);
        assert!(check_space(0, 0).is_ok(), "nothing to write is never refused");
    }

    #[test]
    fn a_changed_catalog_file_means_the_install_is_outdated() {
        let dir = tempfile::tempdir().unwrap();
        let md = dir.path();
        let mut v = variant();
        put(md, "diffusion_models/a.safetensors", 3);
        put(md, "vae/shared.safetensors", 2);
        assert!(files_present(md, &v));
        v.files[0].dest = "diffusion_models/a_v2.safetensors".into();
        assert!(!files_present(md, &v));
        v = variant();
        v.files[1].size = 7;
        assert!(!files_present(md, &v));
    }
}
