// The only file that talks to the backend. Everything else imports `api` from here.
// Outside Tauri (plain browser, `npm run dev`) every call is answered by ./mock.ts.

import { invoke, convertFileSrc } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import * as mock from './mock';
import type {
  Catalog,
  CatalogModel,
  EngineStatus,
  EventMap,
  EventName,
  GalleryItem,
  Hardware,
  Job,
  Settings,
} from './types';

export const isTauri = (): boolean =>
  typeof window !== 'undefined' && window.__TAURI_INTERNALS__ !== undefined;

const camel = (s: string): string => s.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());

// Tauri 2 maps JS camelCase keys to Rust snake_case args by default, but a command can opt out.
// The contract writes snake_case, so send both spellings. Unknown keys are ignored by Tauri.
function bothCases(args: Record<string, unknown>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(args)) {
    out[k] = v;
    out[camel(k)] = v;
  }
  return out;
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauri()) return (await mock.invoke(cmd, args ?? {})) as T;
  return invoke<T>(cmd, args ? bothCases(args) : undefined);
}

export const api = {
  getHardware: () => call<Hardware>('get_hardware'),
  getSettings: () => call<Settings>('get_settings'),
  saveSettings: (settings: Settings) => call<void>('save_settings', { settings }),

  getEngineStatus: () => call<EngineStatus>('get_engine_status'),
  installEngine: () => call<void>('install_engine'),

  // Accepts either { version, models } or a bare array, so a small backend change does not break the UI.
  getCatalog: async (): Promise<CatalogModel[]> => {
    const c = await call<Catalog | CatalogModel[]>('get_catalog');
    return Array.isArray(c) ? c : c.models;
  },
  installModel: (modelId: string, variantId: string) =>
    call<void>('install_model', { model_id: modelId, variant_id: variantId }),
  cancelDownload: (modelId: string) => call<void>('cancel_download', { model_id: modelId }),
  deleteModel: (modelId: string) => call<void>('delete_model', { model_id: modelId }),

  startEngines: () => call<void>('start_engines'),
  stopEngines: () => call<void>('stop_engines'),

  generate: (job: Job) => call<string>('generate', { job }),
  cancelJob: (jobId: string) => call<void>('cancel_job', { job_id: jobId }),

  listGallery: () => call<GalleryItem[]>('list_gallery'),
  openPath: (path: string) => call<void>('open_path', { path }),

  // Needs the dialog plugin registered in the Rust backend (tauri_plugin_dialog).
  pickFolder: async (current?: string): Promise<string | null> => {
    if (!isTauri()) return mock.pickFolder(current);
    const r = await openDialog({ directory: true, multiple: false, defaultPath: current || undefined });
    return typeof r === 'string' ? r : null;
  },
  pickImage: async (): Promise<string | null> => {
    if (!isTauri()) return mock.pickImage();
    const r = await openDialog({
      directory: false,
      multiple: false,
      filters: [{ name: 'Photos', extensions: ['png', 'jpg', 'jpeg', 'webp', 'bmp'] }],
    });
    return typeof r === 'string' ? r : null;
  },

  // Turn a local file path into a URL the webview can load (needs the asset protocol enabled).
  fileUrl: (path: string | null | undefined): string => {
    if (!path) return '';
    return isTauri() ? convertFileSrc(path) : mock.fileUrl(path);
  },

  // Subscribe to a backend event. Returns an unsubscribe function.
  on: <E extends EventName>(name: E, handler: (payload: EventMap[E]) => void): (() => void) => {
    if (!isTauri()) return mock.listen(name, handler);
    let off: (() => void) | null = null;
    let cancelled = false;
    listen<EventMap[E]>(name, (e) => handler(e.payload)).then((fn) => {
      if (cancelled) fn();
      else off = fn;
    });
    return () => {
      cancelled = true;
      if (off) off();
    };
  },
};
