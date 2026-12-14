//! Model file downloads: concurrency 2, cancel, resume. Installed state lives in
//! `<models_dir>\.framely\installed\<model_id>.json`.

use crate::catalog::{Catalog, FileSpec, Variant};
use crate::net;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::sync::Semaphore;

pub const MAX_CONCURRENT_FILES: usize = 2;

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

#[derive(Default)]
pub struct DownloadManager {
    sem: Option<Arc<Semaphore>>,
    active: Mutex<HashMap<String, Arc<AtomicBool>>>,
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
        if let Some(flag) = self.active.lock().unwrap().get(model_id) {
            flag.store(true, Ordering::SeqCst);
        }
    }

    pub fn cancel_all(&self) {
        for flag in self.active.lock().unwrap().values() {
            flag.store(true, Ordering::SeqCst);
        }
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
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut a = self.active.lock().unwrap();
            if a.contains_key(model_id) {
                return Err("This model is already downloading.".into());
            }
            a.insert(model_id.to_string(), cancel.clone());
        }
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
                let _permit = sem.acquire().await.ok();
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

/// Delete the model's files (except files another installed model also uses) and its record.
pub fn delete_model(models_dir: &Path, model_id: &str) -> Result<(), String> {
    let Some(marker) = read_marker(models_dir, model_id) else {
        return Ok(());
    };
    let mut shared: std::collections::HashSet<String> = Default::default();
    if let Ok(rd) = std::fs::read_dir(marker_dir(models_dir)) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name == format!("{}.json", sanitize_id(model_id)) {
                continue;
            }
            if let Ok(t) = std::fs::read_to_string(e.path()) {
                if let Ok(m) = serde_json::from_str::<Marker>(&t) {
                    shared.extend(m.files.into_iter().map(|f| f.dest));
                }
            }
        }
    }
    for f in &marker.files {
        if shared.contains(&f.dest) {
            continue;
        }
        let p = safe_dest(models_dir, &f.dest)?;
        let _ = std::fs::remove_file(&p);
        let mut part = p.into_os_string();
        part.push(".part");
        let _ = std::fs::remove_file(PathBuf::from(part));
    }
    std::fs::remove_file(marker_path(models_dir, model_id)).map_err(|e| e.to_string())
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

        delete_model(md, "m1").unwrap();
        assert!(!md.join("diffusion_models/a.safetensors").exists());
        assert!(md.join("vae/shared.safetensors").exists());
        assert_eq!(installed_variant(md, "m1"), None);
        assert_eq!(installed_variant(md, "m2").as_deref(), Some("fp16"));

        // File removed by hand -> no longer "installed".
        std::fs::remove_file(md.join("vae/shared.safetensors")).unwrap();
        assert_eq!(installed_variant(md, "m2"), None);
    }
}
