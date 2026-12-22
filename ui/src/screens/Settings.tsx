import { useEffect, useState } from 'react';
import { api } from '../api';
import { shortGpu } from '../format';
import { navigate } from '../router';
import { useApp } from '../store';
import pkg from '../../package.json';

export function Settings() {
  const { state, saveSettings, activeGpus, installEngine } = useApp();
  const { settings, hardware, engine } = state;
  const [models, setModels] = useState('');
  const [output, setOutput] = useState('');
  const [gpus, setGpus] = useState<number[]>([]);
  const [msg, setMsg] = useState('');
  const [bad, setBad] = useState(false);
  const modelsDisk = hardware?.disks.find((d) => d.mount[0]?.toUpperCase() === models.trim()[0]?.toUpperCase());
  const supported = (hardware?.gpus ?? []).filter((g) => g.supported);
  const ticked = supported.filter((g) => settings?.gpu_indices.includes(g.index));
  // What is ticked: the saved choice, or every supported card. (The cards in use can be fewer.)
  const saved = (ticked.length ? ticked : supported).map((g) => g.index);
  const mixedMakers = new Set(supported.map((g) => g.backend)).size > 1;

  useEffect(() => {
    if (!settings) return;
    setModels(settings.models_dir);
    setOutput(settings.output_dir);
    setGpus(saved);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [settings]);

  const pick = async (cur: string, set: (v: string) => void) => {
    const p = await api.pickFolder(cur);
    if (p) set(p);
  };

  const toggleGpu = (i: number) =>
    setGpus((cur) => (cur.includes(i) ? (cur.length > 1 ? cur.filter((x) => x !== i) : cur) : [...cur, i].sort()));

  const dirty =
    !!settings &&
    (models !== settings.models_dir ||
      output !== settings.output_dir ||
      gpus.join(',') !== saved.join(','));

  const save = async () => {
    if (!settings) return;
    setMsg('');
    try {
      await saveSettings({ models_dir: models.trim(), output_dir: output.trim(), gpu_indices: gpus });
      setBad(false);
      setMsg('Saved.');
    } catch (e) {
      setBad(true);
      setMsg(`Could not save: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1 className="h1">Settings</h1>
        </div>
      </div>

      <section className="card stack" aria-label="Folders">
        <h2 className="h4">Folders</h2>
        <div className="field">
          <label htmlFor="s-models" className="label">
            Models folder
          </label>
          <div className="row">
            <input id="s-models" className="input grow" value={models} spellCheck={false} onChange={(e) => setModels(e.target.value)} />
            <button type="button" className="btn btn-ghost" onClick={() => void pick(models, setModels)}>
              Change
            </button>
          </div>
          <div className="muted xs">Existing models are not moved. Move the files yourself, or download them again.</div>
          {modelsDisk && (
            <div className="muted xs">
              {modelsDisk.ssd
                ? 'This folder is on an SSD. Models bigger than your RAM can run in low-memory mode (slow).'
                : 'This folder is on a hard disk (or the type is unknown). An SSD runs models faster and lets models bigger than your RAM run in low-memory mode.'}
            </div>
          )}
        </div>
        <div className="field">
          <label htmlFor="s-out" className="label">
            Output folder
          </label>
          <div className="row">
            <input id="s-out" className="input grow" value={output} spellCheck={false} onChange={(e) => setOutput(e.target.value)} />
            <button type="button" className="btn btn-ghost" onClick={() => void pick(output, setOutput)}>
              Change
            </button>
          </div>
        </div>
      </section>

      <section className="card stack" aria-label="Graphics cards">
        <h2 className="h4">Graphics cards to use</h2>
        {(hardware?.gpus ?? []).length === 0 && <div className="muted small">No graphics card found.</div>}
        {mixedMakers && (
          <div className="muted small">
            Only one maker's cards can be used at a time. Now used: {activeGpus.map((g) => shortGpu(g.name)).join(', ')}. To use
            another maker's card, untick these, save, and run the engine setup again.
          </div>
        )}
        {(hardware?.gpus ?? []).map((g) => (
          <label key={g.index} className={`check${g.supported ? '' : ' is-off'}`}>
            <input
              type="checkbox"
              disabled={!g.supported}
              checked={g.supported && gpus.includes(g.index)}
              onChange={() => toggleGpu(g.index)}
            />
            <span>
              {shortGpu(g.name)} · {g.vram_gb} GB
              {!g.supported && <span className="muted"> · not supported{g.note ? `: ${g.note}` : ''}</span>}
            </span>
          </label>
        ))}
      </section>

      <div className="row">
        <button type="button" className="btn btn-primary" disabled={!dirty} onClick={() => void save()}>
          Save settings
        </button>
        {msg && (
          <span className={bad ? 'note-err' : 'muted small'} role={bad ? 'alert' : 'status'}>
            {msg}
          </span>
        )}
      </div>

      <section className="card stack" aria-label="Engine">
        <h2 className="h4">Video engine</h2>
        <div className="muted small">
          {engine?.installed ? `Installed (${engine.backend || 'unknown'} backend).` : 'Not installed.'} Run setup again if
          something is broken. Finished steps are skipped.
        </div>
        <div className="row">
          <button type="button" className="btn btn-ghost" onClick={() => {
              void installEngine();
              navigate('setup');
            }}
          >
            Re-run engine setup
          </button>
        </div>
      </section>

      <section className="card stack" aria-label="About">
        <h2 className="h4">About</h2>
        <dl className="about">
          <dt>Framely</dt>
          <dd>Version {pkg.version}</dd>
          <dt>System</dt>
          <dd>{hardware?.os ?? 'Unknown'}</dd>
          <dt>Memory</dt>
          <dd>{hardware ? `${hardware.ram_gb} GB` : 'Unknown'}</dd>
        </dl>
        <div className="muted small">Framely runs open video models on your own graphics card. Nothing is sent to a server.</div>
      </section>
    </>
  );
}
