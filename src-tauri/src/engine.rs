//! Engine installer (SPEC "Engine install", steps 1-8). Resumable and idempotent:
//! each finished step is recorded in `engine.json`; a re-run skips what is done.

use crate::hardware::{self, Gpu};
use crate::net;
use crate::settings;
use crate::util::hidden_command;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, BufReader};

// ---------------------------------------------------------------- engine config (pinned versions)

/// Pinned ComfyUI release (https://github.com/Comfy-Org/ComfyUI/releases). Checked 2026-12-14.
pub const COMFYUI_TAG: &str = "v0.48.0";
pub const COMFYUI_ZIP_URL_BASE: &str = "https://github.com/Comfy-Org/ComfyUI/archive/refs/tags";
pub const GGUF_ZIP_URL: &str = "https://github.com/city96/ComfyUI-GGUF/archive/refs/heads/main.zip";
pub const UV_ZIP_URL: &str =
    "https://github.com/astral-sh/uv/releases/latest/download/uv-x86_64-pc-windows-msvc.zip";
pub const FFMPEG_ZIP_URL: &str =
    "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";
pub const VCREDIST_URL: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";

pub const PYTHON_VERSION: &str = "3.12";
/// ComfyUI's Windows AMD instructions require Python 3.13 for the AMD wheels.
pub const PYTHON_VERSION_ROCM: &str = "3.13";

/// CUDA 12.8 wheels: work with NVIDIA driver 570 and newer.
pub const TORCH_INDEX_CUDA: &str = "https://download.pytorch.org/whl/cu128";
/// CUDA 13.0 wheels: need NVIDIA driver 580 or newer. ComfyUI 0.48 warns that anything below cu130 is slow.
pub const TORCH_INDEX_CUDA13: &str = "https://download.pytorch.org/whl/cu130";
/// First NVIDIA driver major version that can run CUDA 13.0 wheels.
pub const CUDA13_MIN_DRIVER: u32 = 580;
pub const TORCH_INDEX_XPU: &str = "https://download.pytorch.org/whl/xpu";
pub const TORCH_INDEX_CPU: &str = "https://download.pytorch.org/whl/cpu";
/// AMD multi-architecture PyTorch packages (ComfyUI docs/installation.md, "AMD GPUs (Windows, ROCm 10.0)").
pub const TORCH_INDEX_ROCM: &str = "https://stable.repo.amd.com/rocm/whl-next/";
pub const ROCM_TORCH: &str = "2.13.0+rocm10.0.0";
pub const ROCM_TORCHVISION: &str = "0.28.0+rocm10.0.0";
pub const ROCM_TORCHAUDIO: &str = "2.11.0.2+rocm10.0.0";

pub const STEPS: [(&str, &str); 8] = [
    ("vcredist", "Visual C++ runtime"),
    ("uv", "Package tool (uv)"),
    ("python", "Private Python"),
    ("torch", "PyTorch"),
    ("comfyui", "ComfyUI"),
    ("gguf", "GGUF support (ComfyUI-GGUF)"),
    ("ffmpeg", "ffmpeg"),
    ("selftest", "Self-test"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct TorchPlan {
    pub python: String,
    pub index_url: String,
    pub packages: Vec<String>,
}

/// PyTorch index for NVIDIA by driver version text ("616.56"): cu130 from driver 580, else cu128.
/// Unknown or unreadable driver = cu128 (works from driver 570, the app's minimum).
pub fn cuda_index_for_driver(driver: &str) -> &'static str {
    let major: u32 = driver.trim().split('.').next().and_then(|x| x.parse().ok()).unwrap_or(0);
    if major >= CUDA13_MIN_DRIVER {
        TORCH_INDEX_CUDA13
    } else {
        TORCH_INDEX_CUDA
    }
}

/// What to install for a backend ("cuda" | "rocm" | "xpu" | "cpu").
/// `driver`: NVIDIA driver version of the chosen GPU (empty when unknown). Only used for "cuda".
pub fn torch_plan(backend: &str, gfx: Option<&str>, driver: &str) -> Result<TorchPlan, String> {
    let plain = |idx: &str| TorchPlan {
        python: PYTHON_VERSION.into(),
        index_url: idx.into(),
        packages: vec!["torch".into(), "torchvision".into(), "torchaudio".into()],
    };
    match backend {
        "cuda" => Ok(plain(cuda_index_for_driver(driver))),
        "xpu" => Ok(plain(TORCH_INDEX_XPU)),
        "cpu" => Ok(plain(TORCH_INDEX_CPU)),
        "rocm" => {
            let extra = match gfx {
                Some(g) if g.starts_with("gfx") => format!("device-{g}"),
                _ => "device-all".to_string(),
            };
            Ok(TorchPlan {
                python: PYTHON_VERSION_ROCM.into(),
                index_url: TORCH_INDEX_ROCM.into(),
                packages: vec![
                    format!("torch[{extra}]=={ROCM_TORCH}"),
                    format!("torchvision[{extra}]=={ROCM_TORCHVISION}"),
                    format!("torchaudio=={ROCM_TORCHAUDIO}"),
                ],
            })
        }
        other => Err(format!("No PyTorch build for backend '{other}'")),
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub backend: String,
    pub gfx: Option<String>,
    pub torch: TorchPlan,
}

/// Pick the engine backend. FRAMELY_FORCE_CPU=1 -> "cpu". Else the first selected supported GPU.
pub fn plan_from_gpus(gpus: &[Gpu], selected: &[u32]) -> Result<Plan, String> {
    let (backend, gfx, driver) = if hardware::force_cpu() {
        ("cpu".to_string(), None, String::new())
    } else {
        let pick = selected
            .iter()
            .filter_map(|i| gpus.iter().find(|g| g.index == *i))
            .find(|g| g.supported)
            .or_else(|| gpus.iter().find(|g| g.supported));
        match pick {
            Some(g) => (g.backend.clone(), g.gfx.clone(), g.driver.clone()),
            None => {
                return Err(
                    "No supported GPU found. Framely needs an NVIDIA, AMD (RX 7600 or newer) or Intel Arc GPU with 6 GB or more video memory."
                        .into(),
                )
            }
        }
    };
    let torch = torch_plan(&backend, gfx.as_deref(), &driver)?;
    Ok(Plan { backend, gfx, torch })
}

/// The GPUs that may run an engine: supported, among the selected ones (none selected = all supported),
/// and of the backend the engine was installed for (one PyTorch build per install).
/// Used by `start_engines` and by `generate`, so both apply the same rules.
pub fn engine_gpus(gpus: &[Gpu], selected: &[u32], backend: &str) -> Vec<Gpu> {
    let mut chosen: Vec<Gpu> = gpus.iter().filter(|g| g.supported && selected.contains(&g.index)).cloned().collect();
    if chosen.is_empty() {
        chosen = gpus.iter().filter(|g| g.supported).cloned().collect();
    }
    chosen.retain(|g| g.backend == backend);
    chosen
}

// ---------------------------------------------------------------- paths

pub fn uv_exe(dir: &Path) -> PathBuf {
    dir.join("uv.exe")
}
pub fn venv_dir(dir: &Path) -> PathBuf {
    dir.join("venv")
}
pub fn venv_python(dir: &Path) -> PathBuf {
    venv_dir(dir).join("Scripts").join("python.exe")
}
pub fn comfy_dir(dir: &Path) -> PathBuf {
    dir.join("ComfyUI")
}
pub fn ffmpeg_exe(dir: &Path) -> PathBuf {
    dir.join("ffmpeg").join("ffmpeg.exe")
}
fn engine_json_path(dir: &Path) -> PathBuf {
    dir.join("engine.json")
}

// ---------------------------------------------------------------- engine.json

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct EngineJson {
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub steps: BTreeMap<String, String>, // step id -> note (what exactly was installed)
}

pub fn read_engine_json(dir: &Path) -> EngineJson {
    std::fs::read_to_string(engine_json_path(dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_engine_json(dir: &Path, j: &EngineJson) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(engine_json_path(dir), serde_json::to_string_pretty(j)?)?;
    Ok(())
}

/// What a finished step must have recorded for it to count as done with the current config.
pub fn expected_note(step: &str, plan: &Plan) -> String {
    match step {
        "vcredist" => "ok".into(),
        "uv" => "latest".into(),
        "python" => plan.torch.python.clone(),
        "torch" => format!("{}|{}|{}", plan.backend, plan.torch.index_url, plan.torch.packages.join(" ")),
        "comfyui" => COMFYUI_TAG.into(),
        "gguf" => "main".into(),
        "ffmpeg" => "latest".into(),
        "selftest" => format!("{}|{}", plan.backend, COMFYUI_TAG),
        _ => String::new(),
    }
}

fn artifacts_present(step: &str, dir: &Path) -> bool {
    match step {
        "vcredist" => vcruntime_present(),
        "uv" => uv_exe(dir).is_file(),
        "python" => venv_python(dir).is_file(),
        "torch" => venv_dir(dir).join("Lib").join("site-packages").join("torch").is_dir(),
        "comfyui" => comfy_dir(dir).join("main.py").is_file(),
        "gguf" => comfy_dir(dir).join("custom_nodes").join("ComfyUI-GGUF").is_dir(),
        "ffmpeg" => ffmpeg_exe(dir).is_file(),
        _ => true,
    }
}

pub fn step_done(step: &str, dir: &Path, j: &EngineJson, plan: &Plan) -> bool {
    j.steps.get(step).map(|n| *n == expected_note(step, plan)).unwrap_or(false) && artifacts_present(step, dir)
}

fn vcruntime_present() -> bool {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    Path::new(&root).join("System32").join("vcruntime140_1.dll").is_file()
}

// ---------------------------------------------------------------- status + manager

#[derive(Serialize, Clone, Debug)]
pub struct StepStatus {
    pub id: String,
    pub title: String,
    /// "done" | "running" | "waiting" | "error"
    pub state: String,
    pub detail: String,
    pub progress: f64,
}

#[derive(Serialize, Clone, Debug)]
pub struct EngineStatus {
    pub installed: bool,
    pub steps: Vec<StepStatus>,
    pub backend: String,
}

#[derive(Default)]
pub struct EngineManager {
    running: AtomicBool,
    overlay: Mutex<HashMap<String, StepStatus>>,
}

fn title_of(id: &str) -> String {
    STEPS.iter().find(|s| s.0 == id).map(|s| s.1.to_string()).unwrap_or_default()
}

impl EngineManager {
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn status(&self, dir: &Path, plan: Result<&Plan, &str>) -> EngineStatus {
        let overlay = self.overlay.lock().unwrap();
        let running = self.is_running();
        let j = read_engine_json(dir);
        let mut steps = Vec::new();
        for (id, title) in STEPS.iter() {
            // The last setup run only speaks for the present while it runs, or for the step it failed
            // on. Its "done" steps were done for ITS plan; the plan may have changed since (new card).
            if let Some(s) = overlay.get(*id).filter(|s| running || s.state == "error") {
                steps.push(s.clone());
                continue;
            }
            let (state, detail) = match plan {
                Ok(p) if step_done(id, dir, &j, p) => ("done", "Installed".to_string()),
                Ok(_) => ("waiting", String::new()),
                Err(why) => ("waiting", why.to_string()),
            };
            steps.push(StepStatus {
                id: id.to_string(),
                title: title.to_string(),
                state: state.into(),
                detail,
                progress: if state == "done" { 1.0 } else { 0.0 },
            });
        }
        // "Installed" is what is on disk for the current plan, never what a setup run remembers.
        let installed = plan.map(|p| STEPS.iter().all(|(id, _)| step_done(id, dir, &j, p))).unwrap_or(false);
        EngineStatus {
            installed,
            steps,
            backend: plan.map(|p| p.backend.clone()).unwrap_or_else(|_| "unsupported".into()),
        }
    }

    /// Start the installer in the background. Events: engine-progress, engine-done, engine-error.
    pub fn start_install(self: &Arc<Self>, app: AppHandle, client: reqwest::Client, plan: Plan) -> Result<(), String> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err("The engine install is already running.".into());
        }
        self.overlay.lock().unwrap().clear();
        let this = self.clone();
        tokio::spawn(async move {
            let dir = settings::engine_dir();
            let ctx = Ctx { app: app.clone(), mgr: this.clone(), client, dir, plan, last_emit: Mutex::new(Instant::now()) };
            let res = run_all(&ctx).await;
            this.running.store(false, Ordering::SeqCst);
            match res {
                Ok(()) => {
                    let _ = app.emit("engine-done", json!({}));
                }
                Err((step, e)) => {
                    let msg = format!("{e:#}");
                    ctx.report_now(&step, "error", &short(&msg, 600), 0.0);
                    let _ = app.emit("engine-error", json!({ "message": msg, "step": step }));
                }
            }
        });
        Ok(())
    }
}

fn short(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push_str("...");
        t
    }
}

struct Ctx {
    app: AppHandle,
    mgr: Arc<EngineManager>,
    client: reqwest::Client,
    dir: PathBuf,
    plan: Plan,
    last_emit: Mutex<Instant>,
}

impl Ctx {
    fn report_now(&self, id: &str, state: &str, detail: &str, progress: f64) {
        let st = StepStatus {
            id: id.into(),
            title: title_of(id),
            state: state.into(),
            detail: detail.into(),
            progress: progress.clamp(0.0, 1.0),
        };
        self.mgr.overlay.lock().unwrap().insert(id.into(), st.clone());
        let _ = self.app.emit("engine-progress", st);
    }

    /// Throttled (4 per second) progress while running.
    fn report(&self, id: &str, detail: &str, progress: f64) {
        let mut last = self.last_emit.lock().unwrap();
        if last.elapsed() < Duration::from_millis(250) && progress < 1.0 {
            return;
        }
        *last = Instant::now();
        drop(last);
        self.report_now(id, "running", detail, progress);
    }

    fn uv_cmd(&self) -> tokio::process::Command {
        let mut c = hidden_command(uv_exe(&self.dir));
        c.env("UV_PYTHON_INSTALL_DIR", self.dir.join("python"))
            .env("UV_CACHE_DIR", self.dir.join("uv-cache"))
            .env("UV_PYTHON_PREFERENCE", "only-managed")
            .env("UV_HTTP_TIMEOUT", "300")
            .env("UV_NO_PROGRESS", "1")
            .env("NO_COLOR", "1")
            // The user's own Python environments must never leak into the engine.
            .env_remove("VIRTUAL_ENV")
            .env_remove("CONDA_PREFIX")
            .current_dir(&self.dir);
        c
    }
}

async fn run_all(ctx: &Ctx) -> Result<(), (String, anyhow::Error)> {
    std::fs::create_dir_all(&ctx.dir).map_err(|e| ("vcredist".to_string(), e.into()))?;
    let mut j = read_engine_json(&ctx.dir);
    if j.backend != ctx.plan.backend {
        j.backend = ctx.plan.backend.clone();
    }
    for (idx, (id, _)) in STEPS.iter().enumerate() {
        let id = id.to_string();
        if step_done(&id, &ctx.dir, &j, &ctx.plan) {
            ctx.report_now(&id, "done", "Already installed", 1.0);
            continue;
        }
        // A step that has to run invalidates every later step (e.g. a new venv has no torch).
        for (later, _) in STEPS.iter().skip(idx) {
            j.steps.remove(*later);
        }
        let _ = write_engine_json(&ctx.dir, &j);
        ctx.report_now(&id, "running", "Starting...", 0.0);
        let r = match id.as_str() {
            "vcredist" => step_vcredist(ctx).await,
            "uv" => step_uv(ctx).await,
            "python" => step_python(ctx).await,
            "torch" => step_torch(ctx).await,
            "comfyui" => step_comfyui(ctx).await,
            "gguf" => step_gguf(ctx).await,
            "ffmpeg" => step_ffmpeg(ctx).await,
            "selftest" => step_selftest(ctx).await,
            _ => Ok(()),
        };
        if let Err(e) = r {
            return Err((id, e));
        }
        j.steps.insert(id.clone(), expected_note(&id, &ctx.plan));
        write_engine_json(&ctx.dir, &j).map_err(|e| (id.clone(), e))?;
        ctx.report_now(&id, "done", "Installed", 1.0);
    }
    Ok(())
}

// ---------------------------------------------------------------- helpers

fn mb(b: u64) -> String {
    format!("{:.0} MB", b as f64 / 1_048_576.0)
}

async fn download_step(ctx: &Ctx, step: &str, url: &str, dest: &Path, label: &str) -> Result<()> {
    let cancel = AtomicBool::new(false);
    net::download_file(&ctx.client, url, dest, None, None, &cancel, |d, t| {
        let (detail, p) = match t {
            Some(t) if t > 0 => (format!("Downloading {label}: {} of {}", mb(d), mb(t)), d as f64 / t as f64),
            _ => (format!("Downloading {label}: {}", mb(d)), 0.0),
        };
        ctx.report(step, &detail, p.min(0.99));
    })
    .await
    .with_context(|| format!("Could not download {label}. Check your internet connection and try again."))
}

async fn extract_step(
    ctx: &Ctx,
    step: &str,
    zip: &Path,
    dest: &Path,
    strip_root: bool,
    filter: Option<Box<dyn Fn(&str) -> bool + Send>>,
    label: &str,
) -> Result<usize> {
    let (zip, dest) = (zip.to_path_buf(), dest.to_path_buf());
    let (app_ctx_step, label) = (step.to_string(), label.to_string());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(usize, usize)>();
    let h = tokio::task::spawn_blocking(move || {
        let f = filter;
        let fr: Option<&dyn Fn(&str) -> bool> = f.as_deref().map(|b| b as &dyn Fn(&str) -> bool);
        net::unpack_download(&zip, &dest, strip_root, fr, |d, t| {
            let _ = tx.send((d, t));
        })
    });
    while let Some((d, t)) = rx.recv().await {
        let p = if t > 0 { d as f64 / t as f64 } else { 0.0 };
        ctx.report(&app_ctx_step, &format!("Unpacking {label}: {d} of {t} files"), p.min(0.99));
    }
    h.await?
}

/// Run a command, stream its output lines into the step detail and the install log.
async fn run_logged(ctx: &Ctx, step: &str, mut cmd: tokio::process::Command, what: &str) -> Result<()> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
    let log_path = settings::logs_dir().join("engine-install.log");
    std::fs::create_dir_all(settings::logs_dir()).ok();
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).ok();
    let mut child = cmd.spawn().with_context(|| format!("Could not start {what}"))?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    for stream in [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let _ = tx.send(l);
            }
        });
    }
    drop(tx);
    let mut tail: VecDeque<String> = VecDeque::new();
    use std::io::Write;
    if let Some(f) = log.as_mut() {
        let _ = writeln!(f, "\n=== {what} ===");
    }
    while let Some(line) = rx.recv().await {
        if let Some(f) = log.as_mut() {
            let _ = writeln!(f, "{line}");
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        ctx.report(step, &format!("{what}: {}", short(t, 140)), 0.0);
        tail.push_back(t.to_string());
        if tail.len() > 12 {
            tail.pop_front();
        }
    }
    let status = child.wait().await?;
    if !status.success() {
        bail!(
            "{what} failed (exit code {}).\n{}\nFull log: {}",
            status.code().map(|c| c.to_string()).unwrap_or_else(|| "?".into()),
            tail.iter().cloned().collect::<Vec<_>>().join("\n"),
            log_path.display()
        );
    }
    Ok(())
}

// ---------------------------------------------------------------- the 8 steps

/// 1. VC++ runtime.
async fn step_vcredist(ctx: &Ctx) -> Result<()> {
    if vcruntime_present() {
        return Ok(());
    }
    let exe = ctx.dir.join("downloads").join("vc_redist.x64.exe");
    download_step(ctx, "vcredist", VCREDIST_URL, &exe, "Visual C++ runtime").await?;
    ctx.report_now(
        "vcredist",
        "running",
        "Windows will ask for permission to install the Visual C++ runtime. Please click Yes.",
        0.5,
    );
    // The installer needs admin rights: start it through PowerShell with RunAs (UAC prompt).
    let script = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList '/install','/quiet','/norestart' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
        exe.display().to_string().replace('\'', "''")
    );
    let mut cmd = hidden_command("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]);
    let out = cmd.output().await.context("Could not start the Visual C++ installer")?;
    let code = out.status.code().unwrap_or(-1);
    // 0 ok, 3010 ok but reboot suggested, 1638 newer version already installed.
    if !matches!(code, 0 | 3010 | 1638) && !vcruntime_present() {
        // The file may be the problem: the next try downloads it again.
        let _ = std::fs::remove_file(&exe);
        bail!(
            "The Visual C++ runtime install did not finish (code {code}). If you clicked No on the Windows prompt, run Framely setup again and click Yes."
        );
    }
    let _ = std::fs::remove_file(&exe);
    Ok(())
}

/// 2. uv.
async fn step_uv(ctx: &Ctx) -> Result<()> {
    let zip = ctx.dir.join("downloads").join("uv.zip");
    download_step(ctx, "uv", UV_ZIP_URL, &zip, "uv").await?;
    extract_step(ctx, "uv", &zip, &ctx.dir, false, None, "uv").await?;
    if !uv_exe(&ctx.dir).is_file() {
        bail!("uv.exe was not found in the downloaded archive.");
    }
    Ok(())
}

/// The real python.exe behind a path that may go through a junction.
/// uv keeps `cpython-3.12-...` as a junction to `cpython-3.12.16-...`. A venv whose `home` is the
/// junction cannot be started from a session that cannot follow junctions (SSH, WMI), so the venv
/// must point at the versioned folder. `canonicalize` follows junctions; strip the `\\?\` prefix.
pub fn resolve_real_path(p: &Path) -> PathBuf {
    let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = real.to_string_lossy();
    match s.strip_prefix("\\\\?\\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => real,
    }
}

/// Is `p` inside `root`? Both are resolved first (junctions, `..`, `\\?\` prefix, letter case).
pub fn path_is_under(p: &Path, root: &Path) -> bool {
    let norm = |x: &Path| resolve_real_path(x).to_string_lossy().replace('/', "\\").to_lowercase();
    let (p, root) = (norm(p), norm(root));
    let root = root.trim_end_matches('\\');
    p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'\\'
}

/// 3. Private Python + venv.
async fn step_python(ctx: &Ctx) -> Result<()> {
    let py = ctx.plan.torch.python.clone();
    let mut c = ctx.uv_cmd();
    c.args(["python", "install", &py]);
    run_logged(ctx, "python", c, &format!("Installing Python {py}")).await?;
    // Find the interpreter uv installed (same install dir) and use its real folder for the venv.
    // --managed-python / --no-project: never pick the user's own Python or a project .venv.
    let mut find = ctx.uv_cmd();
    find.args(["python", "find", "--managed-python", "--no-project", &py])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let out = find.output().await.context("Could not start uv to find Python")?;
    let found = String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").trim().to_string();
    if !out.status.success() || found.is_empty() {
        bail!(
            "uv could not find the Python it just installed.\n{}",
            short(&String::from_utf8_lossy(&out.stderr), 400)
        );
    }
    let real = resolve_real_path(Path::new(&found));
    let install_dir = ctx.dir.join("python");
    if !real.is_file() || !path_is_under(&real, &install_dir) {
        bail!(
            "uv found a Python outside Framely's own folder ({found}). Framely only uses the Python it installs itself in {}.",
            install_dir.display()
        );
    }
    let target = real.to_string_lossy().to_string();
    let mut c = ctx.uv_cmd();
    c.args(["venv", "--clear", "--python", &target]).arg(venv_dir(&ctx.dir));
    run_logged(ctx, "python", c, "Creating the Python environment").await
}

/// "torch[device-gfx1100]==2.13.0" -> "torch".
fn package_name(spec: &str) -> &str {
    spec.split(|c| c == '[' || c == '=' || c == '<' || c == '>' || c == ' ').next().unwrap_or(spec)
}

/// 4. PyTorch for the backend.
async fn step_torch(ctx: &Ctx) -> Result<()> {
    let t = &ctx.plan.torch;
    ctx.report_now(
        "torch",
        "running",
        "Downloading PyTorch (about 2.5 GB for NVIDIA, less for CPU). This takes a while...",
        0.0,
    );
    let mut c = ctx.uv_cmd();
    c.args(["pip", "install", "--python"]).arg(venv_python(&ctx.dir));
    c.args(&t.packages).args(["--index-url", &t.index_url]);
    // An older engine may already have torch from another index (cu128 -> cu130): same version
    // number, so uv would keep it. Force the swap.
    for p in &t.packages {
        c.args(["--reinstall-package", package_name(p)]);
    }
    run_logged(ctx, "torch", c, "Installing PyTorch").await
}

/// 5. ComfyUI (pinned tag) + its requirements.
async fn step_comfyui(ctx: &Ctx) -> Result<()> {
    let zip = ctx.dir.join("downloads").join(format!("ComfyUI-{COMFYUI_TAG}.zip"));
    let url = format!("{COMFYUI_ZIP_URL_BASE}/{COMFYUI_TAG}.zip");
    download_step(ctx, "comfyui", &url, &zip, "ComfyUI").await?;
    let dest = comfy_dir(&ctx.dir);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).context("Could not remove the old ComfyUI folder")?;
    }
    extract_step(ctx, "comfyui", &zip, &dest, true, None, "ComfyUI").await?;
    if !dest.join("main.py").is_file() {
        bail!("ComfyUI main.py not found after unpacking.");
    }
    let mut c = ctx.uv_cmd();
    c.args(["pip", "install", "--python"]).arg(venv_python(&ctx.dir));
    c.arg("-r").arg(dest.join("requirements.txt"));
    run_logged(ctx, "comfyui", c, "Installing ComfyUI requirements").await
}

/// 6. ComfyUI-GGUF custom node.
async fn step_gguf(ctx: &Ctx) -> Result<()> {
    let zip = ctx.dir.join("downloads").join("ComfyUI-GGUF.zip");
    download_step(ctx, "gguf", GGUF_ZIP_URL, &zip, "ComfyUI-GGUF").await?;
    let dest = comfy_dir(&ctx.dir).join("custom_nodes").join("ComfyUI-GGUF");
    if dest.exists() {
        std::fs::remove_dir_all(&dest).ok();
    }
    extract_step(ctx, "gguf", &zip, &dest, true, None, "ComfyUI-GGUF").await?;
    let req = dest.join("requirements.txt");
    if req.is_file() {
        let mut c = ctx.uv_cmd();
        c.args(["pip", "install", "--python"]).arg(venv_python(&ctx.dir));
        c.arg("-r").arg(&req);
        run_logged(ctx, "gguf", c, "Installing GGUF requirements").await?;
    }
    Ok(())
}

/// 7. ffmpeg (BtbN win64 gpl build). Only ffmpeg.exe is kept.
async fn step_ffmpeg(ctx: &Ctx) -> Result<()> {
    let zip = ctx.dir.join("downloads").join("ffmpeg.zip");
    download_step(ctx, "ffmpeg", FFMPEG_ZIP_URL, &zip, "ffmpeg").await?;
    let dest = ctx.dir.join("ffmpeg");
    std::fs::create_dir_all(&dest).ok();
    let filter: Box<dyn Fn(&str) -> bool + Send> = Box::new(|p: &str| p.ends_with("bin/ffmpeg.exe"));
    let tmp = ctx.dir.join("downloads").join("ffmpeg-unpack");
    let _ = std::fs::remove_dir_all(&tmp);
    extract_step(ctx, "ffmpeg", &zip, &tmp, true, Some(filter), "ffmpeg").await?;
    let src = tmp.join("bin").join("ffmpeg.exe");
    if !src.is_file() {
        bail!("ffmpeg.exe was not found in the downloaded archive.");
    }
    std::fs::copy(&src, ffmpeg_exe(&ctx.dir)).context("Could not save ffmpeg.exe")?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// 8. Self-test: start ComfyUI with --cpu, GET /system_stats must answer 200 and list a device.
async fn step_selftest(ctx: &Ctx) -> Result<()> {
    ctx.report_now("selftest", "running", "Starting ComfyUI for a test run (the first start can take a few minutes)...", 0.1);
    let device = crate::runner::self_test(&ctx.dir, &ctx.plan.backend, |msg| ctx.report("selftest", &msg, 0.3)).await?;
    ctx.report_now("selftest", "running", &format!("ComfyUI answered. Device: {device}"), 0.95);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torch_plans_per_backend() {
        let c = torch_plan("cuda", None, "572.16").unwrap();
        assert_eq!(c.index_url, "https://download.pytorch.org/whl/cu128");
        assert_eq!(c.python, "3.12");
        assert_eq!(c.packages, vec!["torch", "torchvision", "torchaudio"]);
        assert_eq!(torch_plan("cpu", None, "").unwrap().index_url, "https://download.pytorch.org/whl/cpu");
        assert_eq!(torch_plan("xpu", None, "").unwrap().index_url, "https://download.pytorch.org/whl/xpu");
        let r = torch_plan("rocm", Some("gfx1100"), "").unwrap();
        assert_eq!(r.packages[0], "torch[device-gfx1100]==2.13.0+rocm10.0.0");
        assert_eq!(r.packages[1], "torchvision[device-gfx1100]==0.28.0+rocm10.0.0");
        assert_eq!(r.python, "3.13");
        assert!(torch_plan("rocm", None, "").unwrap().packages[0].contains("device-all"));
        assert!(torch_plan("unsupported", None, "").is_err());
    }

    #[test]
    fn engine_gpus_applies_support_selection_and_backend() {
        let gpus = vec![gpu(0, "cuda", true), gpu(1, "cuda", true), gpu(2, "unsupported", false), gpu(3, "rocm", true)];
        let idx = |v: Vec<Gpu>| v.iter().map(|g| g.index).collect::<Vec<_>>();
        // only the selected ones
        assert_eq!(idx(engine_gpus(&gpus, &[1], "cuda")), vec![1]);
        // an unsupported GPU is never allowed, even when selected
        assert_eq!(idx(engine_gpus(&gpus, &[2], "cuda")), vec![0, 1]);
        // nothing selected = every supported GPU of the backend
        assert_eq!(idx(engine_gpus(&gpus, &[], "cuda")), vec![0, 1]);
        // other backend than the installed engine is dropped
        assert_eq!(idx(engine_gpus(&gpus, &[0, 3], "cuda")), vec![0]);
        assert!(engine_gpus(&gpus, &[3], "cuda").is_empty());
        // a GPU index that does not exist is not in the list
        assert!(!idx(engine_gpus(&gpus, &[9], "cuda")).contains(&9));
    }

    #[test]
    fn cuda_index_follows_driver_version() {
        assert_eq!(cuda_index_for_driver("616.56"), "https://download.pytorch.org/whl/cu130");
        assert_eq!(cuda_index_for_driver("580.00"), "https://download.pytorch.org/whl/cu130");
        assert_eq!(cuda_index_for_driver("581"), "https://download.pytorch.org/whl/cu130");
        assert_eq!(cuda_index_for_driver("579.99"), "https://download.pytorch.org/whl/cu128");
        assert_eq!(cuda_index_for_driver("572.16"), "https://download.pytorch.org/whl/cu128");
        assert_eq!(cuda_index_for_driver("570.1"), "https://download.pytorch.org/whl/cu128");
        // unknown driver: safe default
        assert_eq!(cuda_index_for_driver(""), "https://download.pytorch.org/whl/cu128");
        assert_eq!(cuda_index_for_driver("abc"), "https://download.pytorch.org/whl/cu128");
        assert_eq!(torch_plan("cuda", None, "616.56").unwrap().index_url, TORCH_INDEX_CUDA13);
        assert_eq!(torch_plan("cuda", None, "").unwrap().index_url, TORCH_INDEX_CUDA);
        // other backends ignore the driver
        assert_eq!(torch_plan("xpu", None, "616.56").unwrap().index_url, TORCH_INDEX_XPU);
    }

    #[test]
    fn plan_uses_the_driver_of_the_chosen_gpu() {
        if hardware::force_cpu() {
            return;
        }
        let mut g = gpu(0, "cuda", true);
        g.driver = "616.56".into();
        assert_eq!(plan_from_gpus(&[g.clone()], &[0]).unwrap().torch.index_url, TORCH_INDEX_CUDA13);
        g.driver = "572.16".into();
        assert_eq!(plan_from_gpus(&[g], &[0]).unwrap().torch.index_url, TORCH_INDEX_CUDA);
    }

    #[test]
    fn cu128_engine_is_redone_on_new_driver() {
        // Engine.json written by the old app: torch from cu128. New plan (driver 616) wants cu130.
        let old = Plan { backend: "cuda".into(), gfx: None, torch: torch_plan("cuda", None, "572.16").unwrap() };
        let new = Plan { backend: "cuda".into(), gfx: None, torch: torch_plan("cuda", None, "616.56").unwrap() };
        let dir = tempfile::tempdir().unwrap();
        let mut j = EngineJson::default();
        j.steps.insert("torch".into(), expected_note("torch", &old));
        std::fs::create_dir_all(venv_dir(dir.path()).join("Lib").join("site-packages").join("torch")).unwrap();
        assert!(step_done("torch", dir.path(), &j, &old));
        assert!(!step_done("torch", dir.path(), &j, &new));
        assert!(expected_note("torch", &new).contains("cu130"));
        // the selftest note is unchanged by the index, so it is re-run only because torch re-ran (later step)
        assert_eq!(expected_note("python", &old), expected_note("python", &new));
    }

    #[test]
    fn python_must_live_inside_the_engine_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("python");
        let inside = root.join("cpython-3.12.16-windows-x86_64-none").join("python.exe");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, b"x").unwrap();
        let outside = dir.path().join("conda").join("python.exe");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, b"x").unwrap();
        assert!(path_is_under(&inside, &root));
        assert!(!path_is_under(&outside, &root));
        // a sibling folder with the same name start is not "under"
        let sibling = dir.path().join("python-other").join("python.exe");
        std::fs::create_dir_all(sibling.parent().unwrap()).unwrap();
        std::fs::write(&sibling, b"x").unwrap();
        assert!(!path_is_under(&sibling, &root));
        // the root itself is not under itself
        assert!(!path_is_under(&root, &root));
        // `..` tricks are resolved
        let tricky = root.join("..").join("conda").join("python.exe");
        assert!(!path_is_under(&tricky, &root));
    }

    #[test]
    fn package_names_for_reinstall() {
        assert_eq!(package_name("torch"), "torch");
        assert_eq!(package_name("torch[device-gfx1100]==2.13.0+rocm10.0.0"), "torch");
        assert_eq!(package_name("torchaudio==2.11.0.2+rocm10.0.0"), "torchaudio");
    }

    #[cfg(windows)]
    #[test]
    fn junction_is_resolved_to_the_versioned_folder() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("cpython-3.12.16-windows-x86_64-none");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("python.exe"), b"x").unwrap();
        let link = dir.path().join("cpython-3.12-windows-x86_64-none");
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .unwrap();
        assert!(st.status.success(), "mklink failed: {}", String::from_utf8_lossy(&st.stdout));
        let resolved = resolve_real_path(&link.join("python.exe"));
        let s = resolved.to_string_lossy().to_string();
        assert!(s.contains("cpython-3.12.16-"), "{s}");
        assert!(!s.contains("cpython-3.12-windows"), "{s}");
        assert!(!s.starts_with("\\\\?\\"), "{s}");
        // a path that does not exist comes back unchanged
        assert_eq!(resolve_real_path(Path::new("Z:\\nope\\python.exe")), PathBuf::from("Z:\\nope\\python.exe"));
    }

    fn gpu(index: u32, backend: &str, supported: bool) -> Gpu {
        Gpu {
            index,
            name: "x".into(),
            vendor: "nvidia".into(),
            vram_gb: 12.0,
            backend: backend.into(),
            driver: String::new(),
            supported,
            note: String::new(),
            device_index: 0,
            gfx: None,
            cuda_uuid: None,
        }
    }

    #[test]
    fn status_after_setup_follows_a_change_of_graphics_card() {
        let first = Plan { backend: "cpu".into(), gfx: None, torch: torch_plan("cpu", None, "").unwrap() };
        let rocm = Plan { backend: "rocm".into(), gfx: None, torch: torch_plan("rocm", None, "").unwrap() };
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for p in [uv_exe(d), venv_python(d), comfy_dir(d).join("main.py"), ffmpeg_exe(d)] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        std::fs::create_dir_all(venv_dir(d).join("Lib").join("site-packages").join("torch")).unwrap();
        std::fs::create_dir_all(comfy_dir(d).join("custom_nodes").join("ComfyUI-GGUF")).unwrap();
        let mut j = EngineJson::default();
        for (id, _) in STEPS {
            j.steps.insert(id.into(), expected_note(id, &first));
        }
        write_engine_json(d, &j).unwrap();
        // What a finished setup leaves in memory: every step "done".
        let m = EngineManager::default();
        for (id, title) in STEPS {
            m.overlay.lock().unwrap().insert(
                id.into(),
                StepStatus { id: id.into(), title: title.into(), state: "done".into(), detail: String::new(), progress: 1.0 },
            );
        }
        if vcruntime_present() {
            assert!(m.status(d, Ok(&first)).installed);
        }
        let s = m.status(d, Ok(&rocm));
        assert!(!s.installed, "the engine on disk is not built for this card");
        assert_eq!(s.steps.iter().find(|s| s.id == "torch").unwrap().state, "waiting");
        // A failed step is still shown after the run.
        m.overlay.lock().unwrap().get_mut("torch").unwrap().state = "error".into();
        assert_eq!(m.status(d, Ok(&rocm)).steps.iter().find(|s| s.id == "torch").unwrap().state, "error");
    }

    #[test]
    fn plan_picks_selected_supported_gpu() {
        let gpus = vec![gpu(0, "unsupported", false), gpu(1, "cuda", true)];
        if !hardware::force_cpu() {
            let p = plan_from_gpus(&gpus, &[0, 1]).unwrap();
            assert_eq!(p.backend, "cuda");
            assert!(plan_from_gpus(&[gpu(0, "unsupported", false)], &[0]).is_err());
        }
    }

    #[test]
    fn step_done_needs_matching_note() {
        let plan = Plan { backend: "cpu".into(), gfx: None, torch: torch_plan("cpu", None, "").unwrap() };
        let dir = tempfile::tempdir().unwrap();
        let mut j = EngineJson::default();
        std::fs::write(dir.path().join("uv.exe"), b"x").unwrap();
        assert!(!step_done("uv", dir.path(), &j, &plan));
        j.steps.insert("uv".into(), expected_note("uv", &plan));
        assert!(step_done("uv", dir.path(), &j, &plan));
        // Backend change invalidates torch.
        j.steps.insert("torch".into(), expected_note("torch", &plan));
        let site = venv_dir(dir.path()).join("Lib").join("site-packages").join("torch");
        std::fs::create_dir_all(site).unwrap();
        assert!(step_done("torch", dir.path(), &j, &plan));
        let cuda = Plan { backend: "cuda".into(), gfx: None, torch: torch_plan("cuda", None, "572.16").unwrap() };
        assert!(!step_done("torch", dir.path(), &j, &cuda));
    }

    #[test]
    fn status_lists_all_eight_steps() {
        let m = EngineManager::default();
        let dir = tempfile::tempdir().unwrap();
        let s = m.status(dir.path(), Err("no gpu"));
        assert_eq!(s.steps.len(), 8);
        assert!(!s.installed);
        assert_eq!(s.backend, "unsupported");
        assert_eq!(s.steps[0].id, "vcredist");
        assert_eq!(s.steps[7].id, "selftest");
    }
}
