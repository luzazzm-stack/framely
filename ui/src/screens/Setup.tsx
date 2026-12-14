import { useEffect, useState } from 'react';
import { api } from '../api';
import { Logo } from '../components/Logo';
import { IconCheck } from '../components/Icons';
import { ProgressBar } from '../components/Bits';
import { useApp } from '../store';
import { navigate } from '../router';
import type { EngineStep } from '../types';

const stateLabel = (s: EngineStep): string => {
  switch (s.state) {
    case 'done':
      return 'Done';
    case 'running':
      return `${Math.round(s.progress * 100)}%`;
    case 'error':
      return 'Failed';
    default:
      return 'Waiting';
  }
};

export function Setup() {
  const { state, installEngine, saveSettings } = useApp();
  const { engine, engineBusy, engineError, settings } = state;
  const steps = engine?.steps ?? [];
  const installed = !!engine?.installed;

  const [folder, setFolder] = useState('');
  const [folderMsg, setFolderMsg] = useState('');
  useEffect(() => {
    if (settings) setFolder(settings.models_dir);
  }, [settings]);

  const commitFolder = async (value: string) => {
    if (!settings || !value.trim() || value === settings.models_dir) return;
    try {
      await saveSettings({ ...settings, models_dir: value.trim() });
      setFolderMsg('');
    } catch (e) {
      setFolderMsg(`Could not save the folder: ${e instanceof Error ? e.message : String(e)}`);
    }
  };

  const change = async () => {
    const picked = await api.pickFolder(folder);
    if (picked) {
      setFolder(picked);
      await commitFolder(picked);
    }
  };

  const doneCount = steps.filter((s) => s.state === 'done').length;
  const running = steps.find((s) => s.state === 'running');
  const overall = steps.length ? (doneCount + (running ? running.progress : 0)) / steps.length : 0;
  const hasError = !!engineError || steps.some((s) => s.state === 'error');

  const status = installed
    ? 'The engine is installed and tested.'
    : engineBusy
      ? `Step ${Math.min(steps.length, doneCount + 1)} of ${steps.length || 5}. Keep Framely open.`
      : 'Setup has not started yet.';

  return (
    <div className="setup-page">
      <div className="setup-col">
        <div className="setup-brand">
          <Logo size={40} />
          <span className="setup-brand-name">Framely</span>
        </div>
        <div>
          <h1 className="h1">{installed ? 'Your PC is ready' : 'Setting up your PC'}</h1>
          <p className="lead">
            This happens once. Framely downloads everything it needs into its own folder. Nothing else on your PC is
            changed, and you don&apos;t need to install anything yourself.
          </p>
        </div>

        {steps.length > 0 && (
          <ol className="steps" aria-label="Setup steps">
            {steps.map((s, i) => (
              <li key={s.id} className="step" data-state={s.state}>
                <span className={`step-dot dot-${s.state}`} aria-hidden="true">
                  {s.state === 'done' ? <IconCheck /> : s.state === 'error' ? '!' : i + 1}
                </span>
                <div className="step-body">
                  <div className="step-head">
                    <span className="step-title">{s.title}</span>
                    <span className="step-state">{stateLabel(s)}</span>
                  </div>
                  <div className="step-detail">{s.detail}</div>
                  {s.state === 'running' && <ProgressBar value={s.progress} label={s.title} />}
                </div>
              </li>
            ))}
          </ol>
        )}

        {hasError && (
          <div className="alert" role="alert">
            {engineError ?? 'A step failed. Check your internet connection, then try again. Finished steps are kept.'}
          </div>
        )}

        <div className="card stack">
          <label htmlFor="folder" className="label-strong">
            Where should models be saved?
          </label>
          <div className="row">
            <input
              id="folder"
              className="input grow"
              value={folder}
              spellCheck={false}
              onChange={(e) => setFolder(e.target.value)}
              onBlur={() => void commitFolder(folder)}
            />
            <button type="button" className="btn btn-ghost" onClick={() => void change()}>
              Change
            </button>
          </div>
          {folderMsg && (
            <div className="note-err" role="alert">
              {folderMsg}
            </div>
          )}
          <div className="muted small">Picked the drive with the most free space. Each model needs 5 to 80 GB.</div>
        </div>

        <div className="setup-foot">
          <div className="setup-status">
            <span className="muted small">{status}</span>
            {steps.length > 0 && !installed && <ProgressBar value={overall} label="Overall setup progress" />}
          </div>
          <div className="row">
            {installed ? (
              <button type="button" className="btn btn-primary" onClick={() => navigate('models')}>
                Pick a model
              </button>
            ) : engineBusy ? (
              <button type="button" className="btn btn-primary" onClick={() => navigate('models')}>
                Pick a model while this finishes
              </button>
            ) : (
              <button type="button" className="btn btn-primary" onClick={() => void installEngine()}>
                {hasError ? 'Try again' : 'Start setup'}
              </button>
            )}
          </div>
        </div>
        {installed && (
          <div className="row">
            <button type="button" className="btn btn-ghost" onClick={() => void installEngine()}>
              Run setup again
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
