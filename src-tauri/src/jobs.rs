//! Video jobs: fill the workflow template, POST /prompt to ComfyUI, follow progress on /ws,
//! fetch the output, copy it to the output folder, make a thumbnail.

use crate::catalog::{self, Model, Variant};
use crate::gallery;
use crate::runner::{EngineRef, Runner};
use crate::settings::Settings;
use crate::util;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Job {
    pub model_id: String,
    /// "t2v" | "i2v"
    pub mode: String,
    pub prompt: String,
    #[serde(default)]
    pub negative: String,
    #[serde(default)]
    pub image_path: Option<String>,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub fps: u32,
    pub steps: u32,
    #[serde(default)]
    pub seed: Option<u64>,
    pub gpu_index: u32,
}

// ---------------------------------------------------------------- placeholders

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Replace `"{{NAME}}"` placeholders in every string value of a workflow.
/// A string that is exactly one placeholder is replaced by the value itself (numbers stay numbers).
/// Placeholders inside longer text are replaced by the value's text.
pub fn fill_placeholders(template: &Value, vars: &HashMap<String, Value>) -> Value {
    match template {
        Value::String(s) => {
            let t = s.trim();
            if t.starts_with("{{") && t.ends_with("}}") && t.matches("{{").count() == 1 {
                let name = t[2..t.len() - 2].trim();
                if let Some(v) = vars.get(name) {
                    return v.clone();
                }
            }
            if !s.contains("{{") {
                return Value::String(s.clone());
            }
            let mut out = s.clone();
            for (k, v) in vars {
                out = out.replace(&format!("{{{{{k}}}}}"), &value_text(v));
            }
            Value::String(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| fill_placeholders(x, vars)).collect()),
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, v) in o {
                m.insert(k.clone(), fill_placeholders(v, vars));
            }
            Value::Object(m)
        }
        other => other.clone(),
    }
}

/// Names of `{{...}}` placeholders still present after filling (a template bug).
pub fn unfilled_placeholders(v: &Value) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => {
                let mut rest = s.as_str();
                while let Some(a) = rest.find("{{") {
                    let Some(b) = rest[a..].find("}}") else { break };
                    out.push(rest[a + 2..a + b].trim().to_string());
                    rest = &rest[a + b + 2..];
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Value::Object(o) => o.values().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut out);
    out
}

pub fn job_vars(job: &Job, seed: u64, image_name: &str, out_prefix: &str) -> HashMap<String, Value> {
    let mut m = HashMap::new();
    m.insert("PROMPT".into(), json!(job.prompt));
    m.insert("NEG_PROMPT".into(), json!(job.negative));
    m.insert("WIDTH".into(), json!(job.width));
    m.insert("HEIGHT".into(), json!(job.height));
    m.insert("FRAMES".into(), json!(job.frames));
    m.insert("FPS".into(), json!(job.fps));
    m.insert("STEPS".into(), json!(job.steps));
    m.insert("SEED".into(), json!(seed));
    m.insert("IMAGE".into(), json!(image_name));
    m.insert("OUT_PREFIX".into(), json!(out_prefix));
    m
}

/// How many sampling passes the workflow has (Wan 2.2 14B has two). Used for overall percent.
pub fn count_samplers(wf: &Value) -> usize {
    let n = wf
        .as_object()
        .map(|o| {
            o.values()
                .filter(|n| {
                    n.get("class_type")
                        .and_then(|c| c.as_str())
                        .map(|c| c.contains("Sampler") && !c.contains("Select"))
                        .unwrap_or(false)
                })
                .count()
        })
        .unwrap_or(0);
    n.max(1)
}

// ---------------------------------------------------------------- ComfyUI messages

#[derive(Debug, PartialEq)]
pub enum WsEvent {
    Progress { node: String, value: u64, max: u64, prompt_id: Option<String> },
    /// `node` None = the prompt finished.
    Executing { node: Option<String>, prompt_id: Option<String> },
    Error { message: String, prompt_id: Option<String> },
    Other,
}

pub fn parse_ws(v: &Value) -> WsEvent {
    let ty = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let d = v.get("data").cloned().unwrap_or(Value::Null);
    let pid = d.get("prompt_id").and_then(|x| x.as_str()).map(|s| s.to_string());
    match ty {
        "progress" => WsEvent::Progress {
            node: d.get("node").map(value_text).unwrap_or_default(),
            value: d.get("value").and_then(|x| x.as_u64()).unwrap_or(0),
            max: d.get("max").and_then(|x| x.as_u64()).unwrap_or(0),
            prompt_id: pid,
        },
        "executing" => WsEvent::Executing {
            node: d.get("node").filter(|n| !n.is_null()).map(value_text),
            prompt_id: pid,
        },
        "execution_error" => WsEvent::Error {
            message: format!(
                "{}{}",
                d.get("exception_message").and_then(|x| x.as_str()).unwrap_or("ComfyUI reported an error").trim(),
                d.get("node_type").and_then(|x| x.as_str()).map(|n| format!(" (in {n})")).unwrap_or_default()
            ),
            prompt_id: pid,
        },
        "execution_interrupted" => WsEvent::Error { message: "Interrupted".into(), prompt_id: pid },
        _ => WsEvent::Other,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutFile {
    pub filename: String,
    pub subfolder: String,
    pub kind: String,
}

/// Video-like files in a /history entry. Best first: `output` type before `temp`, mp4/webm before gif/webp.
pub fn extract_outputs(entry: &Value) -> Vec<OutFile> {
    let mut v: Vec<OutFile> = Vec::new();
    if let Some(outs) = entry.get("outputs").and_then(|o| o.as_object()) {
        for node in outs.values() {
            let Some(node) = node.as_object() else { continue };
            for list in node.values() {
                let Some(arr) = list.as_array() else { continue };
                for f in arr {
                    let Some(name) = f.get("filename").and_then(|x| x.as_str()) else { continue };
                    if ext_rank(name).is_none() {
                        continue;
                    }
                    v.push(OutFile {
                        filename: name.to_string(),
                        subfolder: f.get("subfolder").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                        kind: f.get("type").and_then(|x| x.as_str()).unwrap_or("output").to_string(),
                    });
                }
            }
        }
    }
    v.sort_by_key(|f| (f.kind != "output", ext_rank(&f.filename).unwrap_or(9)));
    v
}

fn ext_rank(name: &str) -> Option<u8> {
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" => Some(0),
        "webm" => Some(1),
        "mov" | "mkv" => Some(2),
        "gif" => Some(3),
        "webp" => Some(4),
        _ => None,
    }
}

// ---------------------------------------------------------------- manager

struct Handle {
    gpu_index: u32,
    cancel: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

#[derive(Default)]
pub struct JobManager {
    jobs: Mutex<HashMap<String, Handle>>,
    /// One lock per GPU: held while a job is checked, the engine mode is switched and the job is registered.
    gpu_locks: Mutex<HashMap<u32, Arc<tokio::sync::Mutex<()>>>>,
}

struct RunCtx {
    app: AppHandle,
    client: reqwest::Client,
    port: u16,
    /// The engine this job was queued on. When the runner no longer has it, the job is over.
    runner: Runner,
    engine_id: u64,
    job_id: String,
    cancel: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl JobManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserve a GPU for starting a job. Hold the guard from the engine-mode check until `start` has
    /// registered the job, so two `generate` calls cannot switch the same GPU's engine at once.
    pub async fn lock_gpu(&self, gpu_index: u32) -> tokio::sync::OwnedMutexGuard<()> {
        let m = self.gpu_locks.lock().unwrap().entry(gpu_index).or_default().clone();
        m.lock_owned().await
    }

    /// Is a video being made on this GPU right now?
    pub fn running_on(&self, gpu_index: u32) -> bool {
        self.jobs.lock().unwrap().values().any(|h| h.gpu_index == gpu_index)
    }

    /// Is any video being made or waiting?
    pub fn any_running(&self) -> bool {
        !self.jobs.lock().unwrap().is_empty()
    }

    pub fn cancel(&self, job_id: &str) -> Result<(), String> {
        let jobs = self.jobs.lock().unwrap();
        let h = jobs.get(job_id).ok_or("No such running job.")?;
        h.cancel.store(true, Ordering::SeqCst);
        h.notify.notify_one();
        Ok(())
    }

    /// Queue a job that `prepare_job` already accepted. Returns the job id; progress comes as events.
    pub async fn start(
        self: &Arc<Self>,
        app: AppHandle,
        client: reqwest::Client,
        runner: Runner,
        engine: EngineRef,
        model: Model,
        settings: Settings,
        job: Job,
        prepared: Prepared,
    ) -> Result<String, String> {
        let Prepared { template, image_path } = prepared;

        let job_id = util::random_id();
        let cancel = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        self.jobs
            .lock()
            .unwrap()
            .insert(job_id.clone(), Handle { gpu_index: job.gpu_index, cancel: cancel.clone(), notify: notify.clone() });

        let this = self.clone();
        let jid = job_id.clone();
        tokio::spawn(async move {
            let ctx = RunCtx {
                app: app.clone(),
                client,
                port: engine.port,
                runner,
                engine_id: engine.id,
                job_id: jid.clone(),
                cancel,
                notify,
            };
            let res = run_job(&ctx, &template, &model, &settings, &job, image_path).await;
            this.jobs.lock().unwrap().remove(&jid);
            match res {
                Ok(path) => {
                    let _ = app.emit("job-done", json!({ "job_id": jid, "video_path": path.to_string_lossy() }));
                }
                Err(msg) => {
                    let cancelled = msg == "cancelled";
                    let _ = app.emit(
                        "job-error",
                        json!({ "job_id": jid, "message": if cancelled { "Cancelled".to_string() } else { msg }, "cancelled": cancelled }),
                    );
                }
            }
        });
        Ok(job_id)
    }
}

/// A job that passed every check that does not need the engine.
pub struct Prepared {
    pub template: Value,
    pub image_path: Option<String>,
}

/// Checks that need no engine: sizes, prompt, mode, workflow name, photo. Returns (workflow path, photo).
/// Run this BEFORE touching the engine, so a bad job never restarts a ready engine.
pub fn validate_job(model: &Model, variant: &Variant, job: &Job) -> Result<(String, Option<String>), String> {
    if job.width == 0 || job.height == 0 || job.frames == 0 || job.fps == 0 || job.steps == 0 {
        return Err("Width, height, frames, fps and steps must be above zero.".into());
    }
    if job.prompt.trim().is_empty() {
        return Err("Write a prompt first.".into());
    }
    if !model.modes.iter().any(|m| *m == job.mode) {
        return Err(format!("{} does not support {} mode.", model.name, job.mode));
    }
    let wf_rel = variant
        .workflow
        .get(&job.mode)
        .ok_or_else(|| format!("No workflow for {} in this version.", job.mode))?
        .clone();
    let image_path = if job.mode == "i2v" {
        let p = job.image_path.clone().filter(|p| !p.is_empty()).ok_or("Pick a photo for image-to-video.")?;
        if !Path::new(&p).is_file() {
            return Err(format!("Photo not found: {p}"));
        }
        Some(p)
    } else {
        None
    };
    Ok((wf_rel, image_path))
}

/// `validate_job` plus loading the workflow template. `remote_catalog`: the catalog came from the
/// remote, so its workflow is the one that belongs to it.
pub async fn prepare_job(
    client: &reqwest::Client,
    model: &Model,
    variant: &Variant,
    job: &Job,
    remote_catalog: bool,
) -> Result<Prepared, String> {
    let (wf_rel, image_path) = validate_job(model, variant, job)?;
    let template = catalog::load_workflow(client, &wf_rel, remote_catalog).await?;
    Ok(Prepared { template, image_path })
}

// ---------------------------------------------------------------- the run

fn base(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

async fn upload_image(ctx: &RunCtx, path: &str) -> Result<String, String> {
    let bytes = tokio::fs::read(path).await.map_err(|e| format!("cannot read photo: {e}"))?;
    let name = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "input.png".into());
    // Unique name so two jobs never share (and overwrite) one input file.
    let name = format!("framely_{}_{}", ctx.job_id, name);
    let part = reqwest::multipart::Part::bytes(bytes).file_name(name);
    let form = reqwest::multipart::Form::new().part("image", part).text("overwrite", "true");
    let r = ctx
        .client
        .post(format!("{}/upload/image", base(ctx.port)))
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("could not upload the photo: {e}"))?;
    if !r.status().is_success() {
        return Err(format!("photo upload failed (HTTP {})", r.status().as_u16()));
    }
    let v: Value = r.json().await.map_err(|e| e.to_string())?;
    let n = v.get("name").and_then(|x| x.as_str()).ok_or("upload answer had no file name")?;
    let sub = v.get("subfolder").and_then(|x| x.as_str()).unwrap_or("");
    Ok(if sub.is_empty() { n.to_string() } else { format!("{sub}/{n}") })
}

async fn submit_prompt(ctx: &RunCtx, wf: &Value, client_id: &str) -> Result<String, String> {
    let r = ctx
        .client
        .post(format!("{}/prompt", base(ctx.port)))
        .json(&json!({ "prompt": wf, "client_id": client_id }))
        .send()
        .await
        .map_err(|e| format!("could not reach ComfyUI: {e}"))?;
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = v
            .pointer("/error/message")
            .and_then(|x| x.as_str())
            .unwrap_or("ComfyUI rejected the job");
        let mut detail = String::new();
        if let Some(ne) = v.get("node_errors").and_then(|x| x.as_object()) {
            for (node, e) in ne {
                if let Some(errs) = e.get("errors").and_then(|x| x.as_array()) {
                    for er in errs {
                        detail.push_str(&format!(
                            " [node {node}: {}]",
                            er.get("message").and_then(|m| m.as_str()).unwrap_or("error")
                        ));
                    }
                }
            }
        }
        return Err(format!("{msg}.{detail}"));
    }
    v.get("prompt_id")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "ComfyUI did not return a prompt id".into())
}

/// One look at `/history`.
enum Poll {
    Entry(Value),
    /// Not in the history yet (or no usable answer: a busy engine may answer late).
    NotYet,
    /// Nothing listens on the port any more.
    Unreachable,
}

async fn history_entry(client: &reqwest::Client, port: u16, prompt_id: &str) -> Poll {
    let sent = client
        .get(format!("{}/history/{prompt_id}", base(port)))
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    let r = match sent {
        Ok(r) => r,
        Err(e) if e.is_connect() => return Poll::Unreachable,
        Err(_) => return Poll::NotYet,
    };
    match r.json::<Value>().await.ok().and_then(|v| v.get(prompt_id).cloned()) {
        Some(h) => Poll::Entry(h),
        None => Poll::NotYet,
    }
}

/// Polls in a row (4 s apart) without a connection before a job gives up on an engine whose process
/// still runs. A crashed process is noticed by the runner long before this.
const MAX_UNREACHABLE_POLLS: u32 = 30;

fn engine_gone_message(gpu_index: u32) -> String {
    format!(
        "The engine stopped while this video was being made (it may have run out of memory). Start it again on the Create screen. Log: {}",
        crate::settings::logs_dir().join(format!("engine-{gpu_index}.log")).display()
    )
}

async fn vram_used_gb(ctx: &RunCtx) -> Option<f64> {
    let r = ctx
        .client
        .get(format!("{}/system_stats", base(ctx.port)))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .ok()?;
    let v: Value = r.json().await.ok()?;
    let d = v.get("devices")?.as_array()?.first()?;
    let total = d.get("vram_total")?.as_f64()?;
    let free = d.get("vram_free")?.as_f64()?;
    Some(util::round1(((total - free).max(0.0)) / util::GIB))
}

/// Cancel on the ComfyUI side: drop it from the queue, then interrupt it if it is the one running.
/// With a `prompt_id` in the body ComfyUI (0.48.0, server.py) stops only that job, never the next one.
async fn cancel_remote(client: &reqwest::Client, port: u16, prompt_id: &str) {
    let _ = client
        .post(format!("{}/queue", base(port)))
        .json(&json!({ "delete": [prompt_id] }))
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    let _ = client
        .post(format!("{}/interrupt", base(port)))
        .json(&json!({ "prompt_id": prompt_id }))
        .timeout(Duration::from_secs(5))
        .send()
        .await;
}

async fn run_job(
    ctx: &RunCtx,
    template: &Value,
    model: &Model,
    settings: &Settings,
    job: &Job,
    image_path: Option<String>,
) -> Result<PathBuf, String> {
    let seed = job.seed.unwrap_or_else(|| {
        use rand::Rng;
        rand::thread_rng().gen_range(0..999_999_999_999_999u64)
    });
    let emit_progress = |step: u64, total: u64, percent: f64, vram: Option<f64>| {
        let _ = ctx.app.emit(
            "job-progress",
            json!({
                "job_id": ctx.job_id, "step": step, "total_steps": total,
                "percent": (percent * 10.0).round() / 10.0, "vram_used_gb": vram.unwrap_or(0.0)
            }),
        );
    };
    emit_progress(0, job.steps as u64, 0.0, None);

    let image_name = match &image_path {
        Some(p) => upload_image(ctx, p).await?,
        None => String::new(),
    };
    let out_prefix = format!("framely_{}", ctx.job_id);
    let vars = job_vars(job, seed, &image_name, &out_prefix);
    // Check the template (not the result): the user's own prompt may contain braces.
    let left: Vec<String> = unfilled_placeholders(template).into_iter().filter(|n| !vars.contains_key(n)).collect();
    let wf = fill_placeholders(template, &vars);
    if !left.is_empty() {
        return Err(format!("The workflow template has unknown placeholders: {}", left.join(", ")));
    }
    let n_samplers = count_samplers(&wf);

    // Connect the websocket first so no message is missed.
    let client_id = util::random_id();
    let ws_url = format!("ws://127.0.0.1:{}/ws?clientId={client_id}", ctx.port);
    let mut ws = tokio_tungstenite::connect_async(ws_url.as_str()).await.ok().map(|x| x.0);

    if ctx.cancel.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    let prompt_id = submit_prompt(ctx, &wf, &client_id).await?;

    let mut seen_nodes: Vec<String> = Vec::new();
    let mut last_vram = Instant::now() - Duration::from_secs(10);
    let mut vram: Option<f64> = None;
    let mut poll = tokio::time::interval(Duration::from_secs(4));
    poll.tick().await;
    let mut finished = false;
    let mut unreachable = 0u32;

    while !finished {
        if ctx.cancel.load(Ordering::SeqCst) {
            cancel_remote(&ctx.client, ctx.port, &prompt_id).await;
            return Err("cancelled".into());
        }
        if !ctx.runner.is_alive(job.gpu_index, ctx.engine_id) {
            return Err(engine_gone_message(job.gpu_index));
        }
        let ws_next = async {
            match ws.as_mut() {
                Some(w) => w.next().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = ctx.notify.notified() => { /* loop re-checks the cancel flag */ }
            _ = poll.tick() => {
                // Source of truth if a websocket message is missed.
                match history_entry(&ctx.client, ctx.port, &prompt_id).await {
                    Poll::Entry(h) => {
                        unreachable = 0;
                        if h.pointer("/status/status_str").and_then(|s| s.as_str()) == Some("error") {
                            return Err(history_error(&h));
                        }
                        if !extract_outputs(&h).is_empty() { finished = true; }
                    }
                    Poll::NotYet => unreachable = 0,
                    Poll::Unreachable => {
                        unreachable += 1;
                        if unreachable >= MAX_UNREACHABLE_POLLS {
                            return Err(engine_gone_message(job.gpu_index));
                        }
                    }
                }
            }
            msg = ws_next => {
                match msg {
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) => {
                        let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
                        match parse_ws(&v) {
                            WsEvent::Progress { node, value, max, prompt_id: p } => {
                                if p.as_deref().map(|p| p == prompt_id).unwrap_or(true) && max > 0 {
                                    if !seen_nodes.contains(&node) { seen_nodes.push(node.clone()); }
                                    let idx = seen_nodes.iter().position(|n| *n == node).unwrap_or(0).min(n_samplers - 1);
                                    let pct = ((idx as f64 + value as f64 / max as f64) / n_samplers as f64) * 100.0;
                                    if last_vram.elapsed() > Duration::from_secs(2) {
                                        vram = vram_used_gb(ctx).await;
                                        last_vram = Instant::now();
                                    }
                                    emit_progress(value, max, pct.min(99.0), vram);
                                }
                            }
                            WsEvent::Executing { node: None, prompt_id: p } => {
                                if p.as_deref().map(|p| p == prompt_id).unwrap_or(false) { finished = true; }
                            }
                            WsEvent::Error { message, prompt_id: p } => {
                                if p.as_deref().map(|p| p == prompt_id).unwrap_or(true) {
                                    if message == "Interrupted" && ctx.cancel.load(Ordering::SeqCst) {
                                        return Err("cancelled".into());
                                    }
                                    return Err(message);
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(_)) => {} // binary preview frames, pings
                    Some(Err(_)) | None => { ws = None; } // fall back to polling
                }
            }
        }
    }

    // Fetch the result.
    let entry = {
        let mut got = None;
        for _ in 0..10 {
            if let Poll::Entry(h) = history_entry(&ctx.client, ctx.port, &prompt_id).await {
                if !extract_outputs(&h).is_empty() {
                    got = Some(h);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        got.ok_or("ComfyUI finished but returned no video file. The workflow may not save a video.")?
    };
    let outs = extract_outputs(&entry);
    let best = outs.first().ok_or("no video in the result")?;
    let ext = best.filename.rsplit('.').next().unwrap_or("mp4").to_ascii_lowercase();
    let out_dir = PathBuf::from(&settings.output_dir);
    tokio::fs::create_dir_all(&out_dir).await.map_err(|e| format!("cannot create the output folder: {e}"))?;
    let name = format!("{}_{}_{}", util::stamp_from_secs(util::now_secs()), safe_name(&model.id), seed);
    let dest = unique_path(&out_dir, &name, &ext);

    let resp = ctx
        .client
        .get(format!("{}/view", base(ctx.port)))
        .query(&[("filename", best.filename.as_str()), ("subfolder", best.subfolder.as_str()), ("type", best.kind.as_str())])
        .send()
        .await
        .map_err(|e| format!("could not fetch the video: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("could not fetch the video (HTTP {})", resp.status().as_u16()));
    }
    let mut file = tokio::fs::File::create(&dest).await.map_err(|e| format!("cannot save the video: {e}"))?;
    let mut stream = resp.bytes_stream();
    while let Some(c) = stream.next().await {
        let c = c.map_err(|e| format!("download of the video was interrupted: {e}"))?;
        file.write_all(&c).await.map_err(|e| e.to_string())?;
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);

    gallery::write_sidecar(&dest, &model.id, job, seed);
    let _ = gallery::make_thumb(&dest).await; // best effort
    emit_progress(job.steps as u64, job.steps as u64, 100.0, vram);
    Ok(dest)
}

fn history_error(h: &Value) -> String {
    if let Some(msgs) = h.pointer("/status/messages").and_then(|m| m.as_array()) {
        for m in msgs {
            if m.get(0).and_then(|x| x.as_str()) == Some("execution_error") {
                if let Some(t) = m.pointer("/1/exception_message").and_then(|x| x.as_str()) {
                    return t.trim().to_string();
                }
            }
        }
    }
    "ComfyUI reported an error while making the video.".into()
}

pub fn safe_name(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut p = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem}-{n}.{ext}"));
        n += 1;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        Job {
            model_id: "wan22-ti2v-5b".into(),
            mode: "i2v".into(),
            prompt: "a \"quoted\" cat {{NOT_A_VAR}}".into(),
            negative: "blurry".into(),
            image_path: None,
            width: 1280,
            height: 704,
            frames: 121,
            fps: 24,
            steps: 20,
            seed: Some(42),
            gpu_index: 0,
        }
    }

    fn model_with(workflow_modes: &[&str]) -> (Model, Variant) {
        let variant = Variant {
            id: "v".into(),
            label: "v".into(),
            min_vram_gb: 0.0,
            rec_vram_gb: 0.0,
            min_ram_gb: 0.0,
            rec_ram_gb: 0.0,
            files: vec![],
            workflow: workflow_modes.iter().map(|m| (m.to_string(), format!("workflows/{m}.json"))).collect(),
            defaults: Value::Null,
            extra: Default::default(),
        };
        let model = Model {
            id: "wan22-ti2v-5b".into(),
            name: "Wan".into(),
            modes: vec!["t2v".into(), "i2v".into()],
            backends: vec!["cuda".into()],
            variants: vec![variant.clone()],
            extra: Default::default(),
        };
        (model, variant)
    }

    #[test]
    fn bad_jobs_are_rejected_before_the_engine_is_touched() {
        let (m, v) = model_with(&["t2v", "i2v"]);
        let mut j = job();
        j.mode = "t2v".into();
        assert_eq!(validate_job(&m, &v, &j).unwrap(), ("workflows/t2v.json".to_string(), None));
        let mut bad = j.clone();
        bad.prompt = "   ".into();
        assert!(validate_job(&m, &v, &bad).unwrap_err().contains("prompt"));
        let mut bad = j.clone();
        bad.width = 0;
        assert!(validate_job(&m, &v, &bad).unwrap_err().contains("above zero"));
        let mut bad = j.clone();
        bad.mode = "v2v".into();
        assert!(validate_job(&m, &v, &bad).unwrap_err().contains("does not support"));
        // i2v without a photo, and with a photo that is not there
        let mut bad = j.clone();
        bad.mode = "i2v".into();
        assert!(validate_job(&m, &v, &bad).unwrap_err().contains("photo"));
        bad.image_path = Some("C:\\definitely\\missing.png".into());
        assert!(validate_job(&m, &v, &bad).unwrap_err().contains("not found"));
        // a variant with no workflow for the mode
        let (m2, v2) = model_with(&["i2v"]);
        assert!(validate_job(&m2, &v2, &j).unwrap_err().contains("No workflow"));
        // a real photo passes
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("a.png");
        std::fs::write(&img, b"x").unwrap();
        let mut ok = j.clone();
        ok.mode = "i2v".into();
        ok.image_path = Some(img.to_string_lossy().to_string());
        let (wf, image) = validate_job(&m, &v, &ok).unwrap();
        assert_eq!(wf, "workflows/i2v.json");
        assert_eq!(image.as_deref(), Some(img.to_string_lossy().as_ref()));
    }

    /// A tiny server that records each request (first line + body) and answers 200 "{}".
    async fn record_requests() -> (u16, Arc<Mutex<Vec<(String, String)>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= len || n == 0 {
                            let first = head.lines().next().unwrap_or("").to_string();
                            seen2.lock().unwrap().push((first, body.to_string()));
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
            }
        });
        (port, seen)
    }

    #[tokio::test]
    async fn stop_interrupts_only_its_own_prompt() {
        let (port, seen) = record_requests().await;
        cancel_remote(&reqwest::Client::new(), port, "abc-123").await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].0.starts_with("POST /queue "), "{:?}", seen[0]);
        assert!(seen[1].0.starts_with("POST /interrupt "), "{:?}", seen[1]);
        let body: Value = serde_json::from_str(&seen[1].1).unwrap();
        assert_eq!(body, json!({ "prompt_id": "abc-123" }), "a bare /interrupt would stop whatever runs now");
    }

    #[tokio::test]
    async fn history_poll_tells_a_dead_port_from_a_waiting_engine() {
        let (port, _seen) = record_requests().await;
        let client = reqwest::Client::new();
        assert!(matches!(history_entry(&client, port, "p").await, Poll::NotYet));
        let dead = crate::runner::free_port().unwrap();
        assert!(matches!(history_entry(&client, dead, "p").await, Poll::Unreachable));
    }

    #[tokio::test]
    async fn one_gpu_is_reserved_by_one_start_at_a_time() {
        let jm = Arc::new(JobManager::new());
        let first = jm.lock_gpu(0).await;
        // another GPU is independent
        drop(jm.lock_gpu(1).await);
        let jm2 = jm.clone();
        let second = tokio::spawn(async move { drop(jm2.lock_gpu(0).await) });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!second.is_finished(), "second start must wait while GPU 0 is reserved");
        drop(first);
        tokio::time::timeout(Duration::from_secs(2), second).await.unwrap().unwrap();
    }

    #[test]
    fn whole_string_placeholders_keep_their_type() {
        let tpl = json!({
            "3": { "class_type": "KSampler", "inputs": { "seed": "{{SEED}}", "steps": "{{STEPS}}", "cfg": 5.0 } },
            "6": { "class_type": "CLIPTextEncode", "inputs": { "text": "{{PROMPT}}" } },
            "7": { "class_type": "CLIPTextEncode", "inputs": { "text": "{{NEG_PROMPT}}" } },
            "8": { "class_type": "EmptyLatent", "inputs": { "width": "{{WIDTH}}", "height": "{{HEIGHT}}", "length": "{{FRAMES}}" } },
            "9": { "class_type": "CreateVideo", "inputs": { "fps": "{{FPS}}" } },
            "10": { "class_type": "LoadImage", "inputs": { "image": "{{IMAGE}}" } },
            "11": { "class_type": "SaveVideo", "inputs": { "filename_prefix": "{{OUT_PREFIX}}", "list": ["{{WIDTH}}", "x"] } }
        });
        let j = job();
        let out = fill_placeholders(&tpl, &job_vars(&j, 42, "cat.png", "framely_abc"));
        assert_eq!(out["3"]["inputs"]["seed"], json!(42));
        assert!(out["3"]["inputs"]["seed"].is_number());
        assert_eq!(out["3"]["inputs"]["steps"], json!(20));
        assert_eq!(out["3"]["inputs"]["cfg"], json!(5.0));
        assert_eq!(out["6"]["inputs"]["text"], json!("a \"quoted\" cat {{NOT_A_VAR}}"));
        assert_eq!(out["7"]["inputs"]["text"], json!("blurry"));
        assert_eq!(out["8"]["inputs"]["width"], json!(1280));
        assert_eq!(out["8"]["inputs"]["length"], json!(121));
        assert_eq!(out["9"]["inputs"]["fps"], json!(24));
        assert_eq!(out["10"]["inputs"]["image"], json!("cat.png"));
        assert_eq!(out["11"]["inputs"]["filename_prefix"], json!("framely_abc"));
        assert_eq!(out["11"]["inputs"]["list"][0], json!(1280));
        // The user's own "{{...}}" text is not a workflow placeholder bug unless it is in the workflow.
        assert_eq!(unfilled_placeholders(&out), vec!["NOT_A_VAR".to_string()]);
    }

    #[test]
    fn embedded_placeholder_becomes_text() {
        let tpl = json!({ "a": { "inputs": { "filename_prefix": "video/{{OUT_PREFIX}}_{{SEED}}" } } });
        let out = fill_placeholders(&tpl, &job_vars(&job(), 7, "", "p"));
        assert_eq!(out["a"]["inputs"]["filename_prefix"], json!("video/p_7"));
    }

    #[test]
    fn unknown_placeholder_is_reported() {
        let tpl = json!({ "a": { "inputs": { "x": "{{WHATEVER}}" } } });
        let out = fill_placeholders(&tpl, &job_vars(&job(), 1, "", "p"));
        assert_eq!(unfilled_placeholders(&out), vec!["WHATEVER".to_string()]);
    }

    #[test]
    fn sampler_count_ignores_selectors() {
        let wf = json!({
            "1": {"class_type": "KSamplerAdvanced"}, "2": {"class_type": "KSamplerAdvanced"},
            "3": {"class_type": "KSamplerSelect"}, "4": {"class_type": "SaveVideo"}
        });
        assert_eq!(count_samplers(&wf), 2);
        assert_eq!(count_samplers(&json!({})), 1);
    }

    #[test]
    fn ws_messages() {
        let p = parse_ws(&json!({"type":"progress","data":{"value":3,"max":20,"prompt_id":"p1","node":"57"}}));
        assert_eq!(p, WsEvent::Progress { node: "57".into(), value: 3, max: 20, prompt_id: Some("p1".into()) });
        let d = parse_ws(&json!({"type":"executing","data":{"node":null,"prompt_id":"p1"}}));
        assert_eq!(d, WsEvent::Executing { node: None, prompt_id: Some("p1".into()) });
        let e = parse_ws(&json!({"type":"execution_error","data":{"prompt_id":"p1","exception_message":"Out of memory ","node_type":"KSampler"}}));
        assert_eq!(e, WsEvent::Error { message: "Out of memory (in KSampler)".into(), prompt_id: Some("p1".into()) });
        assert_eq!(parse_ws(&json!({"type":"status","data":{}})), WsEvent::Other);
    }

    #[test]
    fn output_extraction_prefers_output_mp4() {
        let h = json!({ "outputs": {
            "9": { "images": [ {"filename":"prev.webp","subfolder":"","type":"temp"} ] },
            "12": { "images": [ {"filename":"framely_x_00001_.mp4","subfolder":"video","type":"output"}, {"filename":"x.png","subfolder":"","type":"output"} ], "animated": [true] }
        }});
        let o = extract_outputs(&h);
        assert_eq!(o[0], OutFile { filename: "framely_x_00001_.mp4".into(), subfolder: "video".into(), kind: "output".into() });
        assert_eq!(o.len(), 2);
        assert!(extract_outputs(&json!({"outputs":{}})).is_empty());
    }
}
