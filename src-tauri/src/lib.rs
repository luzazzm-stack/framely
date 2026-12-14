//! Framely backend (Tauri 2).
//!
//! IPC contract = SPEC.md. Extra fields beyond the spec (UI may ignore them):
//! - Gpu: device_index, gfx. Catalog model: installed_variant, fit_per_gpu; catalog: source.
//! - GalleryItem.created = unix seconds (number); thumb_path = "" when there is no thumbnail.
//! - Events: engine-error also has `step`; download-error / job-error also have `cancelled`;
//!   engine-state also has `message` (on error) and a final state "stopped".

pub mod catalog;
pub mod commands;
pub mod downloads;
pub mod engine;
pub mod gallery;
pub mod hardware;
pub mod jobs;
pub mod net;
pub mod runner;
pub mod settings;
pub mod util;

use tauri::{Manager, RunEvent};

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(commands::AppState::new())
        .setup(|app| {
            catalog::set_resource_dir(app.path().resource_dir().ok());
            // Hardware detection can take a moment (nvidia-smi): do it off the UI thread.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let s = settings::load(&hardware::detect());
                commands::allow_asset_dirs(&handle, &s);
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_hardware,
            commands::get_settings,
            commands::save_settings,
            commands::get_engine_status,
            commands::install_engine,
            commands::get_catalog,
            commands::install_model,
            commands::cancel_download,
            commands::delete_model,
            commands::start_engines,
            commands::stop_engines,
            commands::generate,
            commands::cancel_job,
            commands::list_gallery,
            commands::open_path,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Framely");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            let st = handle.state::<commands::AppState>();
            st.downloads.cancel_all();
            st.runner.stop_all(None);
        }
    });
}
