//! Hidden CLI self-test: `Framely.exe --selftest [--model <id>] [--width N --height N --frames N --steps N --prompt "..."]`
//!
//! Runs with no window. It calls the SAME command functions the UI calls (commands.rs) and waits for
//! the SAME events, so a pass here means the backend path of the real app works on this PC.
//! Output goes to stdout (when a console is attached) and to `%LOCALAPPDATA%\Framely\logs\selftest.log`.
//! Exit code 0 = all steps passed, otherwise 10 + the number of the failing step.
//! Note: Framely.exe is a GUI-subsystem program, so run it with `Start-Process -Wait -PassThru` to get the exit code.

use crate::commands::{self, AppState};
use crate::settings;
use crate::util::{now_secs, stamp_from_secs};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Listener, Manager};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Opts {
    pub model: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frames: Option<u32>,
    pub steps: Option<u32>,
    pub prompt: Option<String>,
}

/// `Some(opts)` when the command line has `--selftest`.
pub fn parse_args(args: &[String]) -> Option<Opts> {
    if !args.iter().any(|a| a == "--selftest") {
        return None;
    }
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let val = args.get(i + 1).cloned();
        let num = || val.as_ref().and_then(|v| v.parse::<u32>().ok());
        match args[i].as_str() {
            "--model" => o.model = val.clone(),
            "--width" => o.width = num(),
            "--height" => o.height = num(),
            "--frames" => o.frames = num(),
            "--steps" => o.steps = num(),
            "--prompt" => o.prompt = val.clone(),
            _ => {}
        }
        i += 1;
    }
    Some(o)
}

/// GUI-subsystem exe: join the parent console (if any) so println! shows in the terminal.
#[cfg(windows)]
pub fn attach_console() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        let has_out = matches!(GetStdHandle(STD_OUTPUT_HANDLE), Ok(h) if !h.is_invalid() && !h.0.is_null());
        if !has_out {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
                let h = HANDLE(f.as_raw_handle());
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
                let _ = SetStdHandle(STD_ERROR_HANDLE, h);
                std::mem::forget(f);
            }
        }
    }
}

#[cfg(not(windows))]
pub fn attach_console() {}

// ---------------------------------------------------------------- log

struct Log {
    file: Mutex<Option<std::fs::File>>,
    start: Instant,
}

impl Log {
    fn new() -> Self {
        let _ = std::fs::create_dir_all(settings::logs_dir());
        let file = std::fs::File::create(settings::logs_dir().join("selftest.log")).ok();
        Log { file: Mutex::new(file), start: Instant::now() }
    }

    fn line(&self, msg: &str) {
        let t = self.start.elapsed().as_secs();
        let s = format!("[{} +{:02}:{:02}:{:02}] {}", stamp_from_secs(now_secs()), t / 3600, (t % 3600) / 60, t % 60, msg);
        let _ = writeln!(std::io::stdout(), "{s}");
        if let Some(f) = self.file.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{s}");
            let _ = f.flush();
        }
    }
}

// ---------------------------------------------------------------- events

const EVENTS: [&str; 10] = [
    "engine-progress",
    "engine-done",
    "engine-error",
    "engine-state",
    "download-progress",
    "download-done",
    "download-error",
    "job-progress",
    "job-done",
    "job-error",
];

struct Events {
    rx: UnboundedReceiver<(String, Value)>,
    last_note: std::collections::HashMap<String, (String, Instant)>,
}

impl Events {
    fn new(app: &AppHandle) -> Self {
        let (tx, rx) = unbounded_channel();
        for name in EVENTS {
            let tx = tx.clone();
            app.listen(name, move |ev| {
                let v: Value = serde_json::from_str(ev.payload()).unwrap_or(Value::Null);
                let _ = tx.send((name.to_string(), v));
            });
        }
        Events { rx, last_note: Default::default() }
    }

    /// Log a progress event, but not more than one line per kind every `gap` seconds (state changes always).
    fn note(&mut self, log: &Log, key: &str, text: String, always: bool, gap: u64) {
        let now = Instant::now();
        let show = match self.last_note.get(key) {
            None => true,
            Some((old, at)) => always && *old != text || now.duration_since(*at) >= Duration::from_secs(gap),
        };
        if show {
            self.last_note.insert(key.to_string(), (text.clone(), now));
            log.line(&text);
        }
    }

    fn log_progress(&mut self, log: &Log, name: &str, p: &Value) {
        let s = |k: &str| p.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let n = |k: &str| p.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match name {
            "engine-progress" => {
                let id = s("id");
                let state = s("state");
                let detail = s("detail");
                // Every state change on a step is a line; long-running detail text at most every 30 s.
                self.note(log, &format!("ep-{id}-state"), format!("  engine step {id}: {state}"), true, 100_000);
                if state == "running" {
                    self.note(log, &format!("ep-{id}-detail"), format!("    {id}: {detail}"), false, 30);
                } else if state == "error" {
                    log.line(&format!("    {id}: {detail}"));
                }
            }
            "engine-state" => log.line(&format!(
                "  engine-state gpu {} -> {} (port {}) {}",
                n("gpu_index"),
                s("state"),
                n("port"),
                s("message")
            )),
            "download-progress" => {
                let (b, t) = (n("bytes") / 1e9, n("total") / 1e9);
                self.note(
                    log,
                    "dl",
                    format!("  download {}: {:.2} of {:.2} GB, {:.1} MB/s, eta {:.0}s", s("model_id"), b, t, n("speed_bps") / 1e6, n("eta_s")),
                    false,
                    30,
                );
            }
            "job-progress" => self.note(
                log,
                "job",
                format!("  job step {}/{} ({:.1}%) vram {:.1} GB", n("step"), n("total_steps"), n("percent"), n("vram_used_gb")),
                true,
                60,
            ),
            _ => {}
        }
    }

    /// Wait until an event named in `ok` arrives that `accept` likes. An event in `fail` ends with Err(message).
    async fn wait(
        &mut self,
        log: &Log,
        ok: &str,
        fail: &str,
        limit: Duration,
        accept: impl Fn(&Value) -> bool,
    ) -> Result<Value, String> {
        let end = Instant::now() + limit;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let got = tokio::time::timeout(left, self.rx.recv()).await;
            let (name, p) = match got {
                Err(_) => return Err(format!("timed out after {} minutes waiting for {ok}", limit.as_secs() / 60)),
                Ok(None) => return Err("event channel closed".into()),
                Ok(Some(x)) => x,
            };
            self.log_progress(log, &name, &p);
            if name == fail || (name == "engine-state" && ok == "engine-state" && p["state"] == "error") {
                let msg = p.get("message").and_then(|m| m.as_str()).unwrap_or("failed").to_string();
                let step = p.get("step").and_then(|m| m.as_str()).map(|s| format!(" (step {s})")).unwrap_or_default();
                return Err(format!("{msg}{step}"));
            }
            if name == ok && accept(&p) {
                return Ok(p);
            }
        }
    }
}

// ---------------------------------------------------------------- the steps

const ENGINE_INSTALL_LIMIT: Duration = Duration::from_secs(3 * 3600);
const ENGINE_START_LIMIT: Duration = Duration::from_secs(12 * 60);
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(6 * 3600);
const JOB_LIMIT: Duration = Duration::from_secs(6 * 3600);

type StepResult = Result<(), String>;

struct Run<'a> {
    app: &'a AppHandle,
    log: &'a Log,
    ev: Events,
    opts: Opts,
    gpu_index: u32,
    port: u16,
    catalog: Value,
}

impl Run<'_> {
    async fn hardware(&mut self) -> StepResult {
        let hw = commands::get_hardware().await?;
        for g in &hw.gpus {
            self.log.line(&format!(
                "  gpu {}: {} | backend {} | supported {} | {:.1} GB | {}",
                g.index, g.name, g.backend, g.supported, g.vram_gb, g.note
            ));
        }
        self.log.line(&format!("  ram {:.1} GB | os {}", hw.ram_gb, hw.os));
        for d in &hw.disks {
            self.log.line(&format!("  disk {} free {:.1} of {:.1} GB", d.mount, d.free_gb, d.total_gb));
        }
        if hw.gpus.is_empty() {
            return Err("no GPU found".into());
        }
        Ok(())
    }

    async fn settings(&mut self) -> StepResult {
        let s = commands::get_settings().await?;
        self.log.line(&format!("  models_dir {} | output_dir {} | gpu_indices {:?}", s.models_dir, s.output_dir, s.gpu_indices));
        std::fs::create_dir_all(&s.models_dir).map_err(|e| format!("cannot create models_dir: {e}"))?;
        std::fs::create_dir_all(&s.output_dir).map_err(|e| format!("cannot create output_dir: {e}"))?;
        Ok(())
    }

    async fn install_engine(&mut self) -> StepResult {
        let st = commands::get_engine_status(self.app.state::<AppState>()).await?;
        self.log.line(&format!("  backend {} | already installed: {}", st.backend, st.installed));
        commands::install_engine(self.app.clone(), self.app.state::<AppState>()).await?;
        self.ev.wait(self.log, "engine-done", "engine-error", ENGINE_INSTALL_LIMIT, |_| true).await?;
        let st = commands::get_engine_status(self.app.state::<AppState>()).await?;
        for s in &st.steps {
            self.log.line(&format!("  {} = {} ({})", s.id, s.state, s.detail));
        }
        if !st.installed {
            return Err("engine install finished but get_engine_status says not installed".into());
        }
        Ok(())
    }

    async fn start_engines(&mut self) -> StepResult {
        commands::start_engines(self.app.clone(), self.app.state::<AppState>()).await?;
        let ready = self.ev.wait(self.log, "engine-state", "never", ENGINE_START_LIMIT, |p| p["state"] == "ready").await?;
        self.gpu_index = ready["gpu_index"].as_u64().unwrap_or(0) as u32;
        self.port = ready["port"].as_u64().unwrap_or(0) as u16;
        Ok(())
    }

    async fn system_stats(&mut self) -> StepResult {
        let url = format!("http://127.0.0.1:{}/system_stats", self.port);
        let r = reqwest::get(&url).await.map_err(|e| format!("GET {url}: {e}"))?;
        if r.status().as_u16() != 200 {
            return Err(format!("GET {url} answered HTTP {}", r.status()));
        }
        let v: Value = r.json().await.map_err(|e| e.to_string())?;
        let dev = crate::runner::first_device_name(&v).ok_or("system_stats lists no device")?;
        self.log.line(&format!("  /system_stats 200, device {dev}, comfyui {}", v["system"]["comfyui_version"]));
        Ok(())
    }

    async fn catalog(&mut self) -> StepResult {
        let cat = commands::get_catalog(self.app.state::<AppState>()).await?;
        let models = cat["models"].as_array().ok_or("catalog has no models list")?;
        if models.is_empty() {
            return Err("catalog is empty".into());
        }
        self.log.line(&format!("  catalog source {} | {} models", cat["source"], models.len()));
        for m in models {
            self.log.line(&format!(
                "  {:<24} fit {:<5} variant {:<18} installed {} | {} GB | {}",
                m["id"].as_str().unwrap_or("?"),
                m["fit"].as_str().unwrap_or("?"),
                m["chosen_variant"].as_str().unwrap_or("-"),
                m["installed"],
                m["download_gb"],
                m["reason"].as_str().unwrap_or("")
            ));
        }
        self.catalog = cat;
        Ok(())
    }

    /// install_model + generate with tiny settings, then check the MP4 and its thumbnail.
    async fn model_job(&mut self, model_id: &str) -> StepResult {
        let m = self.catalog["models"]
            .as_array()
            .and_then(|a| a.iter().find(|m| m["id"] == model_id))
            .cloned()
            .ok_or_else(|| format!("model '{model_id}' is not in the catalog"))?;
        let variants = m["variants"].as_array().cloned().unwrap_or_default();
        // The variant the fit logic chose, else the lightest one (the CPU test PC fits nothing).
        let variant = m["chosen_variant"]
            .as_str()
            .map(|s| s.to_string())
            .or_else(|| {
                variants
                    .iter()
                    .min_by(|a, b| a["min_vram_gb"].as_f64().partial_cmp(&b["min_vram_gb"].as_f64()).unwrap())
                    .and_then(|v| v["id"].as_str().map(|s| s.to_string()))
            })
            .ok_or("model has no variants")?;
        let v = variants.iter().find(|v| v["id"] == variant).cloned().unwrap_or(Value::Null);
        let mode = if m["modes"].as_array().map(|a| a.iter().any(|x| x == "t2v")).unwrap_or(false) { "t2v" } else { "i2v" };
        if mode != "t2v" {
            return Err("this model has no text-to-video mode; the self-test only does t2v".into());
        }
        self.log.line(&format!("  model {model_id}, variant {variant}, mode {mode}, installed {}", m["installed"]));

        commands::install_model(self.app.clone(), self.app.state::<AppState>(), model_id.to_string(), variant.clone()).await?;
        self.ev.wait(self.log, "download-done", "download-error", DOWNLOAD_LIMIT, |p| p["model_id"] == model_id).await?;
        self.log.line("  model files downloaded");

        let job = crate::jobs::Job {
            model_id: model_id.to_string(),
            mode: mode.to_string(),
            prompt: self.opts.prompt.clone().unwrap_or_else(|| "a red ball rolling on green grass".into()),
            negative: String::new(),
            image_path: None,
            width: self.opts.width.unwrap_or(256),
            height: self.opts.height.unwrap_or(256),
            frames: self.opts.frames.unwrap_or(9),
            fps: v["defaults"]["fps"].as_u64().unwrap_or(24) as u32,
            steps: self.opts.steps.unwrap_or(4),
            seed: Some(1234),
            gpu_index: self.gpu_index,
        };
        self.log.line(&format!("  generate {}x{}, {} frames, {} steps, fps {}", job.width, job.height, job.frames, job.steps, job.fps));
        let job_id = commands::generate(self.app.clone(), self.app.state::<AppState>(), job).await?;
        let done = self.ev.wait(self.log, "job-done", "job-error", JOB_LIMIT, |p| p["job_id"] == job_id.as_str()).await?;
        let path = done["video_path"].as_str().ok_or("job-done had no video_path")?.to_string();
        let size = std::fs::metadata(&path).map(|m| m.len()).map_err(|e| format!("video missing: {e}"))?;
        if size == 0 {
            return Err(format!("video file is empty: {path}"));
        }
        self.log.line(&format!("  VIDEO {path} ({size} bytes)"));
        let gallery = commands::list_gallery().await?;
        let item = gallery.iter().find(|g| g.path == path).ok_or("the video is not in list_gallery")?;
        if item.thumb_path.is_empty() || !std::path::Path::new(&item.thumb_path).is_file() {
            return Err("no thumbnail was made for the video".into());
        }
        self.log.line(&format!("  THUMB {}", item.thumb_path));
        Ok(())
    }
}

/// Entry point, run on the async runtime once the app is up. Never returns: it exits the process.
pub async fn run(app: AppHandle, opts: Opts) {
    let log = Log::new();
    log.line(&format!("Framely self-test started (FRAMELY_FORCE_CPU={:?}, model {:?})", std::env::var("FRAMELY_FORCE_CPU").ok(), opts.model));
    let ev = Events::new(&app);
    let mut r = Run { app: &app, log: &log, ev, opts: opts.clone(), gpu_index: 0, port: 0, catalog: json!({}) };

    let mut failed: Option<(usize, &str, String)> = None;
    let names = ["get_hardware", "get_settings", "install_engine", "start_engines", "system_stats", "get_catalog", "install_model+generate"];
    for (i, name) in names.iter().enumerate() {
        if *name == "install_model+generate" && opts.model.is_none() {
            log.line("[skip] install_model+generate (no --model given)");
            continue;
        }
        log.line(&format!("[step {}] {name} ...", i + 1));
        let t = Instant::now();
        let res = match i {
            0 => r.hardware().await,
            1 => r.settings().await,
            2 => r.install_engine().await,
            3 => r.start_engines().await,
            4 => r.system_stats().await,
            5 => r.catalog().await,
            _ => r.model_job(opts.model.as_deref().unwrap_or("")).await,
        };
        match res {
            Ok(()) => log.line(&format!("[ok]   {name} ({}s)", t.elapsed().as_secs())),
            Err(e) => {
                log.line(&format!("[FAIL] {name}: {e}"));
                failed = Some((i + 1, name, e));
                break;
            }
        }
    }

    log.line("[step 8] stop_engines ...");
    let _ = commands::stop_engines(app.clone(), app.state::<AppState>()).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    log.line("[ok]   stop_engines");

    let code = match failed {
        None => {
            log.line("SELFTEST PASS");
            0
        }
        Some((n, name, e)) => {
            log.line(&format!("SELFTEST FAIL at step {n} ({name}): {e}"));
            10 + n as i32
        }
    };
    log.line(&format!("exit code {code}"));
    app.exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_selftest_flags() {
        assert_eq!(parse_args(&a(&["--other"])), None);
        let o = parse_args(&a(&["--selftest", "--model", "ltxv-098-2b-distilled", "--width", "256", "--steps", "4"])).unwrap();
        assert_eq!(o.model.as_deref(), Some("ltxv-098-2b-distilled"));
        assert_eq!(o.width, Some(256));
        assert_eq!(o.steps, Some(4));
        assert_eq!(parse_args(&a(&["--selftest"])).unwrap(), Opts::default());
    }
}
