// Mock backend used when the UI runs in a normal browser (no Tauri).
// Answers every IPC command with realistic data and simulates progress events with timers.
// Add ?installed=1 to the URL to start as if the engine is already installed.

import type {
  CatalogModel,
  EngineStatus,
  EngineStep,
  EventMap,
  EventName,
  Fit,
  GalleryItem,
  Hardware,
  Job,
  Mode,
  ModelVariant,
  Settings,
} from './types';

type Handler = (payload: never) => void;
const listeners = new Map<string, Set<Handler>>();

function emit<E extends EventName>(name: E, payload: EventMap[E]): void {
  listeners.get(name)?.forEach((h) => (h as (p: EventMap[E]) => void)(payload));
}

export function listen<E extends EventName>(name: E, handler: (p: EventMap[E]) => void): () => void {
  if (!listeners.has(name)) listeners.set(name, new Set());
  const set = listeners.get(name)!;
  set.add(handler as Handler);
  return () => set.delete(handler as Handler);
}

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

// ---------------------------------------------------------------- hardware / settings

const hardware: Hardware = {
  gpus: [
    {
      index: 0,
      name: 'NVIDIA GeForce RTX 5070',
      vendor: 'NVIDIA',
      vram_gb: 12,
      backend: 'cuda',
      driver: '572.83',
      supported: true,
      note: 'CUDA 12.8 ready',
    },
    {
      index: 1,
      name: 'NVIDIA GeForce RTX 4060',
      vendor: 'NVIDIA',
      vram_gb: 8,
      backend: 'cuda',
      driver: '572.83',
      supported: true,
      note: 'CUDA 12.8 ready',
    },
  ],
  ram_gb: 32,
  disks: [
    { mount: 'C:', free_gb: 118, total_gb: 476 },
    { mount: 'D:', free_gb: 612, total_gb: 931 },
  ],
  os: 'Windows 11 Pro (build 26200)',
};

let settings: Settings = {
  models_dir: 'D:\\Framely\\models',
  output_dir: 'C:\\Users\\you\\Videos\\Framely',
  gpu_indices: [0, 1],
};

// ---------------------------------------------------------------- engine

const stepDefs: { id: string; title: string; detail: string; ms: number }[] = [
  {
    id: 'check',
    title: 'Checked your PC',
    detail: 'Windows 11 · NVIDIA RTX 5070 (12 GB) and RTX 4060 (8 GB) · 32 GB memory',
    ms: 1200,
  },
  {
    id: 'driver',
    title: 'Graphics driver',
    detail: 'NVIDIA driver 572.83 supports CUDA 12.8.',
    ms: 1200,
  },
  {
    id: 'download',
    title: 'Downloading the video engine',
    detail: 'Python, PyTorch for NVIDIA, ComfyUI and ffmpeg. Private copies, kept inside Framely only.',
    ms: 14000,
  },
  {
    id: 'test',
    title: 'Testing the engine',
    detail: 'Makes a tiny test clip on each GPU to make sure everything works.',
    ms: 3500,
  },
  {
    id: 'ready',
    title: 'Ready',
    detail: 'Pick your first model. We suggest Wan 2.2 TI2V 5B for your cards.',
    ms: 800,
  },
];

let engineInstalled =
  typeof location !== 'undefined' && new URLSearchParams(location.search).get('installed') === '1';
let installing = false;

const waitingSteps = (): EngineStep[] =>
  stepDefs.map((d) => ({ id: d.id, title: d.title, state: 'waiting', detail: d.detail, progress: 0 }));
const doneSteps = (): EngineStep[] =>
  stepDefs.map((d) => ({ id: d.id, title: d.title, state: 'done', detail: d.detail, progress: 1 }));

function engineStatus(): EngineStatus {
  return {
    installed: engineInstalled,
    steps: engineInstalled ? doneSteps() : waitingSteps(),
    backend: 'cuda',
  };
}

async function runInstall(): Promise<void> {
  installing = true;
  for (const d of stepDefs) {
    const step: EngineStep = { id: d.id, title: d.title, state: 'running', detail: d.detail, progress: 0 };
    emit('engine-progress', { ...step });
    const tick = 250;
    const n = Math.max(1, Math.round(d.ms / tick));
    for (let i = 1; i <= n; i++) {
      await sleep(tick);
      step.progress = i / n;
      if (d.id === 'download') {
        step.detail = `${d.detail} ${(2.6 * step.progress).toFixed(1)} of 2.6 GB.`;
      }
      emit('engine-progress', { ...step, state: i === n ? 'done' : 'running' });
    }
  }
  engineInstalled = true;
  installing = false;
  emit('engine-done', {});
}

const engineStarted = new Set<number>();
async function startEngines(): Promise<void> {
  const gpus = settings.gpu_indices.length ? settings.gpu_indices : hardware.gpus.map((g) => g.index);
  for (const i of gpus) {
    if (engineStarted.has(i)) {
      emit('engine-state', { gpu_index: i, state: 'ready', port: 8188 + i });
      continue;
    }
    emit('engine-state', { gpu_index: i, state: 'starting', port: 8188 + i });
  }
  await sleep(1400);
  for (const i of gpus) {
    engineStarted.add(i);
    emit('engine-state', { gpu_index: i, state: 'ready', port: 8188 + i });
  }
}

// ---------------------------------------------------------------- catalog

interface Seed {
  id: string;
  name: string;
  maker: string;
  license: string;
  description: string;
  modes: Mode[];
  audio: boolean;
  variantLabel: string;
  gb: number;
  est: number;
  fit: Fit;
  reason: string;
  min: number;
  rec: number;
  installed: boolean;
}

const seeds: Seed[] = [
  {
    id: 'wan22-ti2v-5b',
    name: 'Wan 2.2 TI2V 5B',
    maker: 'Alibaba',
    license: 'Apache 2.0',
    description: 'Text or photo to video. Huge LoRA library.',
    modes: ['t2v', 'i2v'],
    audio: false,
    variantLabel: 'fp16',
    gb: 10,
    est: 234,
    fit: 'well',
    reason: '',
    min: 8,
    rec: 12,
    installed: true,
  },
  {
    id: 'ltx-2-5',
    name: 'LTX-2.5',
    maker: 'Lightricks',
    license: 'Free under $10M revenue',
    description: 'Fast, with sound. Text or photo to video.',
    modes: ['t2v', 'i2v'],
    audio: true,
    variantLabel: 'fp8',
    gb: 19,
    est: 60,
    fit: 'slow',
    reason: 'Fits your 12 GB card, but parts spill into system memory.',
    min: 12,
    rec: 24,
    installed: false,
  },
  {
    id: 'ltxv-098-2b',
    name: 'LTX-Video 0.9.8 2B',
    maker: 'Lightricks',
    license: 'Free under $10M revenue',
    description: 'The fastest. No sound.',
    modes: ['t2v', 'i2v'],
    audio: false,
    variantLabel: 'distilled',
    gb: 6,
    est: 30,
    fit: 'well',
    reason: '',
    min: 6,
    rec: 8,
    installed: true,
  },
  {
    id: 'wan22-a14b',
    name: 'Wan 2.2 A14B',
    maker: 'Alibaba',
    license: 'Apache 2.0',
    description: 'Best Wan quality, with a 4-step speed LoRA.',
    modes: ['t2v', 'i2v'],
    audio: false,
    variantLabel: 'GGUF Q5',
    gb: 22,
    est: 120,
    fit: 'slow',
    reason: 'Runs on your 12 GB card with the model split between VRAM and RAM.',
    min: 10,
    rec: 24,
    installed: false,
  },
  {
    id: 'minimax-h3',
    name: 'MiniMax H3',
    maker: 'MiniMax',
    license: 'H3 community',
    description: 'Top blind-vote quality. Sound, up to 15 s.',
    modes: ['t2v'],
    audio: true,
    variantLabel: 'int8',
    gb: 18,
    est: 120,
    fit: 'slow',
    reason: 'Needs 16 GB to run at full speed. Yours will be slower.',
    min: 10,
    rec: 16,
    installed: false,
  },
  {
    id: 'hunyuan-15',
    name: 'HunyuanVideo 1.5',
    maker: 'Tencent',
    license: 'Not for EU/UK/KR',
    description: 'Follows motion prompts well. Slow.',
    modes: ['t2v', 'i2v'],
    audio: false,
    variantLabel: 'fp8',
    gb: 9,
    est: 300,
    fit: 'well',
    reason: '',
    min: 8,
    rec: 12,
    installed: false,
  },
  {
    id: 'kandinsky-6-lite',
    name: 'Kandinsky 6.0 Lite',
    maker: 'Kandinsky',
    license: 'Free with conditions',
    description: 'Small model with sound.',
    modes: ['t2v'],
    audio: true,
    variantLabel: 'fp16',
    gb: 8,
    est: 180,
    fit: 'well',
    reason: '',
    min: 8,
    rec: 12,
    installed: false,
  },
  {
    id: 'sana-video-25',
    name: 'SANA-Video 2.5',
    maker: 'NVIDIA',
    license: 'Apache 2.0 base',
    description: 'Large model for data-center GPUs.',
    modes: ['t2v'],
    audio: false,
    variantLabel: 'bf16',
    gb: 77,
    est: 0,
    fit: 'no',
    reason: 'Needs 46 GB VRAM. Your best card has 12 GB.',
    min: 46,
    rec: 80,
    installed: false,
  },
];

function toModel(s: Seed): CatalogModel {
  const variant: ModelVariant = {
    id: s.variantLabel.toLowerCase().replace(/\s+/g, '-'),
    label: s.variantLabel,
    min_vram_gb: s.min,
    rec_vram_gb: s.rec,
    min_ram_gb: 16,
    rec_ram_gb: 32,
    files: [
      {
        url: `https://huggingface.co/example/${s.id}/resolve/main/model.safetensors`,
        dest: `diffusion_models/${s.id}.safetensors`,
        size: Math.round(s.gb * 1e9),
        sha256: '',
      },
    ],
    workflow: Object.fromEntries(s.modes.map((m) => [m, `workflows/${s.id}_${m}.json`])),
    defaults: { width: 1280, height: 704, frames: 121, fps: 24, steps: 25 },
    est_seconds_5s_720p_16gb: s.est || undefined,
  };
  return {
    id: s.id,
    name: s.name,
    maker: s.maker,
    license: s.license,
    description: s.description,
    modes: s.modes,
    audio: s.audio,
    backends: ['cuda', 'rocm', 'xpu'],
    variants: [variant],
    fit: s.fit,
    reason: s.reason,
    chosen_variant: s.fit === 'no' ? null : variant.id,
    installed: s.installed,
    download_gb: s.gb,
  };
}

const installedIds = new Set(seeds.filter((s) => s.installed).map((s) => s.id));
const catalog = (): CatalogModel[] => seeds.map((s) => ({ ...toModel(s), installed: installedIds.has(s.id) }));

// ---------------------------------------------------------------- downloads

const downloads = new Map<string, { cancelled: boolean }>();

async function installModel(modelId: string): Promise<void> {
  const seed = seeds.find((s) => s.id === modelId);
  if (!seed || downloads.has(modelId)) return;
  const state = { cancelled: false };
  downloads.set(modelId, state);
  const total = Math.round(seed.gb * 1e9);
  const speed = 62e6;
  void (async () => {
    let bytes = 0;
    const steps = 40;
    for (let i = 0; i < steps; i++) {
      await sleep(350);
      if (state.cancelled) return;
      bytes = Math.min(total, bytes + total / steps);
      emit('download-progress', {
        model_id: modelId,
        bytes: Math.round(bytes),
        total,
        speed_bps: speed,
        eta_s: Math.round((total - bytes) / speed),
      });
    }
    downloads.delete(modelId);
    installedIds.add(modelId);
    emit('download-done', { model_id: modelId });
  })();
}

// ---------------------------------------------------------------- thumbs

function thumbSvg(seed: string): string {
  let h = 0;
  for (const c of seed) h = (h * 31 + c.charCodeAt(0)) % 360;
  h = (h * 67) % 360;
  const a = `hsl(${h} 55% 38%)`;
  const b = `hsl(${(h + 50) % 360} 60% 16%)`;
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 180"><defs>` +
    `<linearGradient id="g" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${a}"/><stop offset="1" stop-color="${b}"/></linearGradient></defs>` +
    `<rect width="320" height="180" fill="url(#g)"/>` +
    `<circle cx="${60 + (h % 200)}" cy="52" r="16" fill="#FFE2A6" opacity="0.85"/>` +
    `<path d="M0 180V128l52-40 46 34 62-62 70 58 40-30 50 40v52z" fill="#0E0F12" opacity="0.55"/>` +
    `<path d="M0 180V150l70-30 60 24 80-34 110 40v30z" fill="#0E0F12" opacity="0.8"/></svg>`;
  return 'data:image/svg+xml;utf8,' + encodeURIComponent(svg);
}

export function fileUrl(path: string): string {
  if (path.startsWith('mock-thumb:')) return thumbSvg(path.slice('mock-thumb:'.length));
  if (/\.(jpe?g|png|webp|bmp)$/i.test(path)) return thumbSvg(path);
  return ''; // videos cannot be played in the browser mock
}

// ---------------------------------------------------------------- gallery / jobs

const gallery: GalleryItem[] = [
  ['Close-up of tea being poured, steam rising', 'ltxv-098-2b', 3],
  ['Slow drone shot over a misty mountain village at sunrise, prayer flags moving in the wind.', 'wan22-ti2v-5b', 26],
  ['A paper boat drifting down a rainy street at night, neon reflections', 'wan22-ti2v-5b', 52],
  ['Timelapse of clouds rolling over a glacier lake', 'ltxv-098-2b', 77],
  ['A cat stretching on a sunny windowsill, shallow depth of field', 'wan22-ti2v-5b', 130],
  ['Waves breaking against black rocks, golden hour', 'ltxv-098-2b', 190],
].map(([prompt, model, mins], i) => ({
  path: `C:\\Users\\you\\Videos\\Framely\\clip-${6 - i}.mp4`,
  created: new Date(Date.now() - (mins as number) * 60_000).toISOString(),
  model_id: model as string,
  prompt: prompt as string,
  thumb_path: `mock-thumb:clip${6 - i}`,
}));

let jobCounter = 0;
const cancelledJobs = new Set<string>();
const gpuChain = new Map<number, Promise<void>>();

function runJob(jobId: string, job: Job): Promise<void> {
  const prev = gpuChain.get(job.gpu_index) ?? Promise.resolve();
  const next = prev.then(async () => {
    const total = job.steps || 25;
    const vramMax = (hardware.gpus.find((g) => g.index === job.gpu_index)?.vram_gb ?? 12) - 0.8;
    for (let s = 1; s <= total; s++) {
      await sleep(420);
      if (cancelledJobs.has(jobId)) return;
      emit('job-progress', {
        job_id: jobId,
        step: s,
        total_steps: total,
        percent: Math.round((s / total) * 100),
        vram_used_gb: Math.round(Math.min(vramMax, 6 + s * 0.45) * 10) / 10,
      });
    }
    const video = `C:\\Users\\you\\Videos\\Framely\\clip-${100 + Number(jobId.split('-')[1])}.mp4`;
    gallery.unshift({
      path: video,
      created: new Date().toISOString(),
      model_id: job.model_id,
      prompt: job.prompt,
      thumb_path: `mock-thumb:${jobId}`,
    });
    emit('job-done', { job_id: jobId, video_path: video });
  });
  gpuChain.set(job.gpu_index, next);
  return next;
}

// ---------------------------------------------------------------- dispatcher

export async function invoke(cmd: string, args: Record<string, unknown>): Promise<unknown> {
  await sleep(60);
  switch (cmd) {
    case 'get_hardware':
      return structuredClone(hardware);
    case 'get_settings':
      return structuredClone(settings);
    case 'save_settings':
      settings = structuredClone(args.settings as Settings);
      return null;
    case 'get_engine_status':
      return engineStatus();
    case 'install_engine':
      if (!installing) void runInstall();
      return null;
    case 'get_catalog':
      return { version: 1, models: catalog() };
    case 'install_model':
      await installModel(args.model_id as string);
      return null;
    case 'cancel_download': {
      const d = downloads.get(args.model_id as string);
      if (d) d.cancelled = true;
      downloads.delete(args.model_id as string);
      return null;
    }
    case 'delete_model':
      installedIds.delete(args.model_id as string);
      return null;
    case 'start_engines':
      void startEngines();
      return null;
    case 'stop_engines':
      engineStarted.clear();
      return null;
    case 'generate': {
      const job = args.job as Job;
      const id = `job-${++jobCounter}`;
      void runJob(id, job);
      return id;
    }
    case 'cancel_job':
      cancelledJobs.add(args.job_id as string);
      emit('job-error', { job_id: args.job_id as string, message: 'Stopped' });
      return null;
    case 'list_gallery':
      return structuredClone(gallery);
    case 'open_path':
      console.info('[mock] open_path', args.path);
      return null;
    default:
      throw new Error(`mock: unknown command ${cmd}`);
  }
}

export async function pickFolder(current?: string): Promise<string | null> {
  await sleep(120);
  return current?.startsWith('E:') ? 'D:\\Framely\\models' : 'E:\\Framely\\models';
}

export async function pickImage(): Promise<string | null> {
  await sleep(120);
  return 'C:\\Users\\you\\Pictures\\mountain-village.jpg';
}
