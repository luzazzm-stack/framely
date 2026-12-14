import type { CatalogModel, Fit, ModelVariant } from './types';

export function variantOf(m: CatalogModel): ModelVariant | null {
  const cv = m.chosen_variant;
  if (!cv) return m.variants[0] ?? null;
  if (typeof cv === 'object') return cv;
  return m.variants.find((v) => v.id === cv) ?? m.variants[0] ?? null;
}

export function variantIdOf(m: CatalogModel): string | null {
  const v = variantOf(m);
  return v ? v.id : typeof m.chosen_variant === 'string' ? m.chosen_variant : null;
}

export function fmtBytes(b: number): string {
  if (!isFinite(b) || b <= 0) return '0 MB';
  const gb = b / 1e9;
  if (gb >= 1) return `${gb.toFixed(gb >= 10 ? 0 : 1)} GB`;
  return `${Math.round(b / 1e6)} MB`;
}

export function fmtSpeed(bps: number): string {
  return bps > 0 ? `${(bps / 1e6).toFixed(0)} MB/s` : '';
}

export function fmtDuration(seconds: number): string {
  if (!isFinite(seconds) || seconds <= 0) return '';
  if (seconds < 90) return `${Math.round(seconds)} s`;
  const m = seconds / 60;
  if (m < 90) return `${Math.round(m)} min`;
  const h = Math.floor(m / 60);
  return `${h} h ${Math.round(m - h * 60)} min`;
}

export function fmtDate(v: string | number): string {
  const d = typeof v === 'number' ? new Date(v < 1e12 ? v * 1000 : v) : new Date(v);
  if (isNaN(d.getTime())) return '';
  return d.toLocaleString(undefined, { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
}

export function dirname(path: string): string {
  const i = Math.max(path.lastIndexOf('\\'), path.lastIndexOf('/'));
  return i > 0 ? path.slice(0, i) : path;
}

export const fitLabel: Record<Fit, string> = {
  well: 'Runs well',
  slow: 'Runs slowly',
  no: "Won't fit",
};

export function shorten(text: string, max = 60): string {
  const t = text.trim().replace(/\s+/g, ' ');
  return t.length > max ? t.slice(0, max - 1).trimEnd() + '…' : t;
}

export function shortGpu(name: string): string {
  return name.replace(/^(NVIDIA GeForce|NVIDIA|AMD Radeon|AMD|Intel\(R\)|Intel)\s+/i, '').trim();
}
