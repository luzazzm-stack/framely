# Framely — spec (v1)

Local, one-click Windows app for AI **video** generation. Runs open models on the user's own GPU.
Must work on a FRESH Windows 10/11 x64 PC with nothing installed (no Python, no git, no CUDA toolkit).

## Stack
- App: **Tauri 2** (Rust backend) + **React + TypeScript + Vite** UI in `ui/`.
- Engine: private Python 3.12 (via `uv`) + PyTorch + **ComfyUI** (headless, 127.0.0.1) + ComfyUI-GGUF custom node + ffmpeg. All downloaded by the app on first run into `%LOCALAPPDATA%\Framely\engine`.
- Installer: Tauri NSIS bundle, per-user install (no admin), WebView2 `embedBootstrapper` (for Win10 PCs without WebView2).

## Folder layout (repo)
```
Framely/
  SPEC.md
  src-tauri/            Rust backend (Tauri 2)
  ui/                   React + TS + Vite frontend (built to ui/dist)
  catalog/catalog.json  model catalog (also fetched from GitHub raw at runtime, bundled copy is fallback)
  catalog/workflows/*.json   ComfyUI API-format workflow templates
  assets/logo.svg       app logo (Film F)
```

## Runtime folders (user PC)
- `%LOCALAPPDATA%\Framely\engine\` — uv.exe, python, venv, ComfyUI, ffmpeg, engine.json (installed versions).
- `%LOCALAPPDATA%\Framely\settings.json` — models_dir, output_dir, gpu choice.
- Models dir (default: `<drive with most free space>:\Framely\models`, user can change). ComfyUI gets it via `--extra-model-paths-config` yaml the app writes.
- Output dir: `%USERPROFILE%\Videos\Framely`.

## Hardware detection (Rust, no external tools needed)
- GPUs: DXGI `EnumAdapters1` -> name, vendor id (0x10DE NVIDIA, 0x1002 AMD, 0x8086 Intel), DedicatedVideoMemory. Skip "Microsoft Basic Render Driver"/software adapters.
- NVIDIA driver version: `nvidia-smi --query-gpu=driver_version,name,memory.total --format=csv,noheader` if present (ships with driver). Min driver for cu128 torch: 570.
- AMD: map name -> gfx arch (RX 9070*/9060* -> gfx1201/gfx1200, RX 7900* -> gfx1100, RX 7800/7700* -> gfx1101, RX 7600* -> gfx1102; others = unsupported/experimental).
- Intel Arc: XPU backend (A-series / B-series).
- RAM: GlobalMemoryStatusEx. Disks: free space per fixed drive (GetDiskFreeSpaceExW).
- Backend choice per GPU: `cuda` | `rocm` | `xpu` | `unsupported` (iGPU or < 6 GB VRAM => unsupported, shown honestly).

## Engine install (Rust, resumable, idempotent; each step records done in engine.json)
1. VC++ runtime check (`C:\Windows\System32\vcruntime140_1.dll`). Missing -> download `https://aka.ms/vs/17/release/vc_redist.x64.exe`, run `/install /quiet /norestart` (UAC prompt is expected, tell user).
2. uv: download latest `uv-x86_64-pc-windows-msvc.zip` from GitHub releases (astral-sh/uv), extract.
3. `uv python install 3.12` (UV_PYTHON_INSTALL_DIR inside engine), `uv venv`.
4. PyTorch by backend:
   - cuda: `uv pip install torch torchvision torchaudio --index-url https://download.pytorch.org/whl/cu128`
   - rocm: AMD Windows wheels (per ComfyUI docs: AMD multi-arch PyTorch packages; exact index decided at implementation from rocm.docs.amd.com; keep as config string in engine config)
   - xpu: `--index-url https://download.pytorch.org/whl/xpu`
   - cpu (dev/testing only, hidden flag): `--index-url https://download.pytorch.org/whl/cpu`
5. ComfyUI: download pinned release zip from GitHub (Comfy-Org/ComfyUI tag, pinned in engine config), extract, `uv pip install -r requirements.txt`.
6. Custom node ComfyUI-GGUF (city96) zip -> `custom_nodes/`, install its requirements (`gguf`).
7. ffmpeg: BtbN FFmpeg-Builds win64 gpl zip (GitHub release `latest`), keep `ffmpeg.exe`.
8. Self-test: start ComfyUI on CPU-safe settings, GET `/system_stats` returns 200 and lists the device.
Never pass `--disable-dynamic-vram` to ComfyUI (caused RAM blowups before).

## Engine run
- One ComfyUI process per selected GPU: `python main.py --listen 127.0.0.1 --port <free port> --extra-model-paths-config <yaml> --output-directory <tmp>`; env `CUDA_VISIBLE_DEVICES=<index>` (cuda) / `HIP_VISIBLE_DEVICES` (rocm) / `ZE_AFFINITY_MASK` (xpu). Windows: CREATE_NO_WINDOW, kill whole process tree on app exit (Job Object).
- Logs to `%LOCALAPPDATA%\Framely\logs\engine-<gpu>.log`.

## Model catalog (`catalog/catalog.json`)
```json
{ "version": 1, "models": [ {
  "id": "wan22-ti2v-5b", "name": "Wan 2.2 TI2V 5B", "maker": "Alibaba", "license": "Apache 2.0",
  "description": "...", "modes": ["t2v","i2v"], "audio": false,
  "backends": ["cuda","rocm","xpu"],
  "variants": [ { "id": "fp16", "label": "fp16",
     "min_vram_gb": 8, "rec_vram_gb": 12, "min_ram_gb": 16, "rec_ram_gb": 32,
     "files": [ { "url": "https://huggingface.co/...", "dest": "diffusion_models/x.safetensors", "size": 0, "sha256": "" } ],
     "workflow": { "t2v": "workflows/wan22_ti2v_5b_t2v.json", "i2v": "workflows/wan22_ti2v_5b_i2v.json" },
     "defaults": { "width": 1280, "height": 704, "frames": 121, "fps": 24, "steps": 20 },
     "est_seconds_5s_720p_16gb": 234 } ] } ] }
```
Fit per GPU: **well** if vram >= rec_vram and ram >= rec_ram; **slow** if vram >= min_vram and ram >= min_ram; else **no** (with reason). Pick the best variant that fits (highest quality first).
Workflow templates use placeholders replaced by the app: `{{PROMPT}}`, `{{NEG_PROMPT}}`, `{{WIDTH}}`, `{{HEIGHT}}`, `{{FRAMES}}`, `{{FPS}}`, `{{STEPS}}`, `{{SEED}}`, `{{IMAGE}}` (uploaded filename), `{{OUT_PREFIX}}`. Values replace the whole JSON string `"{{X}}"` (numbers become numbers).

## IPC contract (Tauri commands, snake_case; UI calls via `invoke`)
- `get_hardware() -> Hardware { gpus: [{index, name, vendor, vram_gb, backend, driver, supported, note}], ram_gb, disks: [{mount, free_gb, total_gb}], os }`
- `get_settings() / save_settings(Settings { models_dir, output_dir, gpu_indices: [u32] })`
- `get_engine_status() -> { installed: bool, steps: [{id, title, state: "done"|"running"|"waiting"|"error", detail, progress: 0..1}], backend }`
- `install_engine()` — starts install in background; emits `engine-progress` events (same shape as one step) and `engine-done` / `engine-error {message}`.
- `get_catalog() -> Catalog with each model annotated: { fit: "well"|"slow"|"no", reason, chosen_variant, installed: bool, download_gb }`
- `install_model(model_id, variant_id)` — emits `download-progress { model_id, bytes, total, speed_bps, eta_s }`, `download-done { model_id }`, `download-error`.
- `cancel_download(model_id)`, `delete_model(model_id)`
- `start_engines()` / `stop_engines()` — emits `engine-state { gpu_index, state: "starting"|"ready"|"error", port }`
- `generate(Job { model_id, mode: "t2v"|"i2v", prompt, negative, image_path?, width, height, frames, fps, steps, seed?, gpu_index }) -> job_id` — emits `job-progress { job_id, step, total_steps, percent, vram_used_gb }`, `job-done { job_id, video_path }`, `job-error`.
- `cancel_job(job_id)`, `list_gallery() -> [{path, created, model_id, prompt, thumb_path}]`, `open_path(path)`.

## UI (design: https://claude.ai/artifact/QKrtEAoNd2W45gmsW1ppyp)
Dark theme: bg #0E0F12, sidebar #121318, card #15161C, border #22242C, text #E9EAEE, muted #A9ADB8, accent amber #F2B544 (logo gradient #FFD166 -> #F0662B). Fonts: Inter (body), Space Grotesk (headings) — bundle as local font files (no CDN; app must work offline after setup).
Screens: Setup (first run), Models (hardware strip + filter chips + model cards with fit badge), Create (prompt, photo, length, quality, run-on GPU picker incl. "Both", preview/progress, queue), Gallery, Downloads, Settings.
No emoji in UI. Real buttons/labels. Touch targets >= 44 px.
