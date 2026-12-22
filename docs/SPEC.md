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
- Models dir (default: `<drive>:\Framely\models`: the SSD with the most free space if it has >= 100 GB free, else the NTFS/ReFS drive with the most free space; user can change). When settings.json has no `models_dir`, an existing `<drive>:\Framely\models` that already holds models (a `.framely\installed` record or model files) is kept first; the resolved folder is then saved to settings.json so it never moves by itself. ComfyUI gets it via `--extra-model-paths-config` yaml the app writes.
- Output dir: `%USERPROFILE%\Videos\Framely`.

## Hardware detection (Rust, no external tools needed)
- GPUs: DXGI `EnumAdapters1` -> name, vendor id (0x10DE NVIDIA, 0x1002 AMD, 0x8086 Intel), DedicatedVideoMemory. Skip "Microsoft Basic Render Driver"/software adapters.
- NVIDIA driver version: `nvidia-smi --query-gpu=uuid,pci.device_id,pci.sub_device_id,driver_version,name,memory.total --format=csv,noheader` if present (ships with driver), 8 s limit. A DXGI adapter is matched to its nvidia-smi line by PCI ids / name, never by position. Min driver for cu128 torch: 570.
- AMD: map name -> gfx arch (RX 9070*/9060* -> gfx1201/gfx1200, RX 7900* -> gfx1100, RX 7800/7700* -> gfx1101, RX 7600* -> gfx1102; others = unsupported/experimental).
- Intel Arc: XPU backend (A-series / B-series).
- RAM: GlobalMemoryStatusEx. Disks: free space per fixed NTFS/ReFS drive (GetDiskFreeSpaceExW) and `ssd` per drive: `DeviceIoControl(\\.\X:, IOCTL_STORAGE_QUERY_PROPERTY, StorageDeviceSeekPenaltyProperty)`, no seek penalty = SSD; any failure = unknown = `ssd: false`.
- Backend choice per GPU: `cuda` | `rocm` | `xpu` | `unsupported` (iGPU or < 6 GB VRAM => unsupported, shown honestly).

## Engine install (Rust, resumable, idempotent; each step records done in engine.json)
1. VC++ runtime check (`C:\Windows\System32\vcruntime140_1.dll`). Missing -> download `https://aka.ms/vs/17/release/vc_redist.x64.exe`, run `/install /quiet /norestart` (UAC prompt is expected, tell user).
2. uv: download latest `uv-x86_64-pc-windows-msvc.zip` from GitHub releases (astral-sh/uv), extract.
3. `uv python install 3.12` (UV_PYTHON_INSTALL_DIR inside engine), then `uv python find --managed-python --no-project 3.12` (same dir, `VIRTUAL_ENV` and `CONDA_PREFIX` removed from uv's environment), resolve the result through the `cpython-3.12-...` junction to the versioned folder (`cpython-3.12.x-...`), and `uv venv --python <that python.exe>`. The resolved path must be inside the engine's own `python` folder, else setup stops with an error. The venv `home` is then a real folder, so it also starts from sessions that cannot follow junctions (SSH, WMI).
4. PyTorch by backend:
   - cuda: `uv pip install torch torchvision torchaudio --index-url <index>` with `<index>` = `https://download.pytorch.org/whl/cu130` when the NVIDIA driver major version is >= 580, else `.../cu128` (unknown driver = cu128). The index is part of the `torch` note in engine.json, so an engine installed with cu128 gets torch reinstalled from cu130 on the next setup run once the driver qualifies (`--reinstall-package` forces the swap).
   - rocm: AMD Windows wheels (per ComfyUI docs: AMD multi-arch PyTorch packages; exact index decided at implementation from rocm.docs.amd.com; keep as config string in engine config)
   - xpu: `--index-url https://download.pytorch.org/whl/xpu`
   - cpu (dev/testing only, hidden flag): `--index-url https://download.pytorch.org/whl/cpu`
5. ComfyUI: download pinned release zip from GitHub (Comfy-Org/ComfyUI tag, pinned in engine config), extract, `uv pip install -r requirements.txt`.
6. Custom node ComfyUI-GGUF (city96) zip -> `custom_nodes/`, install its requirements (`gguf`).
7. ffmpeg: BtbN FFmpeg-Builds win64 gpl zip (GitHub release `latest`), keep `ffmpeg.exe`.
8. Self-test: start ComfyUI on CPU-safe settings, GET `/system_stats` returns 200 and lists the device.
Never pass `--disable-dynamic-vram` to ComfyUI (caused RAM blowups before).
Engine step 8 and normal runs use no other special flags. Low-memory mode adds flags (see "Engine run").

## Engine run
- One ComfyUI process per selected GPU: `python main.py --listen 127.0.0.1 --port <free port> --disable-metadata --extra-model-paths-config <yaml> --output-directory <tmp>`; env `CUDA_VISIBLE_DEVICES=<index>` (cuda; the card's UUID when there are several NVIDIA cards) / `HIP_VISIBLE_DEVICES` (rocm) / `ZE_AFFINITY_MASK` (xpu). Windows: CREATE_NO_WINDOW, kill whole process tree on app exit (Job Object).
- **Engine states** (per GPU): starting, ready, switching, error; no entry = stopped. An error engine is replaced by the next `start_engines`; a job ends with an error when its engine is gone. An engine is restarted by `generate` when the mode or the models folder differs. Only one copy of the app runs (single-instance).
- Logs to `%LOCALAPPDATA%\Framely\logs\engine-<gpu>.log`.
- **Low-memory mode:** for a job whose variant is `low_memory` on that GPU (see Fit below), that GPU's ComfyUI runs with the extra flags `--fast-disk --cache-none --disable-pinned-memory` (read the model from the SSD, no cache, no pinned RAM). `generate` restarts the GPU's engine if it runs in the other mode, and waits until it is ready; normal jobs get the normal flags back. It refuses (clear message) to switch mode while a video is running on that GPU. Order inside `generate`: (1) validate the job and load the workflow, (2) check the GPU is allowed (`engine_gpus`: supported, selected, installed backend), (3) take the per-GPU reservation (held until the job is registered), (4) switch mode. A bad job never restarts an engine. While the engine is switching, a placeholder entry keeps `start_engines` from starting a second engine on that GPU. Proven on a 32 GB PC with MiniMax H3 (needs 48 GB): peak RAM 7.5 GB, peak VRAM 15.3 GB, 12 min for 2.3 s at 480p.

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
Fit per GPU: **well** if vram >= rec_vram and ram >= rec_ram; **slow** if vram >= min_vram and ram >= min_ram; else **no** (with reason). Pick the best variant that fits (highest quality first). The model's own `fit` / `chosen_variant` come only from the GPUs that run engines; `fit_per_gpu` lists all.
Downloads are refused when the bytes still missing plus 5 GB do not fit on the models drive. An installed model whose catalog files changed shows as not installed, and Install fetches what is missing. With the remote catalog, its workflow files are fetched from the remote first (bundled copy as fallback).
**Low-memory mode:** a variant that fails ONLY on RAM (video memory is fine) is **slow** with `low_memory: true` when the models folder is on an SSD and the PC has at least 16 GB RAM (below that it stays **no** with the plain RAM reason) (reason: "Runs in low-memory mode: reads the model from your SSD instead of RAM. Slower."). On a hard disk it stays **no**, and the reason says to move the models folder to an SSD. A normal slow variant is preferred over a low-memory one. The UI shows an amber warning on the model card and in Create, and asks for one confirm click before Generate.
When no variant fits, `download_gb` is the size of the lightest variant (never 0). `blocker` ("ram" | "vram" | "other") says why a model is **no**; the disabled button on the card reads "Needs more RAM", "Needs a bigger GPU" or "Won't run on this PC" from it.
Workflow templates use placeholders replaced by the app: `{{PROMPT}}`, `{{NEG_PROMPT}}`, `{{WIDTH}}`, `{{HEIGHT}}`, `{{FRAMES}}`, `{{FPS}}`, `{{STEPS}}`, `{{SEED}}`, `{{IMAGE}}` (uploaded filename), `{{OUT_PREFIX}}`. Values replace the whole JSON string `"{{X}}"` (numbers become numbers).

## IPC contract (Tauri commands, snake_case; UI calls via `invoke`)
- `get_hardware() -> Hardware { gpus: [{index, name, vendor, vram_gb, backend, driver, supported, note}], ram_gb, disks: [{mount, free_gb, total_gb, ssd}], os }`
- `get_settings() / save_settings(Settings { models_dir, output_dir, gpu_indices: [u32] })`
- `get_engine_status() -> { installed: bool, steps: [{id, title, state: "done"|"running"|"waiting"|"error", detail, progress: 0..1}], backend }`
- `install_engine()` — starts install in background; emits `engine-progress` events (same shape as one step) and `engine-done` / `engine-error {message}`.
- `get_catalog() -> Catalog with each model annotated: { fit: "well"|"slow"|"no", reason, chosen_variant, installed: bool, download_gb, low_memory: bool, blocker, fit_per_gpu: [{gpu_index, fit, reason, chosen_variant, low_memory}] }`
- `install_model(model_id, variant_id)` — emits `download-progress { model_id, bytes, total, speed_bps, eta_s }`, `download-done { model_id }`, `download-error`.
- `cancel_download(model_id)`, `delete_model(model_id)`
- `start_engines()` / `stop_engines()` — emits `engine-state { gpu_index, state: "starting"|"ready"|"error", port }`
- `generate(Job { model_id, mode: "t2v"|"i2v", prompt, negative, image_path?, width, height, frames, fps, steps, seed?, gpu_index }) -> job_id` — emits `job-progress { job_id, step, total_steps, percent, vram_used_gb }`, `job-done { job_id, video_path }`, `job-error`.
- `cancel_job(job_id)`, `list_gallery() -> [{path, created, model_id, prompt, thumb_path}]`, `open_path(path)`.

## UI (design: https://claude.ai/artifact/QKrtEAoNd2W45gmsW1ppyp)
Dark theme: bg #0E0F12, sidebar #121318, card #15161C, border #22242C, text #E9EAEE, muted #A9ADB8, accent amber #F2B544 (logo gradient #FFD166 -> #F0662B). Fonts: Inter (body), Space Grotesk (headings) — bundle as local font files (no CDN; app must work offline after setup).
Screens: Setup (first run), Models (hardware strip + filter chips + model cards with fit badge), Create (prompt, photo, length, quality, run-on GPU picker incl. "Both", preview/progress, queue), Gallery, Downloads, Settings.
No emoji in UI. Real buttons/labels. Touch targets >= 44 px.
