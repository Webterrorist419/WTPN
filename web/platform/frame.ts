import { text as _tr, bindInstallationLanguage } from "./i18n/runtime";
import { customization } from './config';
import { loadApplication } from './loader';
import { receiveRuntime } from './runtime/channel';

const element = document.getElementById('application')!;
let generation = 0, dispose: (() => void) | undefined;
let loading: AbortController | undefined;
const fail = () => {
  element.replaceChildren();
  const message = document.createElement('p'); message.textContent = _tr("frame.1");
  element.append(message);
};
window.addEventListener('message', async event => {
  if (window.parent === window || event.source !== window.parent || event.origin !== new URL(document.baseURI).origin) return;
  const message = event.data;
  if (message?.type !== 'yadreno.application.connect' || event.ports.length !== 1 || !message.state) return;
  const current = ++generation; loading?.abort(); dispose?.(); dispose = undefined;
  const controller = loading = new AbortController();
  const receiver = receiveRuntime(event.ports[0], message.state);
  dispose = () => receiver.close();
  try {
    const runtime = receiver.runtime;
    bindInstallationLanguage(runtime.getSnapshot().settings.language ?? customization.language ?? 'ru');
    const stop = await loadApplication(element, customization, runtime, controller.signal);
    if (current !== generation) { stop(); receiver.close(); return; }
    dispose = () => { stop(); receiver.close(); };
  } catch {
    if (current === generation) event.ports[0]?.postMessage({ type: 'failed' });
    receiver.close();
    if (current === generation) fail();
  }
});
window.parent.postMessage({ type: 'yadreno.application.ready' }, '*');
window.addEventListener('pagehide', () => { generation++; loading?.abort(); dispose?.(); });
