import { useEffect, useMemo, useState, type KeyboardEvent } from 'react';
import { api } from '../api';
import { ProgressBar, Thumb } from '../components/Bits';
import { IconImage } from '../components/Icons';
import { fmtDuration, isLowMemory, LOW_MEMORY_WARNING, shortGpu, shorten, variantOf } from '../format';
import { navigate } from '../router';
import { useApp, type JobItem } from '../store';
import type { Mode, ModelVariant } from '../types';

const LENGTHS = [3, 5, 8];
const QUALITY: Record<string, { width: number; height: number }> = {
  '480p': { width: 832, height: 480 },
  '720p': { width: 1280, height: 704 },
};

const pixelsOf = (s: { width: number; height: number }) => s.width * s.height;

// The quality this version is made for, from the size in its defaults.
function qualityOf(v: ModelVariant | null): string {
  const d = v?.defaults;
  if (!d?.width || !d?.height) return '720p';
  return pixelsOf(d) < (pixelsOf(QUALITY['480p']) + pixelsOf(QUALITY['720p'])) / 2 ? '480p' : '720p';
}

// The version's own size for the quality it is made for, the standard size otherwise.
function sizeFor(v: ModelVariant | null, quality: string): { width: number; height: number } {
  const d = v?.defaults;
  if (d?.width && d?.height && quality === qualityOf(v)) return { width: d.width, height: d.height };
  return QUALITY[quality];
}

function RadioGroup({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: string;
  options: { id: string; label: string }[];
  onChange: (id: string) => void;
}) {
  const onKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    const i = options.findIndex((o) => o.id === value);
    let next = -1;
    if (e.key === 'ArrowRight' || e.key === 'ArrowDown') next = (i + 1) % options.length;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') next = (i - 1 + options.length) % options.length;
    if (next >= 0) {
      e.preventDefault();
      onChange(options[next].id);
      const btns = e.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>('[role=radio]');
      btns?.[next]?.focus();
    }
  };
  return (
    <div role="radiogroup" aria-label={label} className="field">
      <span className="label">{label}</span>
      <div className="radio-grid">
        {options.map((o) => (
          <button
            key={o.id}
            type="button"
            role="radio"
            aria-checked={o.id === value}
            tabIndex={o.id === value ? 0 : -1}
            className={`radio${o.id === value ? ' is-on' : ''}`}
            onClick={() => onChange(o.id)}
            onKeyDown={onKey}
          >
            {o.label}
          </button>
        ))}
      </div>
    </div>
  );
}

function estimateSeconds(v: ModelVariant | null, secs: number, quality: string): number {
  const base = v?.est_seconds_5s_720p_16gb;
  if (!base) return 0;
  return base * (secs / 5) * (pixelsOf(sizeFor(v, quality)) / pixelsOf(QUALITY['720p']));
}

export function Create({ preselect }: { preselect: string | null }) {
  const { state, activeGpus, startEngines, generate, cancelJob } = useApp();
  const installedModels = useMemo(() => state.catalog.filter((m) => m.installed), [state.catalog]);

  const [modelId, setModelId] = useState('');
  const [prompt, setPrompt] = useState('');
  const [imagePath, setImagePath] = useState<string | null>(null);
  const [secs, setSecs] = useState(5);
  // The quality the user picked, kept only for the model version it was picked for.
  const [picked, setPicked] = useState<{ version: string; quality: string } | null>(null);
  const [run, setRun] = useState('');
  const [selected, setSelected] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [confirming, setConfirming] = useState(false);

  // Pick a model: the one from the link, else keep the current, else the first installed.
  useEffect(() => {
    if (!installedModels.length) return;
    setModelId((cur) => {
      if (preselect && installedModels.some((m) => m.id === preselect) && cur !== preselect) return preselect;
      return installedModels.some((m) => m.id === cur) ? cur : installedModels[0].id;
    });
  }, [installedModels, preselect]);

  // Default GPU choice.
  useEffect(() => {
    if (!activeGpus.length) return;
    setRun((cur) => {
      if (cur === 'both' && activeGpus.length >= 2) return cur;
      if (activeGpus.some((g) => `gpu${g.index}` === cur)) return cur;
      return `gpu${activeGpus[0].index}`;
    });
  }, [activeGpus]);

  const model = installedModels.find((m) => m.id === modelId);
  const engineInstalled = !!state.engine?.installed;
  const variant = model ? variantOf(model) : null;
  const version = `${modelId}/${variant?.id ?? ''}`;
  const quality = picked?.version === version ? picked.quality : qualityOf(variant);
  const tooLarge =
    !!variant?.defaults?.width && pixelsOf(sizeFor(variant, quality)) > 1.25 * pixelsOf(variant.defaults);

  // Start the engines once Create is open and the engine is installed.
  const gpuKey = activeGpus.map((g) => g.index).join(',');
  useEffect(() => {
    if (!engineInstalled || !activeGpus.length) return;
    const missing = activeGpus.some((g) => state.engines[g.index]?.state !== 'ready');
    if (missing) void restartEngines();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [engineInstalled, gpuKey]);

  const targets = run === 'both' ? activeGpus : activeGpus.filter((g) => `gpu${g.index}` === run);
  const engineReady = targets.length > 0 && targets.every((g) => state.engines[g.index]?.state === 'ready');
  const engineFailed = targets.some((g) => state.engines[g.index]?.state === 'error');

  // Low-memory mode on any chosen GPU: show the warning and ask once before Generate.
  const lowMem = isLowMemory(model, targets.map((g) => g.index));
  useEffect(() => setConfirming(false), [modelId, run, lowMem]);

  const modes: Mode[] = model?.modes ?? [];
  const canPhoto = modes.includes('i2v');
  const mode: Mode = imagePath && canPhoto ? 'i2v' : 't2v';
  const needsPhoto = !!model && !modes.includes('t2v') && !imagePath;

  // Drop the photo if the chosen model cannot use one.
  useEffect(() => {
    if (model && !canPhoto && imagePath) setImagePath(null);
  }, [model, canPhoto, imagePath]);

  const est = estimateSeconds(variant, secs, quality);

  const onGenerate = async () => {
    if (!model) return;
    setConfirming(false);
    const v = variant;
    if (!v) {
      setError('This model has no usable variant.');
      return;
    }
    setError('');
    setBusy(true);
    try {
      const q = sizeFor(v, quality);
      const fps = v.defaults.fps || 24;
      const frames = Math.round((secs * fps) / 8) * 8 + 1;
      let first: string | null = null;
      for (const g of targets) {
        const id = await generate(
          {
            model_id: model.id,
            mode,
            prompt: prompt.trim(),
            negative: '',
            image_path: mode === 'i2v' ? (imagePath ?? undefined) : undefined,
            width: q.width,
            height: q.height,
            frames,
            fps,
            steps: v.defaults.steps,
            gpu_index: g.index,
          },
          prompt.trim(),
        );
        first = first ?? id;
      }
      if (first) setSelected(first);
    } catch (e) {
      setError(`Could not start the video: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const restartEngines = async () => {
    setError('');
    try {
      await startEngines();
    } catch (e) {
      setError(`Could not start the engine: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const pickPhoto = async () => {
    const p = await api.pickImage();
    if (p) setImagePath(p);
  };

  const jobs = useMemo(() => Object.values(state.jobs).sort((a, b) => b.created - a.created), [state.jobs]);
  const current: JobItem | undefined =
    (selected ? state.jobs[selected] : undefined) ??
    jobs.find((j) => j.state === 'running') ??
    jobs.find((j) => j.state === 'queued') ??
    jobs[0];

  const gpuName = (index: number) => {
    const g = state.hardware?.gpus.find((x) => x.index === index);
    return g ? shortGpu(g.name) : `GPU ${index + 1}`;
  };
  const modelName = (id: string) => state.catalog.find((m) => m.id === id)?.name ?? id;
  const thumbFor = (j: JobItem) => {
    const g = j.video_path ? state.gallery.find((x) => x.path === j.video_path) : undefined;
    return api.fileUrl(g?.thumb_path);
  };

  const runOptions = [
    ...activeGpus.map((g) => ({ id: `gpu${g.index}`, label: shortGpu(g.name) })),
    ...(activeGpus.length >= 2 ? [{ id: 'both', label: `Both · ${activeGpus.length} at once` }] : []),
  ];

  const genDisabled =
    busy || !model || !prompt.trim() || needsPhoto || !engineInstalled || !engineReady || targets.length === 0;
  const genLabel = !engineInstalled
    ? 'Engine not installed'
    : !engineReady && !engineFailed
      ? 'Starting the engine...'
      : `Generate${est ? ` · about ${fmtDuration(est)}` : ''}`;

  if (!installedModels.length) {
    return (
      <>
        <h1 className="h1">Create a video</h1>
        <div className="empty">
          <p>No models are installed yet. Install one to start making videos.</p>
          <button type="button" className="btn btn-primary" onClick={() => navigate('models')}>
            Browse models
          </button>
        </div>
      </>
    );
  }

  return (
    <div className="create">
      <section className="create-form" aria-label="Video settings">
        <h1 className="h1 h1-sm">Create a video</h1>

        {!engineInstalled && (
          <div className="alert" role="alert">
            The video engine is not installed yet.{' '}
            <button type="button" className="link-btn" onClick={() => navigate('setup')}>
              Open setup
            </button>
          </div>
        )}

        <div className="field">
          <label htmlFor="model" className="label">
            Model
          </label>
          <select id="model" className="input" value={modelId} onChange={(e) => setModelId(e.target.value)}>
            {installedModels.map((m) => (
              <option key={m.id} value={m.id}>
                {m.name} · {m.fit === 'well' ? 'runs well' : m.low_memory ? 'low-memory mode' : m.fit === 'slow' ? 'runs slowly' : "won't fit"}
              </option>
            ))}
          </select>
        </div>

        {lowMem && (
          <div className="warn-box" role="note">
            {LOW_MEMORY_WARNING}
          </div>
        )}

        <div className="field">
          <label htmlFor="prompt" className="label">
            Describe the video
          </label>
          <textarea
            id="prompt"
            className="input textarea"
            rows={5}
            placeholder="Slow drone shot over a misty mountain village at sunrise, prayer flags moving in the wind."
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
          />
        </div>

        {imagePath ? (
          <div className="photo-row">
            <Thumb src={api.fileUrl(imagePath)} className="photo-thumb" />
            <div className="photo-name">
              <div className="label">Photo to animate</div>
              <div className="muted xs ellipsis">{imagePath}</div>
            </div>
            <button type="button" className="btn btn-ghost btn-sm" onClick={() => setImagePath(null)}>
              Remove
            </button>
          </div>
        ) : (
          <button type="button" className="photo-btn" disabled={!canPhoto} onClick={() => void pickPhoto()}>
            <IconImage />
            {canPhoto ? 'Add a photo to animate (optional)' : 'This model makes video from text only'}
          </button>
        )}
        {needsPhoto && <div className="note-err">This model needs a photo to start from.</div>}

        <div className="two">
          <div className="field">
            <label htmlFor="len" className="label">
              Length
            </label>
            <select id="len" className="input" value={secs} onChange={(e) => setSecs(Number(e.target.value))}>
              {LENGTHS.map((l) => (
                <option key={l} value={l}>
                  {l} seconds
                </option>
              ))}
            </select>
          </div>
          <div className="field">
            <label htmlFor="res" className="label">
              Quality
            </label>
            <select
              id="res"
              className="input"
              value={quality}
              onChange={(e) => setPicked({ version, quality: e.target.value })}
            >
              {Object.keys(QUALITY).map((q) => (
                <option key={q} value={q}>
                  {q}
                </option>
              ))}
            </select>
          </div>
        </div>

        {tooLarge && (
          <div className="warn-box" role="note">
            This version of the model is made for {qualityOf(variant)}. {quality} is much slower, may look worse and may run
            out of video memory.
          </div>
        )}

        {runOptions.length > 0 ? (
          <RadioGroup label="Run on" value={run} options={runOptions} onChange={setRun} />
        ) : (
          <div className="note-err">No supported graphics card was found.</div>
        )}

        {error && (
          <div className="alert" role="alert">
            {error}
          </div>
        )}
        {engineFailed && (
          <div className="alert" role="alert">
            The engine stopped or did not start on the chosen GPU. See the log in the Framely logs folder.{' '}
            <button type="button" className="link-btn" onClick={() => void restartEngines()}>
              Start it again
            </button>
          </div>
        )}

        {confirming ? (
          <div className="warn-box warn-confirm" role="alertdialog" aria-label="Confirm low-memory mode">
            <strong>Start this video in low-memory mode?</strong>
            <span>
              It will be slow and will use most of your PC's memory and disk. Close games, browsers and other heavy apps first.
            </span>
            <div className="warn-actions">
              <button type="button" className="btn btn-primary" onClick={() => void onGenerate()}>
                Yes, make the video
              </button>
              <button type="button" className="btn btn-ghost" onClick={() => setConfirming(false)}>
                Cancel
              </button>
            </div>
          </div>
        ) : (
          <button
            type="button"
            className="btn btn-primary btn-lg"
            disabled={genDisabled}
            onClick={() => (lowMem ? setConfirming(true) : void onGenerate())}
          >
            {genLabel}
          </button>
        )}
      </section>

      <section className="create-side" aria-label="Preview and queue">
        <Preview job={current} gpuName={gpuName} thumb={current ? thumbFor(current) : ''} />
        <h2 className="h4">Queue</h2>
        {jobs.length === 0 ? (
          <div className="muted small">Nothing queued. Your videos will appear here while they are made.</div>
        ) : (
          <ul className="queue">
            {jobs.map((j) => (
              <li key={j.job_id} className={`queue-row${current?.job_id === j.job_id ? ' is-sel' : ''}`}>
                <Thumb src={thumbFor(j)} className="q-thumb" />
                <button type="button" className="q-main" onClick={() => setSelected(j.job_id)} aria-label={`Show ${shorten(j.prompt || 'video', 40)}`}>
                  <span className="q-title">{j.prompt || 'Video'}</span>
                  <span className="muted xs">
                    {modelName(j.model_id)} · {gpuName(j.gpu_index)} ·{' '}
                    {j.state === 'running'
                      ? `making now, ${j.percent}%`
                      : j.state === 'queued'
                        ? 'waiting'
                        : j.state === 'done'
                          ? 'done'
                          : (j.message ?? 'failed')}
                  </span>
                </button>
                {(j.state === 'running' || j.state === 'queued') && (
                  <button type="button" className="btn btn-ghost btn-sm" onClick={() => void cancelJob(j.job_id)}>
                    Stop
                  </button>
                )}
                {j.state === 'done' && j.video_path && (
                  <button type="button" className="btn btn-ghost btn-sm" onClick={() => void api.openPath(j.video_path!)}>
                    Open
                  </button>
                )}
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}

function Preview({ job, gpuName, thumb }: { job: JobItem | undefined; gpuName: (i: number) => string; thumb: string }) {
  if (!job) {
    return (
      <div className="preview">
        <div className="muted">Your video will show here while it is made.</div>
      </div>
    );
  }
  if (job.state === 'done' && job.video_path) {
    const src = api.fileUrl(job.video_path);
    return src ? (
      <div className="preview preview-video">
        <video key={src} src={src} poster={thumb || undefined} controls preload="metadata" aria-label="Finished video" />
      </div>
    ) : (
      <div className="preview">
        {thumb && <img className="preview-poster" src={thumb} alt="" />}
        <div className="preview-msg">Done. Saved to {job.video_path}</div>
      </div>
    );
  }
  if (job.state === 'error') {
    return (
      <div className="preview">
        <div className="preview-msg" role="alert">
          {job.message ?? 'This video could not be made.'}
        </div>
      </div>
    );
  }
  const waiting = job.state === 'queued' && job.total_steps === 0;
  return (
    <div className="preview" aria-live="polite">
      <div className="preview-pct">{waiting ? '...' : `${job.percent}%`}</div>
      <div className="preview-bar">
        <ProgressBar value={job.percent / 100} label="Video progress" />
      </div>
      <div className="small">
        {waiting
          ? `Waiting to start on ${gpuName(job.gpu_index)}`
          : `Step ${job.step} of ${job.total_steps} · ${gpuName(job.gpu_index)} · ${job.vram_used_gb.toFixed(1)} GB VRAM in use`}
      </div>
    </div>
  );
}
