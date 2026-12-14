import { useEffect, useRef, useState } from 'react';
import { api } from '../api';
import { Thumb } from '../components/Bits';
import { IconClose, IconFolder, IconPlay } from '../components/Icons';
import { dirname, fmtDate } from '../format';
import { navigate } from '../router';
import { useApp } from '../store';
import type { GalleryItem } from '../types';

export function Gallery() {
  const { state, refreshGallery } = useApp();
  const [open, setOpen] = useState<GalleryItem | null>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    void refreshGallery();
  }, [refreshGallery]);

  useEffect(() => {
    const d = dialogRef.current;
    if (!d) return;
    if (open && !d.open) d.showModal();
    if (!open && d.open) d.close();
  }, [open]);

  const modelName = (id: string) => state.catalog.find((m) => m.id === id)?.name ?? id;
  const items = [...state.gallery].sort((a, b) => String(b.created).localeCompare(String(a.created)));
  const src = open ? api.fileUrl(open.path) : '';

  return (
    <>
      <div className="page-head">
        <div>
          <h1 className="h1">Gallery</h1>
          <p className="lead">Every video you have made, newest first.</p>
        </div>
        {state.settings && (
          <button type="button" className="btn btn-ghost" onClick={() => void api.openPath(state.settings!.output_dir)}>
            <IconFolder />
            Open output folder
          </button>
        )}
      </div>

      {items.length === 0 ? (
        <div className="empty">
          <p>No videos yet.</p>
          <button type="button" className="btn btn-primary" onClick={() => navigate('create')}>
            Make your first video
          </button>
        </div>
      ) : (
        <ul className="gallery-grid" aria-label="Videos">
          {items.map((g) => (
            <li key={g.path} className="card gal-card">
              <button type="button" className="gal-thumb" onClick={() => setOpen(g)} aria-label={`Play video: ${g.prompt}`}>
                <Thumb src={api.fileUrl(g.thumb_path)} />
                <span className="gal-play">
                  <IconPlay />
                </span>
              </button>
              <div className="gal-info">
                <div className="gal-prompt">{g.prompt || 'Untitled video'}</div>
                <div className="muted xs">
                  {modelName(g.model_id)} · {fmtDate(g.created)}
                </div>
                <button type="button" className="btn btn-ghost btn-sm" onClick={() => void api.openPath(dirname(g.path))}>
                  Open folder
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}

      <dialog ref={dialogRef} className="player" onClose={() => setOpen(null)} aria-label="Video player">
        {open && (
          <div className="player-inner">
            <div className="player-head">
              <div className="player-title">{open.prompt || 'Video'}</div>
              <button type="button" className="btn btn-ghost btn-icon" aria-label="Close player" onClick={() => setOpen(null)}>
                <IconClose />
              </button>
            </div>
            {src ? (
              <video key={src} src={src} controls autoPlay aria-label="Video player" />
            ) : (
              <div className="player-fallback">
                <Thumb src={api.fileUrl(open.thumb_path)} />
                <div className="muted small">Video playback needs the Framely app. File: {open.path}</div>
              </div>
            )}
            <div className="row">
              <button type="button" className="btn btn-ghost" onClick={() => void api.openPath(dirname(open.path))}>
                <IconFolder />
                Open folder
              </button>
            </div>
          </div>
        )}
      </dialog>
    </>
  );
}
