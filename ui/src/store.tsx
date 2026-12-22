import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useReducer,
  useRef,
  type ReactNode,
} from 'react';
import { api } from './api';
import { variantIdOf } from './format';
import type {
  CatalogModel,
  EngineStateEvent,
  EngineStatus,
  EngineStep,
  GalleryItem,
  Hardware,
  Job,
  JobProgress,
  Settings,
} from './types';

export interface DownloadItem {
  model_id: string;
  state: 'active' | 'done' | 'error';
  bytes: number;
  total: number;
  speed_bps: number;
  eta_s: number;
  message?: string;
  started: number;
  finished?: number;
}

export interface JobItem {
  job_id: string;
  model_id: string;
  prompt: string;
  gpu_index: number;
  state: 'queued' | 'running' | 'done' | 'error';
  step: number;
  total_steps: number;
  percent: number;
  vram_used_gb: number;
  video_path?: string;
  message?: string;
  created: number;
}

interface State {
  loaded: boolean;
  loadError: string | null;
  hardware: Hardware | null;
  settings: Settings | null;
  engine: EngineStatus | null;
  engineBusy: boolean;
  engineError: string | null;
  catalog: CatalogModel[];
  downloads: Record<string, DownloadItem>;
  engines: Record<number, EngineStateEvent>;
  jobs: Record<string, JobItem>;
  gallery: GalleryItem[];
}

const initial: State = {
  loaded: false,
  loadError: null,
  hardware: null,
  settings: null,
  engine: null,
  engineBusy: false,
  engineError: null,
  catalog: [],
  downloads: {},
  engines: {},
  jobs: {},
  gallery: [],
};

type Action =
  | { type: 'loaded'; hardware: Hardware | null; settings: Settings | null; engine: EngineStatus | null; catalog: CatalogModel[]; error: string | null }
  | { type: 'settings'; settings: Settings }
  | { type: 'catalog'; catalog: CatalogModel[] }
  | { type: 'gallery'; gallery: GalleryItem[] }
  | { type: 'engine_busy' }
  | { type: 'engine_step'; step: EngineStep }
  | { type: 'engine_done' }
  | { type: 'engine_error'; message: string }
  | { type: 'engine_status'; engine: EngineStatus }
  | { type: 'engine_state'; ev: EngineStateEvent }
  | { type: 'dl_start'; model_id: string }
  | { type: 'dl_progress'; p: Omit<DownloadItem, 'state' | 'started'> }
  | { type: 'dl_done'; model_id: string }
  | { type: 'dl_error'; model_id: string; message: string }
  | { type: 'dl_remove'; model_id: string }
  | { type: 'job_meta'; job_id: string; model_id: string; prompt: string; gpu_index: number }
  | { type: 'job_progress'; p: JobProgress }
  | { type: 'job_done'; job_id: string; video_path: string }
  | { type: 'job_error'; job_id: string; message: string };

const blankJob = (job_id: string): JobItem => ({
  job_id,
  model_id: '',
  prompt: '',
  gpu_index: 0,
  state: 'queued',
  step: 0,
  total_steps: 0,
  percent: 0,
  vram_used_gb: 0,
  created: Date.now(),
});

function reducer(s: State, a: Action): State {
  switch (a.type) {
    case 'loaded':
      return {
        ...s,
        loaded: true,
        loadError: a.error,
        hardware: a.hardware,
        settings: a.settings,
        engine: a.engine,
        catalog: a.catalog,
      };
    case 'settings':
      return { ...s, settings: a.settings };
    case 'catalog':
      return { ...s, catalog: a.catalog };
    case 'gallery':
      return { ...s, gallery: a.gallery };
    case 'engine_status':
      return { ...s, engine: a.engine };
    case 'engine_busy':
      return { ...s, engineBusy: true, engineError: null };
    case 'engine_step': {
      const engine = s.engine ?? { installed: false, steps: [], backend: '' };
      const exists = engine.steps.some((x) => x.id === a.step.id);
      const steps = exists
        ? engine.steps.map((x) => (x.id === a.step.id ? a.step : x))
        : [...engine.steps, a.step];
      return { ...s, engineBusy: true, engine: { ...engine, steps } };
    }
    case 'engine_done': {
      const engine = s.engine ?? { installed: true, steps: [], backend: '' };
      return {
        ...s,
        engineBusy: false,
        engine: {
          ...engine,
          installed: true,
          steps: engine.steps.map((x) => ({ ...x, state: 'done', progress: 1 })),
        },
      };
    }
    case 'engine_error':
      return { ...s, engineBusy: false, engineError: a.message };
    case 'engine_state':
      return { ...s, engines: { ...s.engines, [a.ev.gpu_index]: a.ev } };
    case 'dl_start':
      return {
        ...s,
        downloads: {
          ...s.downloads,
          [a.model_id]: { model_id: a.model_id, state: 'active', bytes: 0, total: 0, speed_bps: 0, eta_s: 0, started: Date.now() },
        },
      };
    case 'dl_progress': {
      const cur = s.downloads[a.p.model_id];
      if (cur && cur.state !== 'active') return s;
      return {
        ...s,
        downloads: {
          ...s.downloads,
          [a.p.model_id]: { ...(cur ?? { started: Date.now() }), ...a.p, state: 'active' },
        },
      };
    }
    case 'dl_done': {
      const cur = s.downloads[a.model_id];
      return {
        ...s,
        downloads: {
          ...s.downloads,
          [a.model_id]: {
            model_id: a.model_id,
            bytes: cur?.total ?? 0,
            total: cur?.total ?? 0,
            speed_bps: 0,
            eta_s: 0,
            started: cur?.started ?? Date.now(),
            state: 'done',
            finished: Date.now(),
          },
        },
      };
    }
    case 'dl_error': {
      const cur = s.downloads[a.model_id];
      return {
        ...s,
        downloads: {
          ...s.downloads,
          [a.model_id]: {
            model_id: a.model_id,
            bytes: cur?.bytes ?? 0,
            total: cur?.total ?? 0,
            speed_bps: 0,
            eta_s: 0,
            started: cur?.started ?? Date.now(),
            state: 'error',
            message: a.message,
            finished: Date.now(),
          },
        },
      };
    }
    case 'dl_remove': {
      const downloads = { ...s.downloads };
      delete downloads[a.model_id];
      return { ...s, downloads };
    }
    case 'job_meta': {
      const cur = s.jobs[a.job_id] ?? blankJob(a.job_id);
      return {
        ...s,
        jobs: { ...s.jobs, [a.job_id]: { ...cur, model_id: a.model_id, prompt: a.prompt, gpu_index: a.gpu_index } },
      };
    }
    case 'job_progress': {
      const cur = s.jobs[a.p.job_id] ?? blankJob(a.p.job_id);
      if (cur.state === 'done' || cur.state === 'error') return s;
      return {
        ...s,
        jobs: {
          ...s.jobs,
          [a.p.job_id]: {
            ...cur,
            state: 'running',
            step: a.p.step,
            total_steps: a.p.total_steps,
            percent: a.p.percent,
            vram_used_gb: a.p.vram_used_gb,
          },
        },
      };
    }
    case 'job_done': {
      const cur = s.jobs[a.job_id] ?? blankJob(a.job_id);
      return {
        ...s,
        jobs: { ...s.jobs, [a.job_id]: { ...cur, state: 'done', percent: 100, video_path: a.video_path } },
      };
    }
    case 'job_error': {
      const cur = s.jobs[a.job_id] ?? blankJob(a.job_id);
      if (cur.state === 'done') return s;
      return { ...s, jobs: { ...s.jobs, [a.job_id]: { ...cur, state: 'error', message: a.message } } };
    }
  }
}

interface Actions {
  refreshCatalog: () => Promise<void>;
  refreshGallery: () => Promise<void>;
  saveSettings: (s: Settings) => Promise<void>;
  installEngine: () => Promise<void>;
  installModel: (m: CatalogModel) => Promise<void>;
  cancelDownload: (modelId: string) => Promise<void>;
  clearDownload: (modelId: string) => void;
  deleteModel: (modelId: string) => Promise<void>;
  startEngines: () => Promise<void>;
  generate: (job: Job, prompt: string) => Promise<string>;
  cancelJob: (jobId: string) => Promise<void>;
}

interface Ctx extends Actions {
  state: State;
  /** GPUs the app uses: settings.gpu_indices limited to supported GPUs (all supported if none chosen),
   *  of the maker the engine is built for. */
  activeGpus: Hardware['gpus'];
}

const AppCtx = createContext<Ctx | null>(null);

export function useApp(): Ctx {
  const c = useContext(AppCtx);
  if (!c) throw new Error('useApp outside AppProvider');
  return c;
}

const errText = (e: unknown): string => (e instanceof Error ? e.message : typeof e === 'string' ? e : JSON.stringify(e));

export function AppProvider({ children }: { children: ReactNode }) {
  const [state, dispatch] = useReducer(reducer, initial);
  const stateRef = useRef(state);
  stateRef.current = state;

  const refreshCatalog = useCallback(async () => {
    try {
      dispatch({ type: 'catalog', catalog: await api.getCatalog() });
    } catch (e) {
      console.error('get_catalog failed', e);
    }
  }, []);

  const refreshGallery = useCallback(async () => {
    try {
      dispatch({ type: 'gallery', gallery: await api.listGallery() });
    } catch (e) {
      console.error('list_gallery failed', e);
    }
  }, []);

  // First load.
  useEffect(() => {
    let alive = true;
    (async () => {
      const errors: string[] = [];
      const safe = async <T,>(label: string, p: Promise<T>): Promise<T | null> => {
        try {
          return await p;
        } catch (e) {
          errors.push(`${label}: ${errText(e)}`);
          return null;
        }
      };
      const [hardware, settings, engine, catalog] = await Promise.all([
        safe('get_hardware', api.getHardware()),
        safe('get_settings', api.getSettings()),
        safe('get_engine_status', api.getEngineStatus()),
        safe('get_catalog', api.getCatalog()),
      ]);
      if (!alive) return;
      dispatch({
        type: 'loaded',
        hardware,
        settings,
        engine,
        catalog: catalog ?? [],
        error: errors.length ? errors.join('\n') : null,
      });
    })();
    return () => {
      alive = false;
    };
  }, []);

  // Backend events.
  useEffect(() => {
    const offs = [
      api.on('engine-progress', (step) => dispatch({ type: 'engine_step', step })),
      api.on('engine-done', () => {
        dispatch({ type: 'engine_done' });
        api.getEngineStatus().then((engine) => dispatch({ type: 'engine_status', engine })).catch(() => {});
      }),
      api.on('engine-error', (p) => dispatch({ type: 'engine_error', message: p?.message ?? 'Engine setup failed.' })),
      api.on('engine-state', (ev) => dispatch({ type: 'engine_state', ev })),
      api.on('download-progress', (p) =>
        dispatch({
          type: 'dl_progress',
          p: { model_id: p.model_id, bytes: p.bytes, total: p.total, speed_bps: p.speed_bps, eta_s: p.eta_s },
        }),
      ),
      api.on('download-done', (p) => {
        dispatch({ type: 'dl_done', model_id: p.model_id });
        void refreshCatalog();
      }),
      api.on('download-error', (p) =>
        dispatch({ type: 'dl_error', model_id: p.model_id, message: p.message ?? 'Download failed.' }),
      ),
      api.on('job-progress', (p) => dispatch({ type: 'job_progress', p })),
      api.on('job-done', (p) => {
        dispatch({ type: 'job_done', job_id: p.job_id, video_path: p.video_path });
        void refreshGallery();
      }),
      api.on('job-error', (p) => dispatch({ type: 'job_error', job_id: p.job_id, message: p.message ?? 'Generation failed.' })),
    ];
    return () => offs.forEach((off) => off());
  }, [refreshCatalog, refreshGallery]);

  const actions = useMemo<Actions>(
    () => ({
      refreshCatalog,
      refreshGallery,
      saveSettings: async (s) => {
        await api.saveSettings(s);
        // Another graphics card can need another engine build: ask again.
        const engine = await api.getEngineStatus().catch(() => null);
        dispatch({ type: 'settings', settings: s });
        if (engine) dispatch({ type: 'engine_status', engine });
        await refreshCatalog();
      },
      installEngine: async () => {
        dispatch({ type: 'engine_busy' });
        try {
          await api.installEngine();
        } catch (e) {
          dispatch({ type: 'engine_error', message: errText(e) });
        }
      },
      installModel: async (m) => {
        const variant = variantIdOf(m);
        if (!variant) return;
        dispatch({ type: 'dl_start', model_id: m.id });
        try {
          await api.installModel(m.id, variant);
        } catch (e) {
          dispatch({ type: 'dl_error', model_id: m.id, message: errText(e) });
        }
      },
      cancelDownload: async (modelId) => {
        // Remove the row first: the "cancelled" event that follows puts it back (with "Remove files").
        dispatch({ type: 'dl_remove', model_id: modelId });
        await api.cancelDownload(modelId);
      },
      clearDownload: (modelId) => dispatch({ type: 'dl_remove', model_id: modelId }),
      deleteModel: async (modelId) => {
        await api.deleteModel(modelId);
        dispatch({ type: 'dl_remove', model_id: modelId });
        await refreshCatalog();
      },
      startEngines: async () => {
        await api.startEngines();
      },
      generate: async (job, prompt) => {
        const id = await api.generate(job);
        dispatch({ type: 'job_meta', job_id: id, model_id: job.model_id, prompt, gpu_index: job.gpu_index });
        return id;
      },
      cancelJob: async (jobId) => {
        await api.cancelJob(jobId);
      },
    }),
    [refreshCatalog, refreshGallery],
  );

  const engineBackend = state.engine?.backend;
  const activeGpus = useMemo(() => {
    const supported = (state.hardware?.gpus ?? []).filter((g) => g.supported);
    const chosen = state.settings?.gpu_indices ?? [];
    const picked = supported.filter((g) => chosen.includes(g.index));
    const list = picked.length ? picked : supported;
    // One engine build per install: a card of another maker never gets an engine (engine_gpus).
    const same = list.filter((g) => g.backend === engineBackend);
    return same.length ? same : list;
  }, [state.hardware, state.settings, engineBackend]);

  const value = useMemo<Ctx>(() => ({ state, activeGpus, ...actions }), [state, activeGpus, actions]);
  return <AppCtx.Provider value={value}>{children}</AppCtx.Provider>;
}
