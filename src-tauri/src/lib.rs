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
pub mod selftest;
pub mod settings;
pub mod util;

use tauri::{Manager, RunEvent};

pub fn run() {
    // Hidden CLI test: `Framely.exe --selftest [--model <id>]` runs the backend with no window.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let selftest = selftest::parse_args(&args);
    let mut context = tauri::generate_context!();
    if selftest.is_some() {
        selftest::attach_console();
        context.config_mut().app.windows.clear();
    }
    let mut builder = tauri::Builder::default();
    // One copy only: two would share the engine folder, the .part files and the GPU. Must be the first
    // plugin. Not for --selftest: a second copy just exits with code 0, which would read as a pass.
    if selftest.is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .manage(commands::AppState::new())
        .setup(move |app| {
            catalog::set_resource_dir(app.path().resource_dir().ok());
            if let Some(opts) = selftest {
                tauri::async_runtime::spawn(selftest::run(app.handle().clone(), opts));
                return Ok(());
            }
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
        .build(context)
        .expect("error while building Framely");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            let st = handle.state::<commands::AppState>();
            st.downloads.cancel_all();
            st.runner.stop_all(None);
        }
    });
}
