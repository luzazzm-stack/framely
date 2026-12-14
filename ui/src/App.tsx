import { useEffect } from 'react';
import { Sidebar } from './components/Sidebar';
import { useRoute, type Route } from './router';
import { AppProvider, useApp } from './store';
import { Create } from './screens/Create';
import { Downloads } from './screens/Downloads';
import { Gallery } from './screens/Gallery';
import { Models } from './screens/Models';
import { Settings } from './screens/Settings';
import { Setup } from './screens/Setup';

function Shell() {
  const { state, refreshGallery } = useApp();
  const { route: asked, params } = useRoute();

  useEffect(() => {
    if (state.loaded) void refreshGallery();
  }, [state.loaded, refreshGallery]);

  if (!state.loaded) {
    return (
      <div className="boot" role="status">
        Loading Framely...
      </div>
    );
  }

  // App start: engine not installed -> Setup, else Models.
  const route: Route = asked ?? (state.engine?.installed ? 'models' : 'setup');

  if (route === 'setup') return <Setup />;

  return (
    <div className="shell">
      <Sidebar route={route} />
      <main className="main">
        {state.loadError && (
          <div className="alert" role="alert">
            Some data could not be loaded. {state.loadError}
          </div>
        )}
        {route === 'models' && <Models />}
        {route === 'create' && <Create preselect={params.get('model')} />}
        {route === 'gallery' && <Gallery />}
        {route === 'downloads' && <Downloads />}
        {route === 'settings' && <Settings />}
      </main>
    </div>
  );
}

export default function App() {
  return (
    <AppProvider>
      <Shell />
    </AppProvider>
  );
}
