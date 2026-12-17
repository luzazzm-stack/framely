import { useMemo, useState, type ReactNode } from 'react';
import { FitBadge, ProgressBar } from '../components/Bits';
import { IconSearch } from '../components/Icons';
import { cannotRunLabel, fmtBytes, fmtDuration, fmtSpeed, isLowMemory, LOW_MEMORY_WARNING, variantOf } from '../format';
import { navigate } from '../router';
import { useApp, type DownloadItem } from '../store';
import type { CatalogModel, Disk, Fit, Gpu } from '../types';

type FitFilter = 'all' | Fit;
type Cap = 't2v' | 'i2v' | 'audio';

const fitFilters: { id: FitFilter; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'well', label: 'Runs well' },
  { id: 'slow', label: 'Runs slowly' },
  { id: 'no', label: "Won't fit" },
];
const capFilters: { id: Cap; label: string }[] = [
  { id: 't2v', label: 'Text to video' },
  { id: 'i2v', label: 'Photo to video' },
  { id: 'audio', label: 'With sound' },
];

function hasCap(m: CatalogModel, c: Cap): boolean {
  return c === 'audio' ? m.audio : m.modes.includes(c);
}

function diskFor(path: string | undefined, disks: Disk[]): Disk | null {
  if (!disks.length) return null;
  const p = (path ?? '').toUpperCase();
  const hit = disks.find((d) => p.startsWith(d.mount.toUpperCase().replace(/[\\/]+$/, '')));
  return hit ?? [...disks].sort((a, b) => b.free_gb - a.free_gb)[0];
}

function HardwareStrip() {
  const { state, activeGpus } = useApp();
  const hw = state.hardware;
  if (!hw) return null;
  const disk = diskFor(state.settings?.models_dir, hw.disks);
  const inUse = (g: Gpu) => activeGpus.some((a) => a.index === g.index);
  return (
    <section className="hw-strip" aria-label="Your hardware">
      {hw.gpus.map((g, i) => (
        <div key={g.index} className={`hw-card${inUse(g) ? ' is-use' : ''}`}>
          <div className="hw-label">
            GPU {i + 1} · {!g.supported ? 'not supported' : inUse(g) ? (activeGpus[0]?.index === g.index ? 'in use' : 'second queue') : 'not in use'}
          </div>
          <div className="hw-value">{g.name.replace(/^NVIDIA GeForce /, 'NVIDIA ')}</div>
          <div className="hw-sub">
            {g.vram_gb} GB VRAM{g.supported ? '' : g.note ? ` · ${g.note}` : ''}
          </div>
        </div>
      ))}
      {hw.gpus.length === 0 && (
        <div className="hw-card">
          <div className="hw-label">Graphics</div>
          <div className="hw-value">No graphics card found</div>
          <div className="hw-sub">Models need a supported GPU</div>
        </div>
      )}
      <div className="hw-card">
        <div className="hw-label">System memory</div>
        <div className="hw-value">{hw.ram_gb} GB</div>
        <div className="hw-sub">Big models spill over here</div>
      </div>
      <div className="hw-card">
        <div className="hw-label">Free disk{disk ? ` · ${disk.mount}` : ''}</div>
        <div className="hw-value">{disk ? `${Math.round(disk.free_gb)} GB` : 'Unknown'}</div>
        <div className="hw-sub">
          Models take 5 to 80 GB each{disk ? (disk.ssd ? ' · SSD' : ' · hard disk') : ''}
        </div>
      </div>
    </section>
  );
}

function ModelCard({ m, dl }: { m: CatalogModel; dl?: DownloadItem }) {
  const { installModel, cancelDownload } = useApp();
  const v = variantOf(m);
  const downloading = dl?.state === 'active';
  const est = v?.est_seconds_5s_720p_16gb;
  const frac = dl && dl.total > 0 ? dl.bytes / dl.total : 0;

  let action: ReactNode;
  if (downloading) {
    action = (
      <button type="button" className="btn btn-ghost card-action" onClick={() => void cancelDownload(m.id)}>
        Cancel download
      </button>
    );
  } else if (m.installed) {
    action = (
      <button type="button" className="btn btn-ghost card-action" onClick={() => navigate('create', { model: m.id })}>
        Open
      </button>
    );
  } else if (m.fit === 'no') {
    action = (
      <button type="button" className="btn btn-off card-action" disabled>
        {cannotRunLabel(m)}
      </button>
    );
  } else {
    action = (
      <button type="button" className="btn btn-primary card-action" onClick={() => void installModel(m)}>
        Install
      </button>
    );
  }

  return (
    <article className="card model-card" aria-label={m.name}>
      <div className="model-head">
        <div>
          <h2 className="h3">{m.name}</h2>
          <div className="muted xs">
            {m.maker} · {m.license}
          </div>
        </div>
        <FitBadge fit={m.fit} />
      </div>
      <div className="model-desc">{m.description}</div>
      {m.reason && m.fit !== 'well' && <div className={`model-reason reason-${m.fit}`}>{m.reason}</div>}
      {isLowMemory(m) && (
        <div className="warn-box" role="note">
          {LOW_MEMORY_WARNING}
        </div>
      )}
      <div className="chips-row">
        <span className="tag">
          {v ? `${v.label} · ` : ''}
          {m.download_gb} GB download
        </span>
        {est ? <span className="tag">~{fmtDuration(est)} for 5 s 720p</span> : null}
      </div>
      <div className="chips-row">
        {m.modes.includes('t2v') && <span className="tag tag-line">Text to video</span>}
        {m.modes.includes('i2v') && <span className="tag tag-line">Photo to video</span>}
        {m.audio && <span className="tag tag-line">Sound</span>}
      </div>
      {downloading && dl && (
        <div className="dl-inline">
          <ProgressBar value={frac} label={`Downloading ${m.name}`} />
          <div className="muted xs">
            {fmtBytes(dl.bytes)} of {fmtBytes(dl.total)} · {Math.round(frac * 100)}%
            {dl.speed_bps > 0 ? ` · ${fmtSpeed(dl.speed_bps)}` : ''}
            {dl.eta_s > 0 ? ` · ${fmtDuration(dl.eta_s)} left` : ''}
          </div>
        </div>
      )}
      {dl?.state === 'error' && (
        <div className="note-err" role="alert">
          {dl.message ?? 'Download failed.'}
        </div>
      )}
      {action}
    </article>
  );
}

export function Models() {
  const { state } = useApp();
  const [fit, setFit] = useState<FitFilter>('all');
  const [caps, setCaps] = useState<Cap[]>([]);
  const [query, setQuery] = useState('');

  const counts = useMemo(() => {
    const c = { all: state.catalog.length, well: 0, slow: 0, no: 0 };
    for (const m of state.catalog) c[m.fit]++;
    return c;
  }, [state.catalog]);

  const shown = useMemo(() => {
    const q = query.trim().toLowerCase();
    return state.catalog.filter(
      (m) =>
        (fit === 'all' || m.fit === fit) &&
        caps.every((c) => hasCap(m, c)) &&
        (!q || `${m.name} ${m.maker} ${m.description}`.toLowerCase().includes(q)),
    );
  }, [state.catalog, fit, caps, query]);

  const toggleCap = (c: Cap) => setCaps((cur) => (cur.includes(c) ? cur.filter((x) => x !== c) : [...cur, c]));

  return (
    <>
      <div className="page-head">
        <div>
          <h1 className="h1">Models for your PC</h1>
          <p className="lead">
            Every model is checked against your graphics card, memory and disk. Install one to start making videos.
          </p>
        </div>
        <label className="search">
          <IconSearch />
          <input
            type="search"
            placeholder="Search models"
            aria-label="Search models"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
      </div>

      <HardwareStrip />

      <div className="filters">
        <div role="group" aria-label="Filter by fit" className="chips">
          {fitFilters.map((f) => (
            <button
              key={f.id}
              type="button"
              className={`chip${fit === f.id ? ' is-on' : ''}`}
              aria-pressed={fit === f.id}
              onClick={() => setFit(f.id)}
            >
              {f.label} <span className="chip-n">{counts[f.id]}</span>
            </button>
          ))}
        </div>
        <span className="chips-sep" aria-hidden="true" />
        <div role="group" aria-label="Filter by feature" className="chips">
          {capFilters.map((f) => (
            <button
              key={f.id}
              type="button"
              className={`chip${caps.includes(f.id) ? ' is-on' : ''}`}
              aria-pressed={caps.includes(f.id)}
              onClick={() => toggleCap(f.id)}
            >
              {f.label}
            </button>
          ))}
        </div>
      </div>

      {state.catalog.length === 0 ? (
        <div className="empty">The model list could not be loaded. Check your connection, then reopen Framely.</div>
      ) : shown.length === 0 ? (
        <div className="empty">No models match these filters.</div>
      ) : (
        <section className="model-grid" aria-label="Models">
          {shown.map((m) => (
            <ModelCard key={m.id} m={m} dl={state.downloads[m.id]} />
          ))}
        </section>
      )}
    </>
  );
}
