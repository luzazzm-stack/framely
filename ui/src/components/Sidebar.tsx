import type { ReactNode } from 'react';
import { Logo } from './Logo';
import { IconCreate, IconDownloads, IconGallery, IconModels, IconSettings } from './Icons';
import { navigate, type Route } from '../router';
import { useApp } from '../store';

const items: { route: Route; label: string; icon: ReactNode }[] = [
  { route: 'models', label: 'Models', icon: <IconModels /> },
  { route: 'create', label: 'Create', icon: <IconCreate /> },
  { route: 'gallery', label: 'Gallery', icon: <IconGallery /> },
  { route: 'downloads', label: 'Downloads', icon: <IconDownloads /> },
  { route: 'settings', label: 'Settings', icon: <IconSettings /> },
];

export function Sidebar({ route }: { route: Route }) {
  const { state } = useApp();
  const active = Object.values(state.downloads).filter((d) => d.state === 'active').length;
  const engine = state.engine;
  return (
    <nav className="sidebar" aria-label="Main">
      <div className="brand">
        <Logo size={30} />
        <span className="brand-name">Framely</span>
      </div>
      {items.map((it) => (
        <a
          key={it.route}
          href={`#/${it.route}`}
          className={`nav-item${route === it.route ? ' is-active' : ''}`}
          aria-current={route === it.route ? 'page' : undefined}
        >
          {it.icon}
          {it.label}
          {it.route === 'downloads' && active > 0 && (
            <span className="nav-count" aria-label={`${active} active downloads`}>
              {active}
            </span>
          )}
        </a>
      ))}
      <div className="engine-card">
        <div className="engine-card-title">
          {engine?.installed ? 'Engine ready' : state.engineBusy ? 'Engine installing' : 'Engine not installed'}
        </div>
        {engine?.installed ? (
          <>
            Backend: {engine.backend || 'unknown'}
            <br />
            Models folder: {state.settings?.models_dir ?? 'not set'}
          </>
        ) : (
          <button type="button" className="link-btn" onClick={() => navigate('setup')}>
            Open setup
          </button>
        )}
      </div>
    </nav>
  );
}
