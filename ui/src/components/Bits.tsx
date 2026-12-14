import type { Fit } from '../types';
import { fitLabel } from '../format';
import { IconCheck } from './Icons';

export function FitBadge({ fit }: { fit: Fit }) {
  return (
    <span className={`badge badge-${fit}`}>
      {fit === 'well' && <IconCheck size={13} />}
      {fitLabel[fit]}
    </span>
  );
}

export function ProgressBar({ value, label }: { value: number; label: string }) {
  const pct = Math.max(0, Math.min(100, Math.round(value * 100)));
  return (
    <div className="bar" role="progressbar" aria-label={label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={pct}>
      <div className="bar-fill" style={{ width: `${pct}%` }} />
    </div>
  );
}

export function Thumb({ src, className = '' }: { src: string; className?: string }) {
  return src ? (
    <img className={`thumb ${className}`} src={src} alt="" loading="lazy" />
  ) : (
    <div className={`thumb thumb-empty ${className}`} aria-hidden="true" />
  );
}
