//! Gallery: finished videos in the output folder, with a sidecar json and a jpg thumbnail each.
//!
//! output_dir\<stamp>_<model>_<seed>.mp4
//! output_dir\.framely\<stem>.json          (model_id, prompt, settings, created)
//! output_dir\.framely\thumbs\<stem>.jpg

use crate::engine;
use crate::jobs::Job;
use crate::settings;
use crate::util::{hidden_command, now_secs};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct GalleryItem {
    pub path: String,
    /// Unix seconds.
    pub created: i64,
    pub model_id: String,
    pub prompt: String,
    /// Empty string when no thumbnail could be made.
    pub thumb_path: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Sidecar {
    #[serde(default)]
    model_id: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    created: i64,
}

const VIDEO_EXTS: [&str; 6] = ["mp4", "webm", "mov", "mkv", "gif", "webp"];

fn meta_dir(video: &Path) -> PathBuf {
    video.parent().unwrap_or_else(|| Path::new(".")).join(".framely")
}

fn stem(video: &Path) -> String {
    video.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn thumb_path_for(video: &Path) -> PathBuf {
    meta_dir(video).join("thumbs").join(format!("{}.jpg", stem(video)))
}

pub fn write_sidecar(video: &Path, model_id: &str, job: &Job, seed: u64) {
    let dir = meta_dir(video);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let v = json!({
        "model_id": model_id, "prompt": job.prompt, "negative": job.negative, "mode": job.mode,
        "width": job.width, "height": job.height, "frames": job.frames, "fps": job.fps,
        "steps": job.steps, "seed": seed, "created": now_secs()
    });
    let _ = std::fs::write(dir.join(format!("{}.json", stem(video))), serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Make `.framely/thumbs/<stem>.jpg` with the engine's ffmpeg.
pub async fn make_thumb(video: &Path) -> Result<PathBuf, String> {
    let ffmpeg = engine::ffmpeg_exe(&settings::engine_dir());
    if !ffmpeg.is_file() {
        return Err("ffmpeg is not installed".into());
    }
    let out = thumb_path_for(video);
    if let Some(p) = out.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let mut c = hidden_command(ffmpeg);
    c.args(["-y", "-v", "error", "-i"])
        .arg(video)
        .args(["-vf", "thumbnail,scale=480:-2", "-frames:v", "1"])
        .arg(&out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let st = tokio::time::timeout(std::time::Duration::from_secs(60), c.status())
        .await
        .map_err(|_| "ffmpeg timed out".to_string())?
        .map_err(|e| e.to_string())?;
    if st.success() && out.is_file() {
        Ok(out)
    } else {
        Err("ffmpeg could not make a thumbnail".into())
    }
}

/// Scan the output folder (no recursion). Newest first. Missing thumbnails are made (up to 12 per call).
pub async fn list(output_dir: &Path) -> Vec<GalleryItem> {
    let mut items: Vec<(GalleryItem, PathBuf)> = Vec::new();
    let Ok(rd) = std::fs::read_dir(output_dir) else { return vec![] };
    for e in rd.flatten() {
        let p = e.path();
        let is_video = p
            .extension()
            .map(|x| VIDEO_EXTS.contains(&x.to_string_lossy().to_ascii_lowercase().as_str()))
            .unwrap_or(false);
        if !p.is_file() || !is_video {
            continue;
        }
        let side: Sidecar = std::fs::read_to_string(meta_dir(&p).join(format!("{}.json", stem(&p))))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let file_time = e
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let thumb = thumb_path_for(&p);
        items.push((
            GalleryItem {
                path: p.to_string_lossy().to_string(),
                created: if side.created > 0 { side.created } else { file_time },
                model_id: side.model_id,
                prompt: side.prompt,
                thumb_path: if thumb.is_file() { thumb.to_string_lossy().to_string() } else { String::new() },
            },
            p,
        ));
    }
    items.sort_by(|a, b| b.0.created.cmp(&a.0.created));
    let mut made = 0;
    for (item, video) in items.iter_mut() {
        if item.thumb_path.is_empty() && made < 12 {
            made += 1;
            if let Ok(t) = make_thumb(video).await {
                item.thumb_path = t.to_string_lossy().to_string();
            }
        }
    }
    items.into_iter().map(|x| x.0).collect()
}

/// Open a file or folder with Windows (default app / Explorer). Refuses programs and scripts.
pub fn open_path(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(format!("Path not found: {path}"));
    }
    if p.is_file() {
        let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        const BLOCKED: [&str; 14] = [
            "exe", "bat", "cmd", "com", "ps1", "msi", "lnk", "scr", "vbs", "js", "jse", "wsf", "reg", "dll",
        ];
        if BLOCKED.contains(&ext.as_str()) {
            return Err("For safety Framely does not open programs or scripts.".into());
        }
    }
    // explorer.exe opens folders in Explorer and files in their default app. It returns exit code 1 even on success.
    crate::util::hidden_std_command("explorer.exe")
        .arg(p)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lists_newest_first_with_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        std::fs::write(&a, b"x").unwrap();
        std::fs::write(&b, b"x").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        let job = Job {
            model_id: "m".into(),
            mode: "t2v".into(),
            prompt: "hello".into(),
            negative: String::new(),
            image_path: None,
            width: 1,
            height: 1,
            frames: 1,
            fps: 1,
            steps: 1,
            seed: Some(1),
            gpu_index: 0,
        };
        write_sidecar(&b, "wan", &job, 5);
        let items = list(dir.path()).await;
        assert_eq!(items.len(), 2);
        let with = items.iter().find(|i| i.path.ends_with("b.mp4")).unwrap();
        assert_eq!(with.model_id, "wan");
        assert_eq!(with.prompt, "hello");
        assert!(with.created > 0);
    }

    #[test]
    fn open_path_refuses_programs_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("x.exe");
        std::fs::write(&exe, b"x").unwrap();
        assert!(open_path(exe.to_str().unwrap()).is_err());
        assert!(open_path("Z:\\does\\not\\exist").is_err());
    }
}
