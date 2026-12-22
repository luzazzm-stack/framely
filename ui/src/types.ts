// Types mirror the IPC contract in SPEC.md ("IPC contract").

export type Backend = 'cuda' | 'rocm' | 'xpu' | 'unsupported' | 'cpu';

export interface Gpu {
  index: number;
  name: string;
  vendor: string;
  vram_gb: number;
  backend: Backend;
  driver: string;
  supported: boolean;
  note: string;
}

export interface Disk {
  mount: string;
  free_gb: number;
  total_gb: number;
  // No seek penalty (SSD / NVMe). False when unknown.
  ssd: boolean;
}

export interface Hardware {
  gpus: Gpu[];
  ram_gb: number;
  disks: Disk[];
  os: string;
}

export interface Settings {
  models_dir: string;
  output_dir: string;
  gpu_indices: number[];
}

export type StepState = 'done' | 'running' | 'waiting' | 'error';

export interface EngineStep {
  id: string;
  title: string;
  state: StepState;
  detail: string;
  progress: number; // 0..1
}

export interface EngineStatus {
  installed: boolean;
  steps: EngineStep[];
  backend: string;
}

export type Mode = 't2v' | 'i2v';
export type Fit = 'well' | 'slow' | 'no';

export interface ModelFile {
  url: string;
  dest: string;
  size: number;
  sha256: string;
}

export interface VariantDefaults {
  width: number;
  height: number;
  frames: number;
  fps: number;
  steps: number;
}

export interface ModelVariant {
  id: string;
  label: string;
  min_vram_gb: number;
  rec_vram_gb: number;
  min_ram_gb: number;
  rec_ram_gb: number;
  files: ModelFile[];
  workflow: Partial<Record<Mode, string>>;
  defaults: VariantDefaults;
  est_seconds_5s_720p_16gb?: number;
}

export type Blocker = 'ram' | 'vram' | 'other' | '';

export interface FitPerGpu {
  gpu_index: number;
  fit: Fit;
  reason: string;
  chosen_variant: string | null;
  // This GPU runs the model in low-memory mode (model bigger than RAM, read from the SSD).
  low_memory: boolean;
}

// One catalog model, annotated by the backend (fit, reason, chosen_variant, installed, download_gb).
export interface CatalogModel {
  id: string;
  name: string;
  maker: string;
  license: string;
  description: string;
  modes: Mode[];
  audio: boolean;
  backends: string[];
  variants: ModelVariant[];
  fit: Fit;
  reason: string;
  // The contract does not say if this is the variant id or the whole variant. Both are accepted.
  chosen_variant: string | ModelVariant | null;
  installed: boolean;
  // The version that is on disk (null when not installed). It is the one that runs.
  installed_variant?: string | null;
  download_gb: number;
  // Runs only in low-memory mode: the model is bigger than RAM and is read from the SSD. Slow, heavy on the PC.
  low_memory?: boolean;
  // Why fit is "no": not enough RAM, not enough video memory, or something else.
  blocker?: Blocker;
  fit_per_gpu?: FitPerGpu[];
}

export interface Catalog {
  version: number;
  models: CatalogModel[];
}

export interface Job {
  model_id: string;
  mode: Mode;
  prompt: string;
  negative: string;
  image_path?: string;
  width: number;
  height: number;
  frames: number;
  fps: number;
  steps: number;
  seed?: number;
  gpu_index: number;
}

export interface GalleryItem {
  path: string;
  created: string | number;
  model_id: string;
  prompt: string;
  thumb_path: string | null;
}

// Events (SPEC.md): engine-progress, engine-done, engine-error, download-*, engine-state, job-*.
export interface DownloadProgress {
  model_id: string;
  bytes: number;
  total: number;
  speed_bps: number;
  eta_s: number;
}
export interface EngineStateEvent {
  gpu_index: number;
  state: 'starting' | 'ready' | 'error';
  port: number;
}
export interface JobProgress {
  job_id: string;
  step: number;
  total_steps: number;
  percent: number;
  vram_used_gb: number;
}

export interface EventMap {
  'engine-progress': EngineStep;
  'engine-done': unknown;
  'engine-error': { message: string };
  'download-progress': DownloadProgress;
  'download-done': { model_id: string };
  'download-error': { model_id: string; message?: string };
  'engine-state': EngineStateEvent;
  'job-progress': JobProgress;
  'job-done': { job_id: string; video_path: string };
  'job-error': { job_id: string; message?: string };
}
export type EventName = keyof EventMap;
