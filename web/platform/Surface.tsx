import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useApp } from './runtime/context';
import { RuntimeStore, type RuntimeState } from './runtime/contract';
import { dispatch } from './runtime/dispatch';
import { loadApplication } from './loader';
import { customization } from './config';
import { Failure, Loading } from './components/Forms';

const SecuritySurface = lazy(() => import('./SecuritySurface'));
const securityRoutes = new Set(['login', 'register', 'claim-login', 'reset', 'request-email', 'verify-email',
  'reset-email', 'reset-telegram', 'credentials', 'recovery', 'account']);

export function Surface() {
  const value = useApp();
  const current = useRef(value); current.current = value;
  const [failure, setFailure] = useState<unknown>(), [attempt, retry] = useState(0);
  const element = useRef<HTMLDivElement>(null);
  const state: RuntimeState = { session: value.session && { account_id: value.session.account_id, telegram_id: value.session.telegram_id, source: value.session.source, expires_at: value.session.expires_at },
    bootstrap: value.bootstrap, settings: value.settings, route: value.route, param: value.param, revision: value.revision,
    preset: value.preset, theme: value.theme, preview: false, section: value.section, launch: value.launch, status: value.status,
    storage: value.storage.get('__snapshot__', {}), environment: { kind: value.environment.kind, initialTheme: value.environment.initialTheme },
    insets: Object.fromEntries(Array.from(document.documentElement.style).filter(key => key.startsWith('--tg-')).map(key => [key, document.documentElement.style.getPropertyValue(key)])) };
  const runtime = useRef<RuntimeStore>(null);
  if (!runtime.current) runtime.current = new RuntimeStore(state, (method, args) => method === 'reload' ? Promise.resolve(retry(count => count + 1)) : dispatch(current.current, method, args), value.environment.native);
  useLayoutEffect(() => { runtime.current!.update(state); });
  // Old signed custom publications retain their own pages. Login and recovery
  // must use the current platform, including when that publication predates logins.
  const security = value.bootstrap.edition === "free" || value.route === "unsubscribe" || !value.session || securityRoutes.has(value.route);
  useEffect(() => {
    let active = true, cleanup: (() => void) | undefined;
    const controller = new AbortController();
    setFailure(undefined);
    if (security) return;
    void loadApplication(element.current!, customization, runtime.current!, controller.signal).then(stop => { if (active) cleanup = stop; else stop(); }, error => { if (active) setFailure(error); });
    return () => { active = false; controller.abort(); cleanup?.(); };
  }, [attempt, security]);
  return <div data-preset={value.preset} data-theme={value.theme}>
    <div className="system-application">
      <div className="system-ui"><Failure error={failure} retry={() => retry(count => count + 1)} /></div>
      {security ? <Suspense fallback={<div className="system-ui"><Loading /></div>}><SecuritySurface /></Suspense>
        : <div ref={element} />}
    </div>
  </div>;
}
