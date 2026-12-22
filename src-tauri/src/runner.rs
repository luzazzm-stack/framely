//! ComfyUI processes: one per selected GPU, in a Windows Job Object so they die with the app.

use crate::engine::{comfy_dir, ffmpeg_exe, venv_python};
use crate::hardware::Gpu;
use crate::settings;
use crate::util::hidden_command;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::process::Child;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub const READY_TIMEOUT: Duration = Duration::from_secs(600);
pub const SELFTEST_TIMEOUT: Duration = Duration::from_secs(480);

// ---------------------------------------------------------------- Job Object

#[cfg(windows)]
mod job {
    use std::sync::OnceLock;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    struct SendHandle(HANDLE);
    unsafe impl Send for SendHandle {}
    unsafe impl Sync for SendHandle {}

    static JOB: OnceLock<Option<SendHandle>> = OnceLock::new();

    fn create() -> Option<SendHandle> {
        unsafe {
            let h = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .ok()?;
            Some(SendHandle(h))
        }
    }

    /// Put a process in the app's job. When Framely exits (even by crash) Windows kills the whole job.
    pub fn assign(process: std::os::windows::io::RawHandle) -> bool {
        let Some(j) = JOB.get_or_init(create) else { return false };
        unsafe { AssignProcessToJobObject(j.0, HANDLE(process)).is_ok() }
    }
}

#[cfg(not(windows))]
mod job {
    pub fn assign(_: *mut std::ffi::c_void) -> bool {
        false
    }
}

pub fn assign_to_job(child: &Child) -> bool {
    match child.raw_handle() {
        Some(h) => job::assign(h),
        None => false,
    }
}

/// Kill a process and everything it started.
pub async fn kill_tree(pid: u32) {
    let mut c = hidden_command("taskkill");
    c.args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _ = c.status().await;
}

// ---------------------------------------------------------------- command line + env

/// Extra ComfyUI flags for low-memory mode (models bigger than RAM, models folder on an SSD):
/// read the model from disk instead of RAM, keep no cache, no pinned memory.
/// Proven on a 32 GB PC running a model that needs 48 GB: peak RAM 7.5 GB.
pub const LOW_MEMORY_ARGS: [&str; 3] = ["--fast-disk", "--cache-none", "--disable-pinned-memory"];

/// ComfyUI arguments. `--disable-metadata`: without it `SaveVideo` writes the whole workflow (the
/// prompt and the photo's file name) into the MP4 the user may send to someone. NEVER pass `--disable-dynamic-vram` (caused RAM blowups before).
pub fn build_args(port: u16, yaml: Option<&Path>, out_dir: &Path, cpu: bool, low_memory: bool) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "main.py".into(),
        "--listen".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
        "--output-directory".into(),
        out_dir.to_string_lossy().to_string(),
        "--disable-auto-launch".into(),
        "--disable-metadata".into(),
    ];
    if let Some(y) = yaml {
        a.push("--extra-model-paths-config".into());
        a.push(y.to_string_lossy().to_string());
    }
    if cpu {
        a.push("--cpu".into());
    }
    if low_memory {
        a.extend(LOW_MEMORY_ARGS.iter().map(|s| s.to_string()));
    }
    a
}

/// Device-selection env var per backend. `device_index` = index among adapters of that vendor.
/// `cuda_uuid` is set on PCs with several NVIDIA cards: the order Windows lists them in is not CUDA's
/// order, so the card is named by its UUID instead.
pub fn device_env(backend: &str, device_index: u32, cuda_uuid: Option<&str>) -> Vec<(String, String)> {
    match backend {
        "cuda" => vec![
            ("CUDA_DEVICE_ORDER".into(), "PCI_BUS_ID".into()),
            ("CUDA_VISIBLE_DEVICES".into(), cuda_uuid.map(str::to_string).unwrap_or_else(|| device_index.to_string())),
        ],
        "rocm" => vec![("HIP_VISIBLE_DEVICES".into(), device_index.to_string())],
        "xpu" => vec![("ZE_AFFINITY_MASK".into(), device_index.to_string())],
        _ => vec![],
    }
}

/// yaml for `--extra-model-paths-config`: ComfyUI reads models from the user's models folder.
pub fn extra_model_paths_yaml(models_dir: &str) -> String {
    let base = models_dir.replace('\'', "''");
    let simple = [
        "checkpoints",
        "text_encoders",
        "clip",
        "clip_vision",
        "vae",
        "vae_approx",
        "loras",
        "controlnet",
        "upscale_models",
        "latent_upscale_models",
        "model_patches",
        "audio_encoders",
    ];
    let mut s = String::from("framely:\n");
    s.push_str(&format!("    base_path: '{base}'\n"));
    s.push_str("    diffusion_models: |\n        diffusion_models\n        unet\n");
    s.push_str("    unet: |\n        unet\n        diffusion_models\n");
    for k in simple {
        s.push_str(&format!("    {k}: {k}/\n"));
    }
    s
}

/// One file per GPU: ComfyUI reads it a few seconds after its start, so another GPU's engine (started
/// with another models folder) must not rewrite it.
pub fn write_extra_model_paths(gpu_index: u32, models_dir: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(settings::app_root())?;
    let p = settings::app_root().join(format!("extra_model_paths-{gpu_index}.yaml"));
    std::fs::write(&p, extra_model_paths_yaml(models_dir))?;
    Ok(p)
}

pub fn free_port() -> std::io::Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

pub fn log_tail(path: &Path, n: usize) -> String {
    let t = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = t.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn path_with_ffmpeg(dir: &Path) -> String {
    let old = std::env::var("PATH").unwrap_or_default();
    match ffmpeg_exe(dir).parent() {
        Some(p) => format!("{};{}", p.display(), old),
        None => old,
    }
}

/// Start ComfyUI. stdout and stderr go to `log_path`.
pub fn spawn_comfy(
    engine_dir: &Path,
    port: u16,
    yaml: Option<&Path>,
    out_dir: &Path,
    cpu: bool,
    low_memory: bool,
    env: &[(String, String)],
    log_path: &Path,
) -> Result<Child, String> {
    let py = venv_python(engine_dir);
    if !py.is_file() {
        return Err("The engine is not installed yet. Run the setup first.".into());
    }
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(settings::logs_dir()).ok();
    let log = std::fs::File::create(log_path).map_err(|e| format!("cannot write log: {e}"))?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = hidden_command(py);
    cmd.args(build_args(port, yaml, out_dir, cpu, low_memory))
        .current_dir(comfy_dir(engine_dir))
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONUTF8", "1")
        .env("PATH", path_with_ffmpeg(engine_dir))
        .stdin(std::process::Stdio::null())
        .stdout(log)
        .stderr(log2)
        .kill_on_drop(true);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let child = cmd.spawn().map_err(|e| format!("Could not start ComfyUI: {e}"))?;
    if !assign_to_job(&child) {
        // Not fatal: kill_on_drop and the exit hook still stop it.
        eprintln!("framely: could not assign ComfyUI to the job object");
    }
    Ok(child)
}

/// Poll GET /system_stats until 200. Returns the JSON. `alive()` lets the caller abort early.
pub async fn wait_ready(port: u16, timeout: Duration, mut alive: impl FnMut() -> bool) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("http://127.0.0.1:{port}/system_stats");
    let start = Instant::now();
    loop {
        if !alive() {
            return Err("ComfyUI stopped before it was ready.".into());
        }
        if let Ok(r) = client.get(&url).send().await {
            if r.status().as_u16() == 200 {
                return r.json::<Value>().await.map_err(|e| format!("bad /system_stats answer: {e}"));
            }
        }
        if start.elapsed() > timeout {
            return Err(format!("ComfyUI did not answer within {} seconds.", timeout.as_secs()));
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
}

pub fn first_device_name(stats: &Value) -> Option<String> {
    let d = stats.get("devices")?.as_array()?.first()?;
    let name = d.get("name").and_then(|n| n.as_str()).unwrap_or("unknown");
    let ty = d.get("type").and_then(|n| n.as_str()).unwrap_or("");
    Some(if ty.is_empty() { name.to_string() } else { format!("{name} ({ty})") })
}

/// Step 8 of the installer. Starts ComfyUI with `--cpu`, expects 200 on /system_stats and a device.
pub async fn self_test(
    engine_dir: &Path,
    _backend: &str,
    on_detail: impl Fn(String),
) -> Result<String, anyhow::Error> {
    let port = free_port()?;
    let log = settings::logs_dir().join("engine-selftest.log");
    let out = settings::tmp_dir().join("selftest");
    let mut child = spawn_comfy(engine_dir, port, None, &out, true, false, &[], &log).map_err(anyhow::Error::msg)?;
    on_detail("Waiting for ComfyUI to start...".into());
    let res = wait_ready(port, SELFTEST_TIMEOUT, || matches!(child.try_wait(), Ok(None))).await;
    end_process(&mut child).await;
    match res {
        Ok(stats) => first_device_name(&stats)
            .ok_or_else(|| anyhow::anyhow!("ComfyUI answered but listed no device.")),
        Err(e) => Err(anyhow::anyhow!(
            "Self-test failed: {e}\nLast log lines ({}):\n{}",
            log.display(),
            log_tail(&log, 15)
        )),
    }
}

// ---------------------------------------------------------------- the runner

/// The life of the engine of one GPU. No entry in the map = stopped.
///
/// | state     | meaning                                   | set by                                  |
/// |-----------|-------------------------------------------|-----------------------------------------|
/// | Starting  | process runs, not answering yet           | `launch`                                |
/// | Ready     | answering, jobs may use it                | its supervisor                          |
/// | Failed    | process is gone on its own (UI: "error")  | its supervisor                          |
/// | Switching | old engine stopping, new one not started  | `begin_switch` (only from `ensure_mode`) |
///
/// Entries are removed by `stop_all` and by a failed restart in `ensure_mode`. `start` replaces a
/// Failed entry. Every engine has its own `id`: a supervisor, a job or a waiter only ever acts on the
/// engine it started with. Only the supervisor, which owns the process, kills it (`stop_all` also
/// does, while the pid is provably still ours).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EngineState {
    Starting,
    Ready,
    Switching,
    Failed,
}

impl EngineState {
    fn label(self) -> &'static str {
        match self {
            EngineState::Starting => "starting",
            EngineState::Ready => "ready",
            EngineState::Switching => "switching",
            EngineState::Failed => "error",
        }
    }
}

/// The engine a job runs on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineRef {
    pub id: u64,
    pub port: u16,
}

struct Entry {
    id: u64,
    state: EngineState,
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    /// The supervisor task. It ends after the process is gone.
    task: Option<JoinHandle<()>>,
    /// Some only while the supervisor still holds the process handle, so Windows cannot have given the
    /// number to another program: the supervisor clears it (under the map lock) before it lets go.
    pid: Option<u32>,
    /// Started with the low-memory flags.
    low_memory: bool,
    /// The models folder ComfyUI read at its start.
    models_dir: String,
}

type Engines = Arc<Mutex<HashMap<u32, Entry>>>;

#[derive(Default, Clone)]
pub struct Runner {
    engines: Engines,
    next_id: Arc<AtomicU64>,
}

fn emit_state(app: &AppHandle, gpu: u32, state: &str, port: u16, message: Option<&str>) {
    let mut v = json!({ "gpu_index": gpu, "state": state, "port": port });
    if let Some(m) = message {
        v["message"] = json!(m);
    }
    let _ = app.emit("engine-state", v);
}

/// A GPU gets a new engine when it has none, or only a failed one.
fn needs_start(map: &HashMap<u32, Entry>, gpu_index: u32) -> bool {
    map.get(&gpu_index).map(|e| e.state == EngineState::Failed).unwrap_or(true)
}

async fn end_process(child: &mut Child) {
    if let Some(pid) = child.id() {
        kill_tree(pid).await;
    }
    let _ = child.kill().await;
}

/// Watch one ComfyUI process until it is gone. `emit` reports "ready" / "error", and stays silent for
/// an engine that was replaced or stopped (its events would hide the new engine's state).
async fn supervise(
    engines: Engines,
    gpu: u32,
    id: u64,
    port: u16,
    mut child: Child,
    mut stop_rx: oneshot::Receiver<()>,
    log: PathBuf,
    emit: impl Fn(&str, Option<&str>) + Send,
) {
    let ready = wait_ready(port, READY_TIMEOUT, || true);
    tokio::pin!(ready);
    let mut is_ready = false;
    let why = loop {
        tokio::select! {
            r = &mut ready, if !is_ready => match r {
                Ok(_) => {
                    is_ready = true;
                    let ours = match engines.lock().unwrap().get_mut(&gpu) {
                        Some(e) if e.id == id => {
                            e.state = EngineState::Ready;
                            true
                        }
                        _ => false,
                    };
                    if ours {
                        emit("ready", None);
                    }
                }
                Err(e) => {
                    end_process(&mut child).await;
                    break format!("{e}\n{}", log_tail(&log, 12));
                }
            },
            st = child.wait() => {
                let code = st.ok().and_then(|s| s.code());
                break format!(
                    "ComfyUI stopped (exit code {}). Log: {}\n{}",
                    code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
                    log.display(),
                    log_tail(&log, 12)
                );
            }
            _ = &mut stop_rx => {
                // Whoever stopped it has already removed or replaced the entry.
                end_process(&mut child).await;
                return;
            }
        }
    };
    let ours = match engines.lock().unwrap().get_mut(&gpu) {
        Some(e) if e.id == id => {
            e.state = EngineState::Failed;
            e.pid = None;
            e.stop = None;
            true
        }
        _ => false,
    };
    if ours {
        emit("error", Some(&why));
    }
    // `child` is dropped here, after its pid left the entry.
}

impl Runner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn states(&self) -> Vec<(u32, String, u16)> {
        self.engines
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (*k, v.state.label().to_string(), v.port))
            .collect()
    }

    /// Is this exact engine still there and answering? A job asks this about the engine it runs on.
    pub fn is_alive(&self, gpu_index: u32, id: u64) -> bool {
        let e = self.engines.lock().unwrap();
        e.get(&gpu_index).map(|x| x.id == id && x.state == EngineState::Ready).unwrap_or(false)
    }

    /// Is the engine for this GPU running (or starting) with these flags and this models folder?
    pub fn is_mode(&self, gpu_index: u32, low_memory: bool, models_dir: &str) -> bool {
        self.usable(gpu_index, low_memory, models_dir).is_some()
    }

    fn usable(&self, gpu_index: u32, low_memory: bool, models_dir: &str) -> Option<u64> {
        let e = self.engines.lock().unwrap();
        e.get(&gpu_index)
            .filter(|x| matches!(x.state, EngineState::Starting | EngineState::Ready))
            .filter(|x| x.low_memory == low_memory && x.models_dir == models_dir)
            .map(|x| x.id)
    }

    /// Start one ComfyUI per GPU in `gpus` (normal mode). Emits `engine-state` events.
    /// A GPU whose engine is starting, ready or being switched is left alone; a failed one gets a new one.
    pub fn start(&self, app: &AppHandle, gpus: &[Gpu], models_dir: &str) -> Result<(), String> {
        if gpus.is_empty() {
            return Err("No GPU selected. Pick at least one supported GPU in Settings.".into());
        }
        for g in gpus {
            // Check and insert under one lock, so two calls cannot start two engines for one GPU.
            let started = {
                let mut map = self.engines.lock().unwrap();
                if !needs_start(&map, g.index) {
                    continue;
                }
                self.start_one(&mut map, app, g, models_dir, false)
            };
            self.report_start(app, g.index, started)?;
        }
        Ok(())
    }

    fn report_start(&self, app: &AppHandle, gpu: u32, started: Result<EngineRef, String>) -> Result<EngineRef, String> {
        match &started {
            Ok(r) => emit_state(app, gpu, "starting", r.port, None),
            Err(e) => emit_state(app, gpu, "error", 0, Some(e)),
        }
        started
    }

    fn start_one(
        &self,
        map: &mut HashMap<u32, Entry>,
        app: &AppHandle,
        g: &Gpu,
        models_dir: &str,
        low_memory: bool,
    ) -> Result<EngineRef, String> {
        let engine_dir = settings::engine_dir();
        let yaml = write_extra_model_paths(g.index, models_dir).map_err(|e| format!("cannot write model paths: {e}"))?;
        let port = free_port().map_err(|e| e.to_string())?;
        let cpu = g.backend == "cpu";
        let env = device_env(&g.backend, g.device_index, g.cuda_uuid.as_deref());
        let log = settings::logs_dir().join(format!("engine-{}.log", g.index));
        let out = settings::tmp_dir().join(format!("out-{}", g.index));
        let child = spawn_comfy(&engine_dir, port, Some(&yaml), &out, cpu, low_memory, &env, &log)?;
        let (app, gpu) = (app.clone(), g.index);
        let emit = move |state: &str, message: Option<&str>| emit_state(&app, gpu, state, port, message);
        Ok(self.launch(map, gpu, port, child, log, low_memory, models_dir, emit))
    }

    /// Enter a freshly spawned process as this GPU's engine and supervise it.
    fn launch(
        &self,
        map: &mut HashMap<u32, Entry>,
        gpu: u32,
        port: u16,
        child: Child,
        log: PathBuf,
        low_memory: bool,
        models_dir: &str,
        emit: impl Fn(&str, Option<&str>) + Send + 'static,
    ) -> EngineRef {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel::<()>();
        let pid = child.id();
        // The supervisor needs the map lock (held by the caller) before it can change anything.
        let task = tokio::spawn(supervise(self.engines.clone(), gpu, id, port, child, rx, log, emit));
        map.insert(
            gpu,
            Entry {
                id,
                state: EngineState::Starting,
                port,
                stop: Some(tx),
                task: Some(task),
                pid,
                low_memory,
                models_dir: models_dir.to_string(),
            },
        );
        EngineRef { id, port }
    }

    /// Make sure this GPU's engine runs in the mode (and with the models folder) the next job needs,
    /// and is ready. Otherwise (or if it failed) = stop it and start it again.
    /// The caller must hold the GPU's reservation (`JobManager::lock_gpu`) and have made sure no job
    /// is running on this GPU. The caller must also have checked that this GPU may run the engine
    /// (`engine::engine_gpus`).
    pub async fn ensure_mode(
        &self,
        app: &AppHandle,
        g: &Gpu,
        models_dir: &str,
        low_memory: bool,
    ) -> Result<EngineRef, String> {
        let id = match self.usable(g.index, low_memory, models_dir) {
            Some(id) => id,
            None => {
                let hold = self.stop_gpu(app, g.index, low_memory, models_dir).await;
                let started = {
                    let mut map = self.engines.lock().unwrap();
                    if map.get(&g.index).map(|e| e.id) != Some(hold) {
                        return Err("The engines were stopped. Try again.".into());
                    }
                    let started = self.start_one(&mut map, app, g, models_dir, low_memory);
                    if started.is_err() {
                        // Drop the placeholder, or this GPU could never start again.
                        map.remove(&g.index);
                    }
                    started
                };
                self.report_start(app, g.index, started)?.id
            }
        };
        let start = Instant::now();
        loop {
            let now = self.engines.lock().unwrap().get(&g.index).filter(|e| e.id == id).map(|e| (e.state, e.port));
            match now {
                Some((EngineState::Ready, port)) => return Ok(EngineRef { id, port }),
                Some((EngineState::Starting, _)) => {}
                _ => {
                    let log = settings::logs_dir().join(format!("engine-{}.log", g.index));
                    return Err(format!(
                        "The engine did not start{}.\n{}",
                        if low_memory { " in low-memory mode" } else { "" },
                        log_tail(&log, 8)
                    ));
                }
            }
            if start.elapsed() > READY_TIMEOUT + Duration::from_secs(30) {
                return Err("The engine took too long to start.".into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Swap this GPU's entry for a Switching placeholder in ONE step (under the lock) and hand back
    /// the placeholder's id and the old entry. While the placeholder is there, `start` leaves the GPU alone.
    fn begin_switch(&self, gpu_index: u32, low_memory: bool, models_dir: &str) -> (u64, Option<Entry>) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let placeholder = Entry {
            id,
            state: EngineState::Switching,
            port: 0,
            stop: None,
            task: None,
            pid: None,
            low_memory,
            models_dir: models_dir.to_string(),
        };
        (id, self.engines.lock().unwrap().insert(gpu_index, placeholder))
    }

    /// Stop one GPU's engine (whole process tree) and wait until it is gone. The GPU stays reserved by
    /// a placeholder entry (returned id) until the caller starts the new engine.
    async fn stop_gpu(&self, app: &AppHandle, gpu_index: u32, low_memory: bool, models_dir: &str) -> u64 {
        let (hold, old) = self.begin_switch(gpu_index, low_memory, models_dir);
        if let Some(mut old) = old {
            if let Some(tx) = old.stop.take() {
                let _ = tx.send(());
            }
            if let Some(task) = old.task.take() {
                let _ = tokio::time::timeout(Duration::from_secs(30), task).await;
            }
            emit_state(app, gpu_index, "stopped", old.port, None);
            // Give Windows a moment to give the video memory back.
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        hold
    }

    /// Stop all engines (kills the whole process tree). Emits `engine-state` "stopped".
    pub fn stop_all(&self, app: Option<&AppHandle>) {
        let mut stopped = Vec::new();
        {
            let mut map = self.engines.lock().unwrap();
            for (gpu, mut e) in map.drain() {
                // Synchronous, because this also runs at app exit. The pid is still ours: the
                // supervisor cannot let go of the process while we hold the map lock.
                if let Some(pid) = e.pid {
                    let _ = crate::util::hidden_std_command("taskkill")
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
                if let Some(tx) = e.stop.take() {
                    let _ = tx.send(());
                }
                stopped.push((gpu, e.port));
            }
        }
        if let Some(app) = app {
            for (gpu, port) in stopped {
                emit_state(app, gpu, "stopped", port, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_never_disable_dynamic_vram() {
        let a = build_args(8190, Some(Path::new("C:\\x\\y.yaml")), Path::new("C:\\out"), false, false);
        assert!(!a.iter().any(|s| s.contains("disable-dynamic-vram")));
        assert!(a.windows(2).any(|w| w[0] == "--listen" && w[1] == "127.0.0.1"));
        assert!(a.windows(2).any(|w| w[0] == "--port" && w[1] == "8190"));
        assert!(a.iter().any(|s| s == "--extra-model-paths-config"));
        assert!(a.iter().any(|s| s == "--output-directory"));
        assert!(a.iter().any(|s| s == "--disable-metadata"), "the prompt must not be inside the video");
        assert!(!a.iter().any(|s| s == "--cpu"));
        let c = build_args(1, None, Path::new("o"), true, false);
        assert!(c.iter().any(|s| s == "--cpu"));
    }

    #[test]
    fn low_memory_flags_only_when_asked_and_never_dynamic_vram_off() {
        let normal = build_args(1, None, Path::new("o"), false, false);
        for f in LOW_MEMORY_ARGS {
            assert!(!normal.iter().any(|s| s == f), "{f} must not be in normal mode");
        }
        let low = build_args(1, None, Path::new("o"), false, true);
        for f in ["--fast-disk", "--cache-none", "--disable-pinned-memory"] {
            assert!(low.iter().any(|s| s == f), "{f} missing in low-memory mode");
        }
        assert!(!low.iter().any(|s| s.contains("disable-dynamic-vram")));
        assert!(low.windows(2).any(|w| w[0] == "--port" && w[1] == "1"));
    }

    const MD: &str = "D:\\models";

    fn fake_entry(low_memory: bool, state: EngineState, id: u64) -> Entry {
        Entry { id, state, port: 8190, stop: None, task: None, pid: None, low_memory, models_dir: MD.into() }
    }

    fn put(r: &Runner, gpu: u32, e: Entry) {
        r.engines.lock().unwrap().insert(gpu, e);
    }

    fn start_needed(r: &Runner, gpu: u32) -> bool {
        needs_start(&r.engines.lock().unwrap(), gpu)
    }

    #[test]
    fn a_failed_engine_is_replaced_and_a_live_one_is_not() {
        let r = Runner::new();
        assert!(start_needed(&r, 0), "no engine yet");
        for state in [EngineState::Starting, EngineState::Ready, EngineState::Switching] {
            put(&r, 0, fake_entry(false, state, 1));
            assert!(!start_needed(&r, 0), "{state:?} must be left alone");
        }
        put(&r, 0, fake_entry(false, EngineState::Failed, 1));
        assert!(start_needed(&r, 0), "after a crash the GPU must get a new engine");
        assert!(!r.is_mode(0, false, MD));
        assert!(!r.is_alive(0, 1));
    }

    #[test]
    fn an_engine_is_only_reused_with_the_same_flags_and_models_folder() {
        let r = Runner::new();
        put(&r, 0, fake_entry(false, EngineState::Ready, 7));
        assert!(r.is_mode(0, false, MD));
        assert!(!r.is_mode(0, true, MD));
        assert!(!r.is_mode(0, false, "E:\\models"), "the folder was changed in Settings");
        assert!(r.is_alive(0, 7));
        assert!(!r.is_alive(0, 6), "a newer engine is not the job's engine");
        assert!(!r.is_alive(1, 7));
    }

    #[test]
    fn switching_keeps_the_gpu_reserved_so_start_engines_cannot_double_start() {
        let r = Runner::new();
        let (hold, old) = r.begin_switch(0, true, MD);
        assert!(old.is_none() && hold > 0);
        // Placeholder: `start` would skip this GPU, and it is neither alive nor in a usable mode.
        assert!(!start_needed(&r, 0));
        assert!(!r.is_alive(0, hold));
        assert!(!r.is_mode(0, true, MD));
        assert!(!r.is_mode(0, false, MD));
        // An old engine is handed back and the entry is replaced at once.
        put(&r, 1, fake_entry(false, EngineState::Ready, 99));
        let (_, old) = r.begin_switch(1, true, MD);
        assert_eq!(old.unwrap().id, 99);
        assert!(!start_needed(&r, 1), "no gap between stop and start");
        assert!(!r.is_alive(1, 99));
        // The failed-start cleanup path removes the placeholder, and then the GPU can start again.
        r.engines.lock().unwrap().remove(&1);
        assert!(start_needed(&r, 1));
    }

    /// A stand-in for ComfyUI: any program that runs for a while (or exits at once).
    fn fake_process(args: &[&str]) -> Child {
        let mut c = hidden_command("cmd");
        c.args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
        c.spawn().unwrap()
    }

    fn launch_fake(r: &Runner, child: Child, events: Arc<Mutex<Vec<String>>>) -> EngineRef {
        let port = free_port().unwrap();
        let mut map = r.engines.lock().unwrap();
        let emit = move |state: &str, _: Option<&str>| events.lock().unwrap().push(state.to_string());
        r.launch(&mut map, 0, port, child, PathBuf::from("no-such.log"), false, MD, emit)
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_crashed_engine_is_failed_and_its_pid_is_forgotten() {
        let r = Runner::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let engine = launch_fake(&r, fake_process(&["/C", "exit 3"]), events.clone());
        let task = r.engines.lock().unwrap().get_mut(&0).unwrap().task.take().unwrap();
        tokio::time::timeout(Duration::from_secs(20), task).await.unwrap().unwrap();
        {
            let map = r.engines.lock().unwrap();
            let e = map.get(&0).unwrap();
            assert_eq!(e.state, EngineState::Failed);
            assert_eq!(e.pid, None, "nothing may taskkill this number again");
        }
        assert!(!r.is_alive(0, engine.id));
        assert!(start_needed(&r, 0));
        assert_eq!(*events.lock().unwrap(), vec!["error".to_string()]);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn stop_all_ends_the_process_and_stays_silent() {
        let r = Runner::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        launch_fake(&r, fake_process(&["/C", "ping -n 60 127.0.0.1"]), events.clone());
        let task = r.engines.lock().unwrap().get_mut(&0).unwrap().task.take().unwrap();
        r.stop_all(None);
        assert!(r.engines.lock().unwrap().is_empty());
        tokio::time::timeout(Duration::from_secs(20), task).await.unwrap().unwrap();
        assert!(events.lock().unwrap().is_empty(), "no error event for a stopped engine");
    }

    #[test]
    fn device_env_per_backend() {
        assert!(device_env("cuda", 1, None).contains(&("CUDA_VISIBLE_DEVICES".into(), "1".into())));
        assert!(device_env("cuda", 1, Some("GPU-ab-12")).contains(&("CUDA_VISIBLE_DEVICES".into(), "GPU-ab-12".into())));
        assert_eq!(device_env("rocm", 0, None), vec![("HIP_VISIBLE_DEVICES".to_string(), "0".to_string())]);
        assert_eq!(device_env("xpu", 2, None), vec![("ZE_AFFINITY_MASK".to_string(), "2".to_string())]);
        assert!(device_env("cpu", 0, None).is_empty());
    }

    #[test]
    fn yaml_has_base_path_and_dirs() {
        let y = extra_model_paths_yaml("D:\\Framely\\models");
        assert!(y.contains("base_path: 'D:\\Framely\\models'"));
        assert!(y.contains("diffusion_models: |"));
        assert!(y.contains("vae: vae/"));
        let q = extra_model_paths_yaml("D:\\it's");
        assert!(q.contains("'D:\\it''s'"));
    }

    #[test]
    fn device_name_from_stats() {
        let v = json!({"devices":[{"name":"cpu","type":"cpu"}]});
        assert_eq!(first_device_name(&v).as_deref(), Some("cpu (cpu)"));
        assert_eq!(first_device_name(&json!({"devices":[]})), None);
    }

    #[tokio::test]
    async fn wait_ready_times_out_and_aborts() {
        let port = free_port().unwrap();
        let r = wait_ready(port, Duration::from_millis(1500), || true).await;
        assert!(r.is_err());
        let r = wait_ready(port, Duration::from_secs(30), || false).await;
        assert!(r.unwrap_err().contains("stopped"));
    }
}
