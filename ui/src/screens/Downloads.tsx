import { useState } from 'react';
import { ProgressBar } from '../components/Bits';
import { fmtBytes, fmtDuration, fmtSpeed } from '../format';
import { navigate } from '../router';
import { useApp } from '../store';

export function Downloads() {
  const { state, cancelDownload, clearDownload, deleteModel } = useApp();
  const [confirm, setConfirm] = useState<string | null>(null);
  const [err, setErr] = useState('');
  const name = (id: string) => state.catalog.find((m) => m.id === id)?.name ?? id;

  const all = Object.values(state.downloads);
  const active = all.filter((d) => d.state === 'active');
  const finished = all.filter((d) => d.state !== 'active').sort((a, b) => (b.finished ?? 0) - (a.finished ?? 0));
  const installed = state.catalog.filter((m) => m.installed);

  const remove = async (id: string) => {
    setErr('');
    try {
      await deleteModel(id);
    } catch (e) {
      setErr(`Could not remove the model: ${e instanceof Error ? e.message : String(e)}`);
    }
    setConfirm(null);
  };

  // Remove, then ask once more.
  const removeButtons = (id: string, label: string) =>
    confirm === id ? (
      <div className="row">
        <button type="button" className="btn btn-danger" onClick={() => void remove(id)}>
          Remove for good
        </button>
        <button type="button" className="btn btn-ghost" onClick={() => setConfirm(null)}>
          Keep
        </button>
      </div>
    ) : (
      <button type="button" className="btn btn-ghost" onClick={() => setConfirm(id)} aria-label={`${label} ${name(id)}`}>
        {label}
      </button>
    );

  return (
    <>
      <div className="page-head">
        <div>
          <h1 className="h1">Downloads</h1>
          <p className="lead">Models being downloaded, and models already on this PC.</p>
        </div>
      </div>
      {err && (
        <div className="alert" role="alert">
          {err}
        </div>
      )}

      <section aria-label="Active downloads" className="stack">
        <h2 className="h4">Active</h2>
        {active.length === 0 ? (
          <div className="muted small">
            No downloads running.{' '}
            <button type="button" className="link-btn" onClick={() => navigate('models')}>
              Browse models
            </button>
          </div>
        ) : (
          <ul className="list">
            {active.map((d) => {
              const frac = d.total > 0 ? d.bytes / d.total : 0;
              return (
                <li key={d.model_id} className="card list-row">
                  <div className="grow">
                    <div className="list-title">{name(d.model_id)}</div>
                    <ProgressBar value={frac} label={`Downloading ${name(d.model_id)}`} />
                    <div className="muted xs">
                      {fmtBytes(d.bytes)} of {fmtBytes(d.total)} · {Math.round(frac * 100)}%
                      {d.speed_bps > 0 ? ` · ${fmtSpeed(d.speed_bps)}` : ''}
                      {d.eta_s > 0 ? ` · ${fmtDuration(d.eta_s)} left` : ''}
                    </div>
                  </div>
                  <button type="button" className="btn btn-ghost" onClick={() => void cancelDownload(d.model_id)}>
                    Cancel
                  </button>
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section aria-label="Finished downloads" className="stack">
        <h2 className="h4">Finished this session</h2>
        {finished.length === 0 ? (
          <div className="muted small">Nothing finished yet.</div>
        ) : (
          <ul className="list">
            {finished.map((d) => (
              <li key={d.model_id} className="card list-row">
                <div className="grow">
                  <div className="list-title">{name(d.model_id)}</div>
                  <div className={d.state === 'error' ? 'note-err' : 'muted xs'}>
                    {d.state === 'done' ? `Installed · ${fmtBytes(d.total)}` : (d.message ?? 'Download failed.')}
                  </div>
                </div>
                {d.state === 'error' && !installed.some((m) => m.id === d.model_id) && removeButtons(d.model_id, 'Remove files')}
                <button type="button" className="btn btn-ghost" onClick={() => clearDownload(d.model_id)}>
                  Dismiss
                </button>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section aria-label="Installed models" className="stack">
        <h2 className="h4">Installed models</h2>
        {installed.length === 0 ? (
          <div className="muted small">No models installed.</div>
        ) : (
          <ul className="list">
            {installed.map((m) => (
              <li key={m.id} className="card list-row">
                <div className="grow">
                  <div className="list-title">{m.name}</div>
                  <div className="muted xs">{m.download_gb} GB on disk</div>
                </div>
                {removeButtons(m.id, 'Remove')}
              </li>
            ))}
          </ul>
        )}
      </section>
    </>
  );
}
