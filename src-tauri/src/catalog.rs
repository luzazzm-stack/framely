//! Model catalog: load (remote first, bundled fallback) and compute fit per GPU.

use crate::hardware::Gpu;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// Raw catalog on GitHub. The bundled copy is the fallback. Env `FRAMELY_CATALOG_URL` overrides.
/// NOTE: the real repo owner/name is not decided in SPEC.md; a wrong URL just means "use bundled".
pub const CATALOG_URL: &str = "https://raw.githubusercontent.com/framely-app/framely/main/catalog/catalog.json";
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(4);

/// VRAM / RAM reported by Windows is slightly below the marketing size (16 GB RAM shows 15.8).
pub const VRAM_TOLERANCE_GB: f64 = 0.1;
pub const RAM_TOLERANCE_GB: f64 = 0.75;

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
}

fn rank(f: &str) -> u8 {
    match f {
        "well" => 2,
        "slow" => 1,
        _ => 0,
    }
}

/// Fit of one variant on one machine. Returns ("well"|"slow"|"no", reason).
pub fn fit_variant(v: &Variant, vram_gb: f64, ram_gb: f64) -> (&'static str, String) {
    let vram = vram_gb + VRAM_TOLERANCE_GB;
    let ram = ram_gb + RAM_TOLERANCE_GB;
    if vram < v.min_vram_gb {
        return (
            "no",
            format!("Needs at least {:.0} GB video memory. Your GPU has {:.1} GB.", v.min_vram_gb, vram_gb),
        );
    }
    if ram < v.min_ram_gb {
        return (
            "no",
            format!("Needs at least {:.0} GB RAM. Your PC has {:.1} GB.", v.min_ram_gb, ram_gb),
        );
    }
    if vram >= v.rec_vram_gb && ram >= v.rec_ram_gb {
        return (
            "well",
            format!("Runs well: {:.0} GB video memory and {:.0} GB RAM are enough.", vram_gb.floor(), ram_gb.floor()),
        );
    }
    let mut why = Vec::new();
    if vram < v.rec_vram_gb {
        why.push(format!("{:.0} GB video memory is recommended", v.rec_vram_gb));
    }
    if ram < v.rec_ram_gb {
        why.push(format!("{:.0} GB RAM is recommended", v.rec_ram_gb));
    }
    ("slow", format!("Fits, but slower than ideal: {}.", why.join(" and ")))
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
pub fn fit_model_on_gpu(m: &Model, gpu: &Gpu, ram_gb: f64) -> Fit {
    if !gpu.supported {
        return Fit { fit: "no", reason: gpu.note.clone(), variant: None };
    }
    if !m.backends.iter().any(|b| *b == gpu.backend) {
        return Fit {
            fit: "no",
            reason: format!("This model does not support {} GPUs yet.", backend_label(&gpu.backend)),
            variant: None,
        };
    }
    if m.variants.is_empty() {
        return Fit { fit: "no", reason: "No downloadable version in the catalog.".into(), variant: None };
    }
    let best = variants_best_first(m);
    let mut slow: Option<Fit> = None;
    for v in &best {
        let (f, reason) = fit_variant(v, gpu.vram_gb, ram_gb);
        match f {
            "well" => return Fit { fit: "well", reason, variant: Some(v.id.clone()) },
            "slow" if slow.is_none() => slow = Some(Fit { fit: "slow", reason, variant: Some(v.id.clone()) }),
            _ => {}
        }
    }
    if let Some(s) = slow {
        return s;
    }
    // Nothing fits: explain with the lightest variant.
    let lightest = best
        .iter()
        .min_by(|a, b| a.min_vram_gb.partial_cmp(&b.min_vram_gb).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap();
    let (_, reason) = fit_variant(lightest, gpu.vram_gb, ram_gb);
    Fit { fit: "no", reason, variant: None }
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
pub fn fit_model(m: &Model, gpus: &[Gpu], ram_gb: f64) -> (Fit, Vec<(u32, Fit)>) {
    let per: Vec<(u32, Fit)> = gpus.iter().map(|g| (g.index, fit_model_on_gpu(m, g, ram_gb))).collect();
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

/// The catalog the UI gets: every model plus fit, reason, chosen_variant, installed, download_gb.
pub fn annotate(cat: &Catalog, gpus: &[Gpu], ram_gb: f64, models_dir: &Path, source: &str) -> Value {
    let mut models = Vec::new();
    for m in &cat.models {
        let (fit, per) = fit_model(m, gpus, ram_gb);
        let installed_variant = crate::downloads::installed_variant(models_dir, &m.id);
        let chosen = fit.variant.clone();
        let download_gb = chosen
            .as_ref()
            .and_then(|id| m.variants.iter().find(|v| &v.id == id))
            .map(|v| variant_download_bytes(v, models_dir) as f64 / crate::util::GIB)
            .unwrap_or(0.0);
        let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
        if let Value::Object(o) = &mut v {
            o.insert("fit".into(), json!(fit.fit));
            o.insert("reason".into(), json!(fit.reason));
            o.insert("chosen_variant".into(), json!(chosen));
            o.insert("installed".into(), json!(installed_variant.is_some()));
            o.insert("installed_variant".into(), json!(installed_variant));
            o.insert("download_gb".into(), json!((download_gb * 10.0).round() / 10.0));
            o.insert(
                "fit_per_gpu".into(),
                Value::Array(
                    per.iter()
                        .map(|(i, f)| {
                            json!({"gpu_index": i, "fit": f.fit, "reason": f.reason, "chosen_variant": f.variant})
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

/// Workflow template text. Bundled folder first; then the remote catalog's folder.
pub async fn load_workflow(client: &reqwest::Client, rel: &str) -> Result<Value, String> {
    if rel.contains("..") {
        return Err("bad workflow path".into());
    }
    if let Some(dir) = bundled_dir() {
        let p = dir.join(rel);
        if p.is_file() {
            let t = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
            return serde_json::from_str(&t).map_err(|e| format!("workflow {rel} is not valid JSON: {e}"));
        }
    }
    let url = remote_url();
    let base = url.rsplit_once('/').map(|x| x.0).unwrap_or(&url);
    let resp = client
        .get(format!("{base}/{rel}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("workflow {rel} not found: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("workflow {rel} not found (HTTP {})", resp.status().as_u16()));
    }
    resp.json().await.map_err(|e| format!("workflow {rel} is not valid JSON: {e}"))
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
        }
    }

    #[test]
    fn variant_fit_levels() {
        let v = variant("v", 8.0, 12.0, 16.0, 32.0);
        assert_eq!(fit_variant(&v, 24.0, 64.0).0, "well");
        assert_eq!(fit_variant(&v, 12.0, 32.0).0, "well");
        assert_eq!(fit_variant(&v, 10.0, 32.0).0, "slow");
        assert_eq!(fit_variant(&v, 24.0, 16.0).0, "slow");
        let (f, why) = fit_variant(&v, 6.0, 64.0);
        assert_eq!(f, "no");
        assert!(why.contains("video memory"), "{why}");
        let (f, why) = fit_variant(&v, 24.0, 7.5);
        assert_eq!(f, "no");
        assert!(why.contains("RAM"), "{why}");
    }

    #[test]
    fn ram_tolerance_for_16gb_pc() {
        let v = variant("v", 8.0, 12.0, 16.0, 16.0);
        // A 16 GB PC reports about 15.8
        assert_eq!(fit_variant(&v, 12.0, 15.8).0, "well");
    }

    #[test]
    fn picks_best_well_variant_then_best_slow() {
        let m = model(&["cuda"]);
        // 24 GB / 64 GB: fp16 (highest quality) runs well.
        let f = fit_model_on_gpu(&m, &gpu(0, 24.0, "cuda", true), 64.0);
        assert_eq!((f.fit, f.variant.as_deref()), ("well", Some("fp16")));
        // 12 GB VRAM / 24 GB RAM: fp16 is slow (ram), q8 runs well.
        let f = fit_model_on_gpu(&m, &gpu(0, 12.0, "cuda", true), 24.0);
        assert_eq!((f.fit, f.variant.as_deref()), ("well", Some("q8")));
        // 6 GB / 12 GB: only q4 fits, slow.
        let f = fit_model_on_gpu(&m, &gpu(0, 6.0, "cuda", true), 12.0);
        assert_eq!((f.fit, f.variant.as_deref()), ("slow", Some("q4")));
        // 4 GB: nothing fits.
        let f = fit_model_on_gpu(&m, &gpu(0, 4.0, "cuda", true), 32.0);
        assert_eq!(f.fit, "no");
        assert!(f.variant.is_none());
        assert!(f.reason.contains("6 GB"), "{}", f.reason);
    }

    #[test]
    fn backend_and_support_checks() {
        let m = model(&["cuda"]);
        let f = fit_model_on_gpu(&m, &gpu(0, 24.0, "rocm", true), 64.0);
        assert_eq!(f.fit, "no");
        assert!(f.reason.contains("AMD"));
        let f = fit_model_on_gpu(&m, &gpu(0, 24.0, "unsupported", false), 64.0);
        assert_eq!((f.fit, f.reason.as_str()), ("no", "not supported"));
    }

    #[test]
    fn best_gpu_wins_across_list() {
        let m = model(&["cuda"]);
        let gpus = vec![gpu(0, 6.0, "cuda", true), gpu(1, 24.0, "cuda", true)];
        let (best, per) = fit_model(&m, &gpus, 64.0);
        assert_eq!(best.fit, "well");
        assert_eq!(per.len(), 2);
        assert_eq!(per[0].1.fit, "slow");
        let (none, _) = fit_model(&m, &[], 64.0);
        assert_eq!(none.fit, "no");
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
        let v = annotate(&c, &[gpu(0, 24.0, "cuda", true)], 64.0, &dir, "bundled");
        let m = &v["models"][0];
        assert_eq!(m["fit"], "well");
        assert_eq!(m["chosen_variant"], "fp16");
        assert_eq!(m["maker"], "Alibaba");
        assert_eq!(m["installed"], false);
        assert_eq!(m["variants"][0]["est_seconds_5s_720p_16gb"], 234);
        assert!(parse_catalog("{\"version\":1,\"models\":[]}").is_err());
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
