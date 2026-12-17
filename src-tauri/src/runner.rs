//! ComfyUI processes: one per selected GPU, in a Windows Job Object so they die with the app.

use crate::engine::{comfy_dir, ffmpeg_exe, venv_python};
use crate::hardware::Gpu;
use crate::settings;
use crate::util::hidden_command;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::process::Child;
use tokio::sync::oneshot;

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

/// ComfyUI arguments. NEVER pass `--disable-dynamic-vram` (caused RAM blowups before).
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
pub fn device_env(backend: &str, device_index: u32) -> Vec<(String, String)> {
    match backend {
        "cuda" => vec![
            ("CUDA_DEVICE_ORDER".into(), "PCI_BUS_ID".into()),
            ("CUDA_VISIBLE_DEVICES".into(), device_index.to_string()),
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

pub fn write_extra_model_paths(models_dir: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(settings::app_root())?;
    let p = settings::app_root().join("extra_model_paths.yaml");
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
    let pid = child.id();
    on_detail("Waiting for ComfyUI to start...".into());
    let res = wait_ready(port, SELFTEST_TIMEOUT, || matches!(child.try_wait(), Ok(None))).await;
    if let Some(pid) = pid {
        kill_tree(pid).await;
    }
    let _ = child.kill().await;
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

struct Entry {
    state: String,
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    pid: Option<u32>,
    /// Started with the low-memory flags.
    low_memory: bool,
}

#[derive(Default, Clone)]
pub struct Runner {
    engines: Arc<Mutex<HashMap<u32, Entry>>>,
}

fn emit_state(app: &AppHandle, gpu: u32, state: &str, port: u16, message: Option<&str>) {
    let mut v = json!({ "gpu_index": gpu, "state": state, "port": port });
    if let Some(m) = message {
        v["message"] = json!(m);
    }
    let _ = app.emit("engine-state", v);
}

impl Runner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Port of the engine for this GPU, only if it is ready.
    pub fn ready_port(&self, gpu_index: u32) -> Option<u16> {
        let e = self.engines.lock().unwrap();
        e.get(&gpu_index).filter(|x| x.state == "ready").map(|x| x.port)
    }

    pub fn states(&self) -> Vec<(u32, String, u16)> {
        self.engines
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (*k, v.state.clone(), v.port))
            .collect()
    }

    /// Is the engine for this GPU running (or starting) in this mode, and not failed?
    pub fn is_mode(&self, gpu_index: u32, low_memory: bool) -> bool {
        self.has_engine(gpu_index, low_memory)
    }

    fn has_engine(&self, gpu_index: u32, low_memory: bool) -> bool {
        let e = self.engines.lock().unwrap();
        e.get(&gpu_index)
            .map(|x| x.low_memory == low_memory && x.state != "error" && x.state != "switching")
            .unwrap_or(false)
    }

    /// Start one ComfyUI per GPU in `gpus` (normal mode). Emits `engine-state` events.
    pub fn start(&self, app: &AppHandle, gpus: &[Gpu], models_dir: &str) -> Result<(), String> {
        if gpus.is_empty() {
            return Err("No GPU selected. Pick at least one supported GPU in Settings.".into());
        }
        for g in gpus {
            // Also skips a GPU whose engine is being switched (placeholder entry).
            if self.has_entry(g.index) {
                continue;
            }
            self.start_one(app, g, models_dir, false)?;
        }
        Ok(())
    }

    fn start_one(&self, app: &AppHandle, g: &Gpu, models_dir: &str, low_memory: bool) -> Result<(), String> {
        let engine_dir = settings::engine_dir();
        let yaml = write_extra_model_paths(models_dir).map_err(|e| format!("cannot write model paths: {e}"))?;
        let port = free_port().map_err(|e| e.to_string())?;
        let cpu = g.backend == "cpu";
        let env = device_env(&g.backend, g.device_index);
        let log = settings::logs_dir().join(format!("engine-{}.log", g.index));
        let out = settings::tmp_dir().join(format!("out-{}", g.index));
        let child = match spawn_comfy(&engine_dir, port, Some(&yaml), &out, cpu, low_memory, &env, &log) {
            Ok(c) => c,
            Err(e) => {
                emit_state(app, g.index, "error", port, Some(&e));
                return Err(e);
            }
        };
        let (tx, rx) = oneshot::channel::<()>();
        self.engines.lock().unwrap().insert(
            g.index,
            Entry { state: "starting".into(), port, stop: Some(tx), pid: child.id(), low_memory },
        );
        emit_state(app, g.index, "starting", port, None);
        self.supervise(app.clone(), g.index, port, child, rx, log);
        Ok(())
    }

    fn has_entry(&self, gpu_index: u32) -> bool {
        self.engines.lock().unwrap().contains_key(&gpu_index)
    }

    /// Make sure this GPU's engine runs in the mode the next job needs, and is ready.
    /// Wrong mode (or failed) = stop it and start it again with / without the low-memory flags.
    /// The caller must hold the GPU's reservation (`JobManager::lock_gpu`) and have made sure no job
    /// is running on this GPU. The caller must also have checked that this GPU may run the engine
    /// (`engine::engine_gpus`).
    pub async fn ensure_mode(&self, app: &AppHandle, g: &Gpu, models_dir: &str, low_memory: bool) -> Result<(), String> {
        if !self.has_engine(g.index, low_memory) {
            self.stop_gpu(app, g.index, low_memory).await;
            if let Err(e) = self.start_one(app, g, models_dir, low_memory) {
                // Drop the placeholder, or this GPU could never start again.
                self.engines.lock().unwrap().remove(&g.index);
                return Err(e);
            }
        }
        let start = Instant::now();
        loop {
            let state = self.engines.lock().unwrap().get(&g.index).map(|e| e.state.clone());
            match state.as_deref() {
                Some("ready") => return Ok(()),
                Some("error") | None => {
                    let log = settings::logs_dir().join(format!("engine-{}.log", g.index));
                    return Err(format!(
                        "The engine did not start{}.\n{}",
                        if low_memory { " in low-memory mode" } else { "" },
                        log_tail(&log, 8)
                    ));
                }
                _ => {}
            }
            if start.elapsed() > READY_TIMEOUT + Duration::from_secs(30) {
                return Err("The engine took too long to start.".into());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Swap this GPU's entry for a "switching" placeholder in ONE step (under the lock) and hand back
    /// the old engine's stop signal, pid and port. While the placeholder is there, `start` and
    /// `start_engines` see an entry and leave the GPU alone.
    fn begin_switch(&self, gpu_index: u32, new_low_memory: bool) -> Option<(Option<oneshot::Sender<()>>, Option<u32>, u16)> {
        let mut map = self.engines.lock().unwrap();
        let placeholder = Entry {
            state: "switching".into(),
            port: 0,
            stop: None,
            pid: None,
            low_memory: new_low_memory,
        };
        map.insert(gpu_index, placeholder).map(|mut old| (old.stop.take(), old.pid, old.port))
    }

    /// Stop one GPU's engine (whole process tree). The GPU stays reserved by a placeholder entry
    /// until `start_one` replaces it.
    async fn stop_gpu(&self, app: &AppHandle, gpu_index: u32, new_low_memory: bool) {
        if let Some((tx, pid, port)) = self.begin_switch(gpu_index, new_low_memory) {
            if let Some(tx) = tx {
                let _ = tx.send(());
            }
            if let Some(pid) = pid {
                kill_tree(pid).await;
            }
            emit_state(app, gpu_index, "stopped", port, None);
            // Give Windows a moment to give the video memory back.
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
    }

    fn supervise(&self, app: AppHandle, gpu: u32, port: u16, mut child: Child, mut stop_rx: oneshot::Receiver<()>, log: PathBuf) {
        let engines = self.engines.clone();
        tokio::spawn(async move {
            // The engine of a GPU can be replaced (mode change): only touch the entry of this port.
            let set = |state: &str| {
                if let Some(e) = engines.lock().unwrap().get_mut(&gpu) {
                    if e.port == port {
                        e.state = state.to_string();
                    }
                }
            };
            // A replaced or stopped engine stays silent: its events would hide the new engine's state.
            let current = || engines.lock().unwrap().get(&gpu).map(|e| e.port == port).unwrap_or(false);
            let ready = wait_ready(port, READY_TIMEOUT, || true);
            tokio::pin!(ready);
            let mut is_ready = false;
            loop {
                tokio::select! {
                    r = &mut ready, if !is_ready => {
                        match r {
                            Ok(_) => {
                                is_ready = true;
                                set("ready");
                                if current() { emit_state(&app, gpu, "ready", port, None); }
                            }
                            Err(e) => {
                                let msg = format!("{e}\n{}", log_tail(&log, 12));
                                set("error");
                                if current() { emit_state(&app, gpu, "error", port, Some(&msg)); }
                                if let Some(pid) = child.id() { kill_tree(pid).await; }
                                let _ = child.kill().await;
                                break;
                            }
                        }
                    }
                    st = child.wait() => {
                        let code = st.ok().and_then(|s| s.code());
                        let msg = format!(
                            "ComfyUI stopped (exit code {}). Log: {}\n{}",
                            code.map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
                            log.display(),
                            log_tail(&log, 12)
                        );
                        set("error");
                        if current() { emit_state(&app, gpu, "error", port, Some(&msg)); }
                        break;
                    }
                    _ = &mut stop_rx => {
                        if let Some(pid) = child.id() { kill_tree(pid).await; }
                        let _ = child.kill().await;
                        // `stop_gpu` / `stop_all` already removed the entry and emitted "stopped".
                        return;
                    }
                }
            }
            // Failed engines stay listed as "error" until stop_all / the next start clears them.
        });
    }

    /// Stop all engines (kills the whole process tree). Emits `engine-state` "stopped".
    pub fn stop_all(&self, app: Option<&AppHandle>) {
        let mut map = self.engines.lock().unwrap();
        let keys: Vec<u32> = map.keys().cloned().collect();
        for k in keys {
            if let Some(mut e) = map.remove(&k) {
                if let Some(tx) = e.stop.take() {
                    let _ = tx.send(());
                }
                if let Some(pid) = e.pid {
                    // Synchronous best effort, also used at app exit.
                    let _ = crate::util::hidden_std_command("taskkill")
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
                if let Some(app) = app {
                    emit_state(app, k, "stopped", e.port, None);
                }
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

    fn fake_entry(low_memory: bool, state: &str, port: u16) -> Entry {
        Entry { state: state.into(), port, stop: None, pid: Some(4242), low_memory }
    }

    #[test]
    fn switching_keeps_the_gpu_reserved_so_start_engines_cannot_double_start() {
        let r = Runner::new();
        assert!(!r.has_entry(0));
        assert!(r.begin_switch(0, true).is_none());
        // Placeholder: `start` would skip this GPU, and it is neither ready nor in a usable mode.
        assert!(r.has_entry(0));
        assert_eq!(r.ready_port(0), None);
        assert!(!r.is_mode(0, true));
        assert!(!r.is_mode(0, false));
        // An old engine: its pid, port and stop signal are handed back and the entry is replaced at once.
        r.engines.lock().unwrap().insert(1, fake_entry(false, "ready", 8190));
        assert!(r.is_mode(1, false) && !r.is_mode(1, true));
        let (tx, pid, port) = r.begin_switch(1, true).unwrap();
        assert!(tx.is_none());
        assert_eq!((pid, port), (Some(4242), 8190));
        assert!(r.has_entry(1), "no gap between stop and start");
        assert_eq!(r.ready_port(1), None);
        // The failed-start cleanup path removes the placeholder, and then the GPU can start again.
        r.engines.lock().unwrap().remove(&1);
        assert!(!r.has_entry(1));
    }

    #[test]
    fn failed_engine_is_not_in_any_mode() {
        let r = Runner::new();
        r.engines.lock().unwrap().insert(0, fake_entry(true, "error", 1));
        assert!(!r.is_mode(0, true));
    }

    #[test]
    fn device_env_per_backend() {
        assert!(device_env("cuda", 1).contains(&("CUDA_VISIBLE_DEVICES".into(), "1".into())));
        assert_eq!(device_env("rocm", 0), vec![("HIP_VISIBLE_DEVICES".to_string(), "0".to_string())]);
        assert_eq!(device_env("xpu", 2), vec![("ZE_AFFINITY_MASK".to_string(), "2".to_string())]);
        assert!(device_env("cpu", 0).is_empty());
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
