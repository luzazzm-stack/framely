//! Model catalog: load (remote first, bundled fallback) and compute fit per GPU.

use crate::hardware::Gpu;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// Raw catalog on GitHub. The bundled copy is the fallback. Env `FRAMELY_CATALOG_URL` overrides.
/// If the URL cannot be reached, the bundled copy is used.
pub const CATALOG_URL: &str = "https://raw.githubusercontent.com/luzazzm-stack/framely/main/catalog/catalog.json";
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(4);

/// VRAM / RAM reported by Windows is slightly below the marketing size (16 GB RAM shows 15.8).
pub const VRAM_TOLERANCE_GB: f64 = 0.1;
pub const RAM_TOLERANCE_GB: f64 = 0.75;
/// Low-memory mode needs at least this much RAM (Windows, ComfyUI and the working buffers still need room).
pub const LOW_MEMORY_MIN_RAM_GB: f64 = 16.0;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileSpec {
    pub url: String,
    pub dest: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Variant {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub min_vram_gb: f64,
    #[serde(default)]
    pub rec_vram_gb: f64,
    #[serde(default)]
    pub min_ram_gb: f64,
    #[serde(default)]
    pub rec_ram_gb: f64,
    #[serde(default)]
    pub files: Vec<FileSpec>,
    #[serde(default)]
    pub workflow: BTreeMap<String, String>,
    #[serde(default)]
    pub defaults: Value,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub modes: Vec<String>,
    #[serde(default)]
    pub backends: Vec<String>,
    #[serde(default)]
    pub variants: Vec<Variant>,
    /// maker, license, description, audio, and anything else the UI wants: passed through.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Catalog {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub models: Vec<Model>,
}

// ---------------------------------------------------------------- fit logic

#[derive(Debug, Clone, PartialEq)]
pub struct Fit {
    /// "well" | "slow" | "no"
    pub fit: &'static str,
    pub reason: String,
    pub variant: Option<String>,
    /// Runs only in low-memory mode: the model is read from the SSD instead of RAM (slow, heavy on the PC).
    pub low_memory: bool,
    /// Why a "no" is a "no": "ram" | "vram" | "other". Empty when the fit is not "no".
    pub blocker: &'static str,
}

fn rank(f: &str) -> u8 {
    match f {
        "well" => 2,
        "slow" => 1,
        _ => 0,
    }
}

/// Fit of one variant on one machine. Returns ("well"|"slow"|"no", reason, low_memory).
///
/// `models_on_ssd`: the models folder is on an SSD. A variant that fails ONLY on RAM (video memory
/// is fine, and the PC has at least 16 GB RAM) then runs in low-memory mode: fit "slow", `low_memory` true. On a hard disk it stays
/// "no", and the reason says an SSD would make it possible.
pub fn fit_variant(v: &Variant, vram_gb: f64, ram_gb: f64, models_on_ssd: bool) -> (&'static str, String, bool) {
    let vram = vram_gb + VRAM_TOLERANCE_GB;
    let ram = ram_gb + RAM_TOLERANCE_GB;
    if vram < v.min_vram_gb {
        return (
            "no",
            format!("Needs at least {:.0} GB video memory. Your GPU has {:.1} GB.", v.min_vram_gb, vram_gb),
            false,
        );
    }
    if ram < v.min_ram_gb {
        let enough_for_low_memory = ram >= LOW_MEMORY_MIN_RAM_GB;
        if !enough_for_low_memory {
            // Too little RAM even for low-memory mode: an SSD would not help, so no SSD hint.
            return (
                "no",
                format!("Needs at least {:.0} GB RAM. Your PC has {:.1} GB.", v.min_ram_gb, ram_gb),
                false,
            );
        }
        if models_on_ssd {
            return (
                "slow",
                format!(
                    "Runs in low-memory mode: reads the model from your SSD instead of RAM. Slower. It normally needs {:.0} GB RAM and your PC has {:.1} GB.",
                    v.min_ram_gb, ram_gb
                ),
                true,
            );
        }
        return (
            "no",
            format!(
                "Needs at least {:.0} GB RAM. Your PC has {:.1} GB. Move your models folder to an SSD (Settings) and it can run in low-memory mode, slowly.",
                v.min_ram_gb, ram_gb
            ),
            false,
        );
    }
    if vram >= v.rec_vram_gb && ram >= v.rec_ram_gb {
        return (
            "well",
            format!("Runs well: {:.0} GB video memory and {:.0} GB RAM are enough.", vram_gb.floor(), ram_gb.floor()),
            false,
        );
    }
    let mut why = Vec::new();
    if vram < v.rec_vram_gb {
        why.push(format!("{:.0} GB video memory is recommended", v.rec_vram_gb));
    }
    if ram < v.rec_ram_gb {
        why.push(format!("{:.0} GB RAM is recommended", v.rec_ram_gb));
    }
    ("slow", format!("Fits, but slower than ideal: {}.", why.join(" and ")), false)
}

/// Variants ordered by quality, best first. Quality is inferred from size: more VRAM needed = higher quality.
fn variants_best_first(m: &Model) -> Vec<&Variant> {
    let mut v: Vec<&Variant> = m.variants.iter().collect();
    v.sort_by(|a, b| {
        b.rec_vram_gb
            .partial_cmp(&a.rec_vram_gb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.min_vram_gb.partial_cmp(&a.min_vram_gb).unwrap_or(std::cmp::Ordering::Equal))
    });
    v
}

/// Fit of a model on one GPU. Picks the best variant that runs "well"; if none, the best that runs "slow".
/// A normal "slow" variant is preferred over a low-memory one (low-memory mode is much heavier on the PC).
pub fn fit_model_on_gpu(m: &Model, gpu: &Gpu, ram_gb: f64, models_on_ssd: bool) -> Fit {
    let no = |reason: String, blocker: &'static str| Fit { fit: "no", reason, variant: None, low_memory: false, blocker };
    if !gpu.supported {
        return no(gpu.note.clone(), "other");
    }
    if !m.backends.iter().any(|b| *b == gpu.backend) {
        return no(format!("This model does not support {} GPUs yet.", backend_label(&gpu.backend)), "other");
    }
    if m.variants.is_empty() {
        return no("No downloadable version in the catalog.".into(), "other");
    }
    let best = variants_best_first(m);
    let mut slow: Option<Fit> = None;
    let mut low: Option<Fit> = None;
    for v in &best {
        let (f, reason, low_memory) = fit_variant(v, gpu.vram_gb, ram_gb, models_on_ssd);
        let fit = Fit { fit: f, reason, variant: Some(v.id.clone()), low_memory, blocker: "" };
        match f {
            "well" => return fit,
            "slow" if low_memory => {
                if low.is_none() {
                    low = Some(fit)
                }
            }
            "slow" => {
                if slow.is_none() {
                    slow = Some(fit)
                }
            }
            _ => {}
        }
    }
    if let Some(s) = slow.or(low) {
        return s;
    }
    // Nothing fits: explain with the lightest variant.
    let lightest = best
        .iter()
        .min_by(|a, b| a.min_vram_gb.partial_cmp(&b.min_vram_gb).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap();
    let (_, reason, _) = fit_variant(lightest, gpu.vram_gb, ram_gb, models_on_ssd);
    no(reason, blocker_of(lightest, gpu.vram_gb, ram_gb))
}

/// What stops a variant: "vram" (video memory is checked first, like `fit_variant`), "ram", or "other".
pub fn blocker_of(v: &Variant, vram_gb: f64, ram_gb: f64) -> &'static str {
    if vram_gb + VRAM_TOLERANCE_GB < v.min_vram_gb {
        "vram"
    } else if ram_gb + RAM_TOLERANCE_GB < v.min_ram_gb {
        "ram"
    } else {
        "other"
    }
}

fn backend_label(b: &str) -> &'static str {
    match b {
        "cuda" => "NVIDIA",
        "rocm" => "AMD",
        "xpu" => "Intel Arc",
        "cpu" => "CPU",
        _ => "this kind of",
    }
}

/// Best fit across all GPUs (the badge on the model card) plus the per-GPU list.
pub fn fit_model(m: &Model, gpus: &[Gpu], ram_gb: f64, models_on_ssd: bool) -> (Fit, Vec<(u32, Fit)>) {
    let per: Vec<(u32, Fit)> = gpus
        .iter()
        .map(|g| (g.index, fit_model_on_gpu(m, g, ram_gb, models_on_ssd)))
        .collect();
    let best = per
        .iter()
        .max_by(|a, b| {
            rank(a.1.fit).cmp(&rank(b.1.fit)).then_with(|| {
                // tie: prefer the GPU with more VRAM
                let va = gpus.iter().find(|g| g.index == a.0).map(|g| g.vram_gb).unwrap_or(0.0);
                let vb = gpus.iter().find(|g| g.index == b.0).map(|g| g.vram_gb).unwrap_or(0.0);
                va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal)
            })
        })
        .map(|x| x.1.clone())
        .unwrap_or(Fit {
            fit: "no",
            reason: "No GPU found.".into(),
            variant: None,
            low_memory: false,
            blocker: "other",
        });
    (best, per)
}

pub fn variant_download_bytes(v: &Variant, models_dir: &Path) -> u64 {
    v.files
        .iter()
        .map(|f| {
            let p = models_dir.join(&f.dest);
            match std::fs::metadata(&p) {
                Ok(m) if f.size == 0 || m.len() == f.size => 0,
                _ => f.size,
            }
        })
        .sum()
}

/// The variant with the smallest download (variants with unknown size 0 are ignored unless all are 0).
/// Used for the size on a card when nothing fits, so it never says "0 GB".
pub fn lightest_variant(m: &Model) -> Option<&Variant> {
    let total = |v: &Variant| v.files.iter().map(|f| f.size).sum::<u64>();
    m.variants
        .iter()
        .filter(|v| total(v) > 0)
        .min_by_key(|v| total(v))
        .or_else(|| m.variants.iter().min_by(|a, b| a.min_vram_gb.partial_cmp(&b.min_vram_gb).unwrap_or(std::cmp::Ordering::Equal)))
}

/// Does this variant run in low-memory mode on this GPU? (Same rule as the fit.)
pub fn variant_low_memory(v: &Variant, gpu: &Gpu, ram_gb: f64, models_on_ssd: bool) -> bool {
    gpu.supported && fit_variant(v, gpu.vram_gb, ram_gb, models_on_ssd).2
}

/// The catalog the UI gets: every model plus fit, reason, chosen_variant, installed, download_gb, low_memory.
/// `in_use`: the GPUs that run engines (`engine::engine_gpus`); the model's own fit and chosen version
/// come from these only, `fit_per_gpu` lists every GPU.
/// `models_on_ssd`: the models folder is on an SSD (see `hardware::path_on_ssd`).
pub fn annotate(
    cat: &Catalog,
    gpus: &[Gpu],
    in_use: &[Gpu],
    ram_gb: f64,
    models_dir: &Path,
    models_on_ssd: bool,
    source: &str,
) -> Value {
    let mut models = Vec::new();
    for m in &cat.models {
        let (fit, _) = fit_model(m, in_use, ram_gb, models_on_ssd);
        let (_, per) = fit_model(m, gpus, ram_gb, models_on_ssd);
        // A version whose files the catalog has changed since counts as not installed: Install then
        // fetches what is missing.
        let installed_variant = crate::downloads::installed_variant(models_dir, &m.id).filter(|id| {
            m.variants.iter().find(|v| &v.id == id).map(|v| crate::downloads::files_present(models_dir, v)).unwrap_or(true)
        });
        let chosen = fit.variant.clone();
        // Size shown on the card: the chosen variant, or the lightest one when nothing fits.
        let size_variant = chosen
            .as_ref()
            .and_then(|id| m.variants.iter().find(|v| &v.id == id))
            .or_else(|| lightest_variant(m));
        let download_gb = size_variant
            .map(|v| variant_download_bytes(v, models_dir) as f64 / crate::util::GIB)
            .unwrap_or(0.0);
        // Once installed, low-memory mode depends on the variant that is on disk (that is what runs).
        let installed_v = installed_variant.as_ref().and_then(|id| m.variants.iter().find(|v| &v.id == id));
        let per_low: Vec<bool> = per
            .iter()
            .map(|(i, f)| match (installed_v, gpus.iter().find(|g| g.index == *i)) {
                (Some(v), Some(g)) => variant_low_memory(v, g, ram_gb, models_on_ssd),
                _ => f.low_memory,
            })
            .collect();
        let low_memory = match installed_v {
            Some(v) => in_use.iter().any(|g| variant_low_memory(v, g, ram_gb, models_on_ssd)),
            None => fit.low_memory,
        };
        let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
        if let Value::Object(o) = &mut v {
            o.insert("fit".into(), json!(fit.fit));
            o.insert("reason".into(), json!(fit.reason));
            o.insert("chosen_variant".into(), json!(chosen));
            o.insert("low_memory".into(), json!(low_memory));
            o.insert("blocker".into(), json!(fit.blocker));
            o.insert("installed".into(), json!(installed_variant.is_some()));
            o.insert("installed_variant".into(), json!(installed_variant));
            o.insert("download_gb".into(), json!((download_gb * 10.0).round() / 10.0));
            o.insert(
                "fit_per_gpu".into(),
                Value::Array(
                    per.iter()
                        .zip(per_low.iter())
                        .map(|((i, f), low)| {
                            json!({"gpu_index": i, "fit": f.fit, "reason": f.reason, "chosen_variant": f.variant, "low_memory": low})
                        })
                        .collect(),
                ),
            );
        }
        models.push(v);
    }
    json!({ "version": cat.version, "source": source, "models": models })
}

// ---------------------------------------------------------------- loading

static RESOURCE_DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// Called once at startup with the Tauri resource dir (bundle) so we can find `catalog/`.
pub fn set_resource_dir(resource_dir: Option<PathBuf>) {
    let mut v = Vec::new();
    if let Ok(p) = std::env::var("FRAMELY_CATALOG_DIR") {
        v.push(PathBuf::from(p));
    }
    if let Some(r) = resource_dir {
        // `../catalog/**` in tauri.conf.json bundles to `_up_/catalog`.
        v.push(r.join("_up_").join("catalog"));
        v.push(r.join("catalog"));
    }
    // Dev: running from the repo.
    v.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("catalog"));
    let _ = RESOURCE_DIRS.set(v);
}

pub fn bundled_dir() -> Option<PathBuf> {
    RESOURCE_DIRS
        .get()?
        .iter()
        .find(|p| p.join("catalog.json").is_file())
        .cloned()
}

pub fn parse_catalog(text: &str) -> Result<Catalog, String> {
    let c: Catalog = serde_json::from_str(text).map_err(|e| format!("catalog is not valid: {e}"))?;
    if c.models.is_empty() {
        return Err("catalog has no models".into());
    }
    Ok(c)
}

fn remote_url() -> String {
    std::env::var("FRAMELY_CATALOG_URL").unwrap_or_else(|_| CATALOG_URL.to_string())
}

/// Remote first (short timeout), then the bundled copy. Returns (catalog, "remote"|"bundled").
pub async fn load(client: &reqwest::Client) -> Result<(Catalog, &'static str), String> {
    let remote = async {
        let resp = client.get(remote_url()).timeout(REMOTE_TIMEOUT).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let text = resp.text().await.ok()?;
        parse_catalog(&text).ok()
    };
    if let Some(c) = remote.await {
        return Ok((c, "remote"));
    }
    let dir = bundled_dir().ok_or("The bundled model catalog was not found.")?;
    let text = std::fs::read_to_string(dir.join("catalog.json")).map_err(|e| format!("cannot read catalog: {e}"))?;
    Ok((parse_catalog(&text)?, "bundled"))
}

/// Workflow template. It must come from the same place as the catalog that names it: with the remote
/// catalog the remote folder comes first and the bundled copy is the fallback (offline, 404, broken
/// file); with the bundled catalog it is the other way round.
pub async fn load_workflow(client: &reqwest::Client, rel: &str, remote_catalog: bool) -> Result<Value, String> {
    load_workflow_from(client, &remote_url(), bundled_dir().as_deref(), rel, remote_catalog).await
}

async fn load_workflow_from(
    client: &reqwest::Client,
    catalog_url: &str,
    bundled: Option<&Path>,
    rel: &str,
    remote_catalog: bool,
) -> Result<Value, String> {
    // A relative path below the catalog's own folder, nothing a URL could read differently.
    if rel.contains("..") || rel.contains(['%', ':', '\\']) || rel.starts_with('/') {
        return Err("bad workflow path".into());
    }
    let local = bundled.map(|d| d.join(rel)).filter(|p| p.is_file()).map(|p| {
        let t = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
        serde_json::from_str::<Value>(&t).map_err(|e| format!("workflow {rel} is not valid JSON: {e}"))
    });
    if !remote_catalog {
        if let Some(wf) = local {
            return wf;
        }
        return fetch_workflow(client, catalog_url, rel).await;
    }
    match fetch_workflow(client, catalog_url, rel).await {
        Ok(wf) => Ok(wf),
        Err(e) => local.unwrap_or(Err(e)),
    }
}

async fn fetch_workflow(client: &reqwest::Client, catalog_url: &str, rel: &str) -> Result<Value, String> {
    let base = catalog_url.rsplit_once('/').map(|x| x.0).unwrap_or(catalog_url);
    let resp = client
        .get(format!("{base}/{rel}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("workflow {rel} not found: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("workflow {rel} not found (HTTP {})", resp.status().as_u16()));
    }
    let wf: Value = resp.json().await.map_err(|e| format!("workflow {rel} is not valid JSON: {e}"))?;
    let nodes_ok = wf
        .as_object()
        .is_some_and(|o| !o.is_empty() && o.values().all(|n| n.get("class_type").is_some_and(Value::is_string)));
    if !nodes_ok {
        return Err(format!("workflow {rel} is not a ComfyUI workflow"));
    }
    Ok(wf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant(id: &str, min_v: f64, rec_v: f64, min_r: f64, rec_r: f64) -> Variant {
        Variant {
            id: id.into(),
            label: id.into(),
            min_vram_gb: min_v,
            rec_vram_gb: rec_v,
            min_ram_gb: min_r,
            rec_ram_gb: rec_r,
            files: vec![],
            workflow: Default::default(),
            defaults: Value::Null,
            extra: Default::default(),
        }
    }

    fn model(backends: &[&str]) -> Model {
        Model {
            id: "m".into(),
            name: "M".into(),
            modes: vec!["t2v".into()],
            backends: backends.iter().map(|s| s.to_string()).collect(),
            variants: vec![
                variant("q4", 6.0, 8.0, 12.0, 16.0),
                variant("fp16", 8.0, 12.0, 16.0, 32.0),
                variant("q8", 8.0, 10.0, 16.0, 24.0),
            ],
            extra: Default::default(),
        }
    }

    fn gpu(index: u32, vram: f64, backend: &str, supported: bool) -> Gpu {
        Gpu {
            index,
            name: "G".into(),
            vendor: "nvidia".into(),
            vram_gb: vram,
            backend: backend.into(),
            driver: String::new(),
            supported,
            note: "not supported".into(),
            device_index: index,
            gfx: None,
            cuda_uuid: None,
        }
    }

    #[test]
    fn variant_fit_levels() {
        let v = variant("v", 8.0, 12.0, 16.0, 32.0);
        assert_eq!(fit_variant(&v, 24.0, 64.0, false).0, "well");
        assert_eq!(fit_variant(&v, 12.0, 32.0, false).0, "well");
        assert_eq!(fit_variant(&v, 10.0, 32.0, false).0, "slow");
        assert_eq!(fit_variant(&v, 24.0, 16.0, false).0, "slow");
        let (f, why, _) = fit_variant(&v, 6.0, 64.0, false);
        assert_eq!(f, "no");
        assert!(why.contains("video memory"), "{why}");
        let (f, why, _) = fit_variant(&v, 24.0, 7.5, false);
        assert_eq!(f, "no");
        assert!(why.contains("RAM"), "{why}");
    }

    #[test]
    fn ram_tolerance_for_16gb_pc() {
        let v = variant("v", 8.0, 12.0, 16.0, 16.0);
        // A 16 GB PC reports about 15.8
        assert_eq!(fit_variant(&v, 12.0, 15.8, false).0, "well");
    }

    #[test]
    fn picks_best_well_variant_then_best_slow() {
        let m = model(&["cuda"]);
        // 24 GB / 64 GB: fp16 (highest quality) runs well.
        let f = fit_model_on_gpu(&m, &gpu(0, 24.0, "cuda", true), 64.0, false);
        assert_eq!((f.fit, f.variant.as_deref()), ("well", Some("fp16")));
        // 12 GB VRAM / 24 GB RAM: fp16 is slow (ram), q8 runs well.
        let f = fit_model_on_gpu(&m, &gpu(0, 12.0, "cuda", true), 24.0, false);
        assert_eq!((f.fit, f.variant.as_deref()), ("well", Some("q8")));
        // 6 GB / 12 GB: only q4 fits, slow.
        let f = fit_model_on_gpu(&m, &gpu(0, 6.0, "cuda", true), 12.0, false);
        assert_eq!((f.fit, f.variant.as_deref()), ("slow", Some("q4")));
        // 4 GB: nothing fits.
        let f = fit_model_on_gpu(&m, &gpu(0, 4.0, "cuda", true), 32.0, false);
        assert_eq!(f.fit, "no");
        assert!(f.variant.is_none());
        assert!(f.reason.contains("6 GB"), "{}", f.reason);
    }

    #[test]
    fn backend_and_support_checks() {
        let m = model(&["cuda"]);
        let f = fit_model_on_gpu(&m, &gpu(0, 24.0, "rocm", true), 64.0, false);
        assert_eq!(f.fit, "no");
        assert!(f.reason.contains("AMD"));
        let f = fit_model_on_gpu(&m, &gpu(0, 24.0, "unsupported", false), 64.0, false);
        assert_eq!((f.fit, f.reason.as_str()), ("no", "not supported"));
    }

    #[test]
    fn best_gpu_wins_across_list() {
        let m = model(&["cuda"]);
        let gpus = vec![gpu(0, 6.0, "cuda", true), gpu(1, 24.0, "cuda", true)];
        let (best, per) = fit_model(&m, &gpus, 64.0, false);
        assert_eq!(best.fit, "well");
        assert_eq!(per.len(), 2);
        assert_eq!(per[0].1.fit, "slow");
        let (none, _) = fit_model(&m, &[], 64.0, false);
        assert_eq!(none.fit, "no");
    }


    /// A model that needs 48 GB RAM, like MiniMax H3 (min_ram 48), with 16 GB video memory.
    fn big_ram_model(file_gb: u64) -> Model {
        let mut v = variant("big", 16.0, 16.0, 48.0, 64.0);
        v.files = vec![FileSpec {
            url: "https://x/y".into(),
            dest: "diffusion_models/big.safetensors".into(),
            size: file_gb * 1_073_741_824,
            sha256: String::new(),
        }];
        Model {
            id: "big".into(),
            name: "Big".into(),
            modes: vec!["t2v".into()],
            backends: vec!["cuda".into()],
            variants: vec![v],
            extra: Default::default(),
        }
    }

    #[test]
    fn low_memory_on_ssd_is_slow_with_flag() {
        // The real PC: 16 GB video memory, 32 GB RAM, model needs 48 GB RAM.
        let m = big_ram_model(40);
        let g = gpu(0, 16.0, "cuda", true);
        let f = fit_model_on_gpu(&m, &g, 31.8, true);
        assert_eq!(f.fit, "slow");
        assert!(f.low_memory);
        assert_eq!(f.variant.as_deref(), Some("big"));
        assert!(f.reason.contains("low-memory mode"), "{}", f.reason);
        assert!(f.reason.contains("SSD"), "{}", f.reason);
        assert_eq!(f.blocker, "");
        let v = &m.variants[0];
        assert!(variant_low_memory(v, &g, 31.8, true));
        assert!(!variant_low_memory(v, &g, 31.8, false));
    }

    #[test]
    fn low_memory_on_hdd_stays_no_and_points_to_ssd() {
        let m = big_ram_model(40);
        let f = fit_model_on_gpu(&m, &gpu(0, 16.0, "cuda", true), 31.8, false);
        assert_eq!(f.fit, "no");
        assert!(!f.low_memory);
        assert!(f.variant.is_none());
        assert!(f.reason.contains("RAM"), "{}", f.reason);
        assert!(f.reason.contains("SSD") && f.reason.contains("low-memory mode"), "{}", f.reason);
        assert_eq!(f.blocker, "ram");
    }

    #[test]
    fn low_memory_needs_at_least_16_gb_ram() {
        let m = big_ram_model(40);
        let g = gpu(0, 16.0, "cuda", true);
        // 16 GB PCs report about 15.8: still allowed.
        let f = fit_model_on_gpu(&m, &g, 15.8, true);
        assert_eq!((f.fit, f.low_memory), ("slow", true));
        // 12 GB or 8 GB: stays "no" with the plain RAM reason, even on an SSD, and no SSD hint.
        for ram in [12.0, 8.0, 15.0] {
            let f = fit_model_on_gpu(&m, &g, ram, true);
            assert_eq!((f.fit, f.low_memory, f.blocker), ("no", false, "ram"), "ram {ram}");
            assert!(f.reason.contains("RAM") && !f.reason.contains("SSD"), "{}", f.reason);
            assert!(!variant_low_memory(&m.variants[0], &g, ram, true));
        }
    }

    #[test]
    fn low_memory_never_hides_a_video_memory_problem() {
        let m = big_ram_model(40);
        // Only 12 GB video memory: SSD cannot help.
        let f = fit_model_on_gpu(&m, &gpu(0, 12.0, "cuda", true), 31.8, true);
        assert_eq!(f.fit, "no");
        assert!(!f.low_memory);
        assert_eq!(f.blocker, "vram");
        assert!(f.reason.contains("video memory"), "{}", f.reason);
        // Plenty of RAM: normal fit, no flag, even on an SSD.
        let f = fit_model_on_gpu(&m, &gpu(0, 16.0, "cuda", true), 64.0, true);
        assert_eq!((f.fit, f.low_memory), ("well", false));
    }

    #[test]
    fn normal_slow_variant_beats_low_memory_variant() {
        let mut m = big_ram_model(40);
        // A smaller variant that fits in 32 GB RAM, but not "well".
        m.variants.push(variant("small", 12.0, 16.0, 24.0, 48.0));
        let f = fit_model_on_gpu(&m, &gpu(0, 16.0, "cuda", true), 31.8, true);
        assert_eq!((f.fit, f.low_memory, f.variant.as_deref()), ("slow", false, Some("small")));
    }

    #[test]
    fn blocker_other_for_backend_and_support() {
        let m = model(&["cuda"]);
        assert_eq!(fit_model_on_gpu(&m, &gpu(0, 24.0, "rocm", true), 64.0, false).blocker, "other");
        assert_eq!(fit_model_on_gpu(&m, &gpu(0, 24.0, "unsupported", false), 64.0, false).blocker, "other");
    }

    #[test]
    fn download_gb_is_the_lightest_variant_when_nothing_fits() {
        let mut m = big_ram_model(40);
        let mut small = variant("small", 20.0, 24.0, 48.0, 64.0);
        small.files = vec![FileSpec {
            url: "u".into(),
            dest: "diffusion_models/small.gguf".into(),
            size: 12 * 1_073_741_824,
            sha256: String::new(),
        }];
        m.variants.push(small);
        let cat = Catalog { version: 1, models: vec![m] };
        let dir = tempfile::tempdir().unwrap();
        // HDD, 12 GB card: nothing fits, so there is no chosen variant. The card must still show 12 GB.
        let v = annotate(&cat, &[gpu(0, 12.0, "cuda", true)], &[gpu(0, 12.0, "cuda", true)], 31.8, dir.path(), false, "bundled");
        let m0 = &v["models"][0];
        assert_eq!(m0["fit"], "no");
        assert!(m0["chosen_variant"].is_null());
        assert_eq!(m0["download_gb"].as_f64(), Some(12.0));
        assert_eq!(m0["blocker"], "vram");
        // No GPU at all: still the real size, not 0.
        let v = annotate(&cat, &[], &[], 31.8, dir.path(), false, "bundled");
        assert_eq!(v["models"][0]["download_gb"].as_f64(), Some(12.0));
    }

    #[test]
    fn annotate_reports_low_memory_to_the_ui() {
        let cat = Catalog { version: 1, models: vec![big_ram_model(40)] };
        let dir = tempfile::tempdir().unwrap();
        let gpus = [gpu(0, 16.0, "cuda", true)];
        let v = annotate(&cat, &gpus, &gpus, 31.8, dir.path(), true, "bundled");
        let m0 = &v["models"][0];
        assert_eq!((m0["fit"].as_str(), m0["low_memory"].as_bool()), (Some("slow"), Some(true)));
        assert_eq!(m0["download_gb"].as_f64(), Some(40.0));
        assert_eq!(m0["fit_per_gpu"][0]["low_memory"], true);
        let v = annotate(&cat, &gpus, &gpus, 31.8, dir.path(), false, "bundled");
        assert_eq!((v["models"][0]["fit"].as_str(), v["models"][0]["low_memory"].as_bool()), (Some("no"), Some(false)));
        assert_eq!(v["models"][0]["blocker"], "ram");
    }

    #[test]
    fn parses_spec_example_with_extra_fields() {
        let text = r#"{ "version": 1, "models": [ {
          "id": "wan22-ti2v-5b", "name": "Wan 2.2 TI2V 5B", "maker": "Alibaba", "license": "Apache 2.0",
          "description": "d", "modes": ["t2v","i2v"], "audio": false, "backends": ["cuda","rocm","xpu"],
          "variants": [ { "id": "fp16", "label": "fp16",
             "min_vram_gb": 8, "rec_vram_gb": 12, "min_ram_gb": 16, "rec_ram_gb": 32,
             "files": [ { "url": "https://huggingface.co/x", "dest": "diffusion_models/x.safetensors", "size": 0, "sha256": "" } ],
             "workflow": { "t2v": "workflows/a.json", "i2v": "workflows/b.json" },
             "defaults": { "width": 1280, "height": 704, "frames": 121, "fps": 24, "steps": 20 },
             "est_seconds_5s_720p_16gb": 234 } ] } ] }"#;
        let c = parse_catalog(text).unwrap();
        assert_eq!(c.models[0].variants[0].workflow["i2v"], "workflows/b.json");
        let dir = std::env::temp_dir();
        let v = annotate(&c, &[gpu(0, 24.0, "cuda", true)], &[gpu(0, 24.0, "cuda", true)], 64.0, &dir, false, "bundled");
        let m = &v["models"][0];
        assert_eq!(m["fit"], "well");
        assert_eq!(m["chosen_variant"], "fp16");
        assert_eq!(m["maker"], "Alibaba");
        assert_eq!(m["installed"], false);
        assert_eq!(m["variants"][0]["est_seconds_5s_720p_16gb"], 234);
        assert!(parse_catalog("{\"version\":1,\"models\":[]}").is_err());
    }

    /// Answers every request with this status and body.
    async fn serve_text(status: &'static str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let out = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = sock.write_all(out.as_bytes()).await;
            }
        });
        format!("http://{addr}/catalog/catalog.json")
    }

    #[tokio::test]
    async fn workflow_comes_from_where_the_catalog_came_from() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("workflows")).unwrap();
        std::fs::write(dir.path().join("workflows/a.json"), r#"{"1":{"class_type":"Old","inputs":{}}}"#).unwrap();
        let bundled = Some(dir.path());
        let client = reqwest::Client::new();
        let new = serve_text("200 OK", r#"{"1":{"class_type":"New","inputs":{}}}"#).await;
        let class = |w: Value| w["1"]["class_type"].as_str().unwrap().to_string();

        let w = load_workflow_from(&client, &new, bundled, "workflows/a.json", true).await.unwrap();
        assert_eq!(class(w), "New", "remote catalog: the remote workflow");
        let w = load_workflow_from(&client, &new, bundled, "workflows/a.json", false).await.unwrap();
        assert_eq!(class(w), "Old", "bundled catalog: the bundled workflow");
        // A model that is only in the remote folder.
        let w = load_workflow_from(&client, &new, bundled, "workflows/b.json", false).await.unwrap();
        assert_eq!(class(w), "New");

        // Offline, 404, broken JSON, not a workflow: the bundled copy.
        let offline = format!("http://127.0.0.1:{}/catalog.json", crate::runner::free_port().unwrap());
        let bad = [
            offline,
            serve_text("404 Not Found", "404: Not Found").await,
            serve_text("200 OK", "{ not json").await,
            serve_text("200 OK", "[]").await,
        ];
        for url in &bad {
            let w = load_workflow_from(&client, url, bundled, "workflows/a.json", true).await.unwrap();
            assert_eq!(class(w), "Old", "{url}");
            assert!(load_workflow_from(&client, url, bundled, "workflows/b.json", true).await.is_err());
        }
        for rel in ["../a.json", "workflows/%2e%2e/a.json", "https://x/a.json", "/a.json"] {
            assert!(load_workflow_from(&client, &new, bundled, rel, true).await.is_err(), "{rel}");
        }
    }

    #[test]
    fn a_card_that_is_switched_off_does_not_choose_the_version() {
        // Needs 16 GB video memory; the PC has 24 GB and 8 GB, only the 8 GB card is in use.
        let cat = Catalog { version: 1, models: vec![big_ram_model(1)] };
        let dir = tempfile::tempdir().unwrap();
        let gpus = [gpu(0, 24.0, "cuda", true), gpu(1, 8.0, "cuda", true)];
        let v = annotate(&cat, &gpus, &gpus[1..], 64.0, dir.path(), false, "bundled");
        let m = &v["models"][0];
        assert_eq!((m["fit"].as_str(), m["blocker"].as_str()), (Some("no"), Some("vram")));
        assert!(m["chosen_variant"].is_null());
        assert_eq!(m["fit_per_gpu"].as_array().unwrap().len(), 2);
        assert_eq!(m["fit_per_gpu"][0]["fit"], "well");
        let v = annotate(&cat, &gpus, &gpus[..1], 64.0, dir.path(), false, "bundled");
        assert_eq!(v["models"][0]["chosen_variant"], "big");
    }

    #[test]
    fn real_bundled_catalog_parses_and_workflows_are_valid() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("catalog");
        let c = parse_catalog(&std::fs::read_to_string(dir.join("catalog.json")).unwrap()).unwrap();
        let known = ["PROMPT", "NEG_PROMPT", "WIDTH", "HEIGHT", "FRAMES", "FPS", "STEPS", "SEED", "IMAGE", "OUT_PREFIX"];
        for m in &c.models {
            for v in &m.variants {
                for (mode, rel) in &v.workflow {
                    let t = std::fs::read_to_string(dir.join(rel)).unwrap_or_else(|_| panic!("missing workflow {rel}"));
                    let wf: Value = serde_json::from_str(&t).unwrap_or_else(|_| panic!("bad json {rel}"));
                    let left = crate::jobs::unfilled_placeholders(&wf);
                    assert!(left.iter().all(|n| known.contains(&n.as_str())), "{rel} ({mode}) has unknown placeholders {left:?}");
                }
            }
        }
    }
}
