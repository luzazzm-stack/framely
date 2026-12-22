//! Tauri commands = the IPC contract in SPEC.md. Each one is a thin wrapper over a module.

use crate::catalog::{self, Catalog};
use crate::downloads::{self, DownloadManager};
use crate::engine::{self, EngineManager, EngineStatus};
use crate::gallery::{self, GalleryItem};
use crate::hardware::{self, Hardware};
use crate::jobs::{self, Job, JobManager};
use crate::runner::Runner;
use crate::settings::{self, Settings};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, State};

pub struct AppState {
    pub client: reqwest::Client,
    pub engine: Arc<EngineManager>,
    pub runner: Runner,
    pub downloads: Arc<DownloadManager>,
    pub jobs: Arc<JobManager>,
    /// Last loaded catalog (remote or bundled), so install/generate do not hit the network again.
    pub catalog: Mutex<Option<(Catalog, &'static str)>>,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            client: crate::net::http_client(),
            engine: Arc::new(EngineManager::default()),
            runner: Runner::new(),
            downloads: Arc::new(DownloadManager::new()),
            jobs: Arc::new(JobManager::new()),
            catalog: Mutex::new(None),
        }
    }

    async fn catalog(&self, refresh: bool) -> Result<(Catalog, &'static str), String> {
        if !refresh {
            if let Some(c) = self.catalog.lock().unwrap().clone() {
                return Ok(c);
            }
        }
        let loaded = catalog::load(&self.client).await?;
        *self.catalog.lock().unwrap() = Some(loaded.clone());
        Ok(loaded)
    }
}

async fn detect() -> Result<Hardware, String> {
    tokio::task::spawn_blocking(hardware::detect).await.map_err(|e| e.to_string())
}

async fn load_settings() -> Result<Settings, String> {
    tokio::task::spawn_blocking(|| settings::load(&hardware::detect()))
        .await
        .map_err(|e| e.to_string())
}

/// Let the webview show thumbnails from the output folder (asset protocol).
pub fn allow_asset_dirs(app: &AppHandle, s: &Settings) {
    // Static scope in tauri.conf.json covers the user profile; the chosen folders may be on any drive.
    for dir in [&s.output_dir, &s.models_dir] {
        let _ = std::fs::create_dir_all(dir);
        let _ = app.asset_protocol_scope().allow_directory(PathBuf::from(dir), true);
    }
}

#[tauri::command]
pub async fn get_hardware() -> Result<Hardware, String> {
    detect().await
}

#[tauri::command]
pub async fn get_settings() -> Result<Settings, String> {
    load_settings().await
}

#[tauri::command]
pub async fn save_settings(app: AppHandle, settings: Settings) -> Result<(), String> {
    let s = settings.clone();
    tokio::task::spawn_blocking(move || settings::save(&s)).await.map_err(|e| e.to_string())??;
    allow_asset_dirs(&app, &settings);
    Ok(())
}

#[tauri::command]
pub async fn get_engine_status(state: State<'_, AppState>) -> Result<EngineStatus, String> {
    let hw = detect().await?;
    let s = load_settings().await?;
    let plan = engine::plan_from_gpus(&hw.gpus, &s.gpu_indices);
    Ok(state.engine.status(&settings::engine_dir(), plan.as_ref().map_err(|e| e.as_str())))
}

#[tauri::command]
pub async fn install_engine(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let hw = detect().await?;
    let s = load_settings().await?;
    let plan = engine::plan_from_gpus(&hw.gpus, &s.gpu_indices)?;
    // Setup replaces files that a running engine holds open (another card = another PyTorch).
    if !state.engine.is_running() && !state.engine.status(&settings::engine_dir(), Ok(&plan)).installed {
        if state.jobs.any_running() {
            return Err("A video is being made. Wait for it (or press Stop), then run the setup.".into());
        }
        state.runner.stop_all(Some(&app));
    }
    state.engine.start_install(app, state.client.clone(), plan)
}

#[tauri::command]
pub async fn get_catalog(state: State<'_, AppState>) -> Result<Value, String> {
    let (cat, source) = state.catalog(true).await?;
    let hw = detect().await?;
    let s = load_settings().await?;
    let models_dir = PathBuf::from(&s.models_dir);
    let ssd = hardware::path_on_ssd(&hw.disks, &models_dir);
    // The model's fit and version: only the cards that will run it. With no usable card at all, every
    // card, so the reason can say what is wrong with each.
    let mut in_use = match engine::plan_from_gpus(&hw.gpus, &s.gpu_indices) {
        Ok(plan) => engine::engine_gpus(&hw.gpus, &s.gpu_indices, &plan.backend),
        Err(_) => Vec::new(),
    };
    if in_use.is_empty() {
        in_use = hw.gpus.clone();
    }
    tokio::task::spawn_blocking(move || catalog::annotate(&cat, &hw.gpus, &in_use, hw.ram_gb, &models_dir, ssd, source))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn install_model(
    app: AppHandle,
    state: State<'_, AppState>,
    model_id: String,
    variant_id: String,
) -> Result<(), String> {
    let (cat, _) = state.catalog(false).await?;
    let s = load_settings().await?;
    state
        .downloads
        .install(app, state.client.clone(), &cat, PathBuf::from(&s.models_dir), &model_id, &variant_id)
}

#[tauri::command]
pub async fn cancel_download(state: State<'_, AppState>, model_id: String) -> Result<(), String> {
    state.downloads.cancel(&model_id);
    Ok(())
}

/// Remove an installed model, or what a cancelled or failed download left of one.
#[tauri::command]
pub async fn delete_model(state: State<'_, AppState>, model_id: String) -> Result<(), String> {
    let s = load_settings().await?;
    let (cat, _) = state.catalog(false).await?;
    let files: Vec<String> = cat
        .models
        .iter()
        .filter(|m| m.id == model_id)
        .flat_map(|m| m.variants.iter().flat_map(|v| v.files.iter().map(|f| f.dest.clone())))
        .collect();
    let downloads = state.downloads.clone();
    tokio::task::spawn_blocking(move || downloads.delete_model(&PathBuf::from(&s.models_dir), &model_id, &files))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn start_engines(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let hw = detect().await?;
    let s = load_settings().await?;
    let plan = engine::plan_from_gpus(&hw.gpus, &s.gpu_indices)?;
    let status = state.engine.status(&settings::engine_dir(), Ok(&plan));
    if !status.installed {
        return Err("The engine is not installed yet. Finish the setup first.".into());
    }
    let chosen = engine::engine_gpus(&hw.gpus, &s.gpu_indices, &plan.backend);
    state.runner.start(&app, &chosen, &s.models_dir)
}

#[tauri::command]
pub async fn stop_engines(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    state.runner.stop_all(Some(&app));
    Ok(())
}

#[tauri::command]
pub async fn generate(app: AppHandle, state: State<'_, AppState>, job: Job) -> Result<String, String> {
    let (cat, source) = state.catalog(false).await?;
    let s = load_settings().await?;
    let model = cat
        .models
        .iter()
        .find(|m| m.id == job.model_id)
        .cloned()
        .ok_or_else(|| format!("Unknown model: {}", job.model_id))?;
    let hw = detect().await?;
    let models_dir = PathBuf::from(&s.models_dir);
    let installed = downloads::installed_variant(&models_dir, &model.id)
        .ok_or_else(|| format!("{} is not downloaded yet.", model.name))?;
    let variant = model
        .variants
        .iter()
        .find(|v| v.id == installed)
        .cloned()
        .ok_or_else(|| "The downloaded version is no longer in the catalog. Download it again.".to_string())?;
    // The catalog's workflow loads the catalog's files.
    if !downloads::files_present(&models_dir, &variant) {
        return Err(format!("{} has been updated. Open Models and press Install to download the new files.", model.name));
    }
    // 1. Everything that needs no engine is checked first: a bad job must never restart a ready engine.
    let prepared = jobs::prepare_job(&state.client, &model, &variant, &job, source == "remote").await?;
    // 2. This GPU must be allowed to run the engine (same rules as start_engines).
    let plan = engine::plan_from_gpus(&hw.gpus, &s.gpu_indices)?;
    if !state.engine.status(&settings::engine_dir(), Ok(&plan)).installed {
        return Err("The engine is not installed yet. Finish the setup first.".into());
    }
    let gpu = engine::engine_gpus(&hw.gpus, &s.gpu_indices, &plan.backend)
        .into_iter()
        .find(|g| g.index == job.gpu_index)
        .ok_or_else(|| {
            format!("GPU {} cannot be used. Pick a supported GPU that is selected in Settings.", job.gpu_index + 1)
        })?;
    // 3. Reserve the GPU until the job is registered, so two starts cannot switch its engine at once.
    let _gpu_guard = state.jobs.lock_gpu(gpu.index).await;
    // Low-memory mode: the model needs more RAM than the PC has, but the models folder is on an SSD.
    // Then this GPU's engine must run with the low-memory flags (and without them for normal models).
    let ssd = hardware::path_on_ssd(&hw.disks, &models_dir);
    let low_memory = catalog::variant_low_memory(&variant, &gpu, hw.ram_gb, ssd);
    if !state.runner.is_mode(gpu.index, low_memory, &s.models_dir) && state.jobs.running_on(gpu.index) {
        return Err(
            "A video is still being made on this GPU. This one needs the engine restarted (another mode or models folder), so wait until the first one is done."
                .into(),
        );
    }
    let engine = state.runner.ensure_mode(&app, &gpu, &s.models_dir, low_memory).await?;
    state
        .jobs
        .start(app, state.client.clone(), state.runner.clone(), engine, model, s, job, prepared)
        .await
}

#[tauri::command]
pub async fn cancel_job(state: State<'_, AppState>, job_id: String) -> Result<(), String> {
    state.jobs.cancel(&job_id)
}

#[tauri::command]
pub async fn list_gallery() -> Result<Vec<GalleryItem>, String> {
    let s = load_settings().await?;
    Ok(gallery::list(&PathBuf::from(s.output_dir)).await)
}

#[tauri::command]
pub async fn open_path(path: String) -> Result<(), String> {
    gallery::open_path(&path)
}
