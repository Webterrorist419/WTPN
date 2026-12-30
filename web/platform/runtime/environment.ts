import { ApiError } from '../api/client';

export type ConnectionState = 'unavailable' | 'disconnected' | 'permission' | 'denied' | 'connecting' | 'connected' | 'error';
export interface NativeBridge {
  version: 1; trustedOrigin: string; simulator?: boolean;
  state: () => ConnectionState; hasProfile: () => boolean;
  importSubscription: (url: string) => Promise<void>;
  connect: () => Promise<void>; disconnect: () => Promise<void>; cancel: () => Promise<void>;
  subscribe: (listener: () => void) => () => void;
}
declare global { interface Window { YadrenoNativeBridge?: NativeBridge; } }
export interface Environment {
  kind: 'browser' | 'native'; native?: NativeBridge; initialTheme?: 'light' | 'dark';
  copy: (value: string) => Promise<boolean>; share: (url: string) => Promise<boolean>;
  openLink: (url: string) => void; importSubscription: (client: string, url: string, importUrl?: string) => Promise<boolean>;
  payment: (url: string, presentation?: string) => Promise<void>;
  back: (visible: boolean, listener: () => void) => () => void;
  setChrome?: (canvas: string, surface: string) => void;
  observe?: (listener: (theme?: 'light' | 'dark') => void) => () => void;
}
const schemes: Record<string, (url: string) => string> = {
  happ: url => 'happ://add/' + url, incy: url => 'incy://import/' + url,
  v2raytun: url => 'v2raytun://import/' + url, hiddify: url => 'hiddify://import/' + url,
  v2rayng: url => 'v2rayng://install-config?url=' + encodeURIComponent(url),
  streisand: url => 'streisand://import/' + url, shadowrocket: url => 'sub://' + btoa(new URL(url).href),
  exclave: url => 'exclave://subscription?url=' + encodeURIComponent(url),
  v2box: url => 'v2box://install-sub?url=' + encodeURIComponent(url),
};

function externalUrl(value: string, schemes = ['https:']): URL {
  const url = new URL(value);
  if (!schemes.includes(url.protocol) || !url.hostname || url.username || url.password) throw new ApiError('invalid_request');
  return url;
}
export async function loadEnvironment(): Promise<Environment> {
  return createEnvironment();
}
export function createEnvironment(hostIntegration = true): Environment {
  const candidate = hostIntegration && window.top === window ? window.YadrenoNativeBridge : undefined;
  const native = candidate?.version === 1 && candidate.trustedOrigin === location.origin
    && (['state', 'hasProfile', 'importSubscription', 'connect', 'disconnect', 'cancel', 'subscribe'] as const).every(name => typeof candidate[name] === 'function') ? candidate : undefined;
  const copy = async (value: string) => { try { await navigator.clipboard.writeText(value); return true; } catch { return false; } };
  return {
    kind: native ? 'native' : 'browser', native, copy,
    share: async url => {
      externalUrl(url, ['http:', 'https:']);
      if (navigator.share) { try { await navigator.share({ url }); return true; } catch { return false; } }
      return copy(url);
    },
    openLink: value => {
      const url = externalUrl(value);
      window.open(url.href, '_blank', 'noopener,noreferrer');
    },
    importSubscription: async (client, url, importUrl) => {
      // Existing panels can expose HTTP subscription links. The interface must
      // preserve that core result when importing into an external/native client.
      externalUrl(url, ['http:', 'https:']);
      if (native) { await native.importSubscription(url); return true; }
      const scheme = schemes[client];
      if (!scheme) return false;
      if (importUrl) {
        const target = externalUrl(importUrl);
        if (target.origin !== location.origin || target.pathname !== '/open-client') throw new ApiError('invalid_request');
        const parameters = new URLSearchParams(target.hash.slice(1));
        parameters.set('client', client);
        target.hash = parameters.toString();
        window.open(target.href, '_blank', 'noopener,noreferrer');
        return false;
      }
      // Keep the released two-argument contract for saved source customizations
      // and older cores. Current stock UI supplies the signed HTTPS handoff.
      window.open(scheme(url), '_blank', 'noopener,noreferrer');
      // Dispatch only: the web platform cannot confirm an installed app or tunnel.
      return false;
    },
    payment: async value => {
      location.assign(externalUrl(value, ['http:', 'https:', 'tg:']).href);
    },
    back: () => () => {},
  };
}
