import { useEffect, useState } from 'react';

export type Route = 'setup' | 'models' | 'create' | 'gallery' | 'downloads' | 'settings';
const routes: Route[] = ['setup', 'models', 'create', 'gallery', 'downloads', 'settings'];

function parse(): { route: Route | null; params: URLSearchParams } {
  const raw = window.location.hash.replace(/^#\/?/, '');
  const [name, query = ''] = raw.split('?');
  const route = routes.find((r) => r === name) ?? null;
  return { route, params: new URLSearchParams(query) };
}

export function navigate(route: Route, params?: Record<string, string>): void {
  const q = params ? '?' + new URLSearchParams(params).toString() : '';
  window.location.hash = `#/${route}${q}`;
}

export function useRoute(): { route: Route | null; params: URLSearchParams } {
  const [state, setState] = useState(parse);
  useEffect(() => {
    const on = () => setState(parse());
    window.addEventListener('hashchange', on);
    return () => window.removeEventListener('hashchange', on);
  }, []);
  return state;
}
