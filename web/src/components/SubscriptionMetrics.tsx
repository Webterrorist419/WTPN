import { ArrowRight } from 'lucide-react';
import type { SubscriptionView } from '../model';
import { useResource } from '../runtime/context';
import { getLanguage, text } from '../i18n/runtime';
import { appText as t } from '../i18n/app';
import { ru } from '../i18n/ru';

function DeviceUsage({ subscription }: { subscription: SubscriptionView }) {
  const { data, error } = useResource<{ devices: unknown[]; expired?: boolean }>(`/subscriptions/${encodeURIComponent(subscription.id)}/devices`);
  const count = !error && !data?.expired && Array.isArray(data?.devices) ? data.devices.length : null;
  const limit = subscription.devices;
  if (count == null && limit == null) return <strong>{t.unknown}</strong>;
  return <strong>{count == null ? '—' : count.toLocaleString(getLanguage())} / {limit ?? '—'}</strong>;
}

export function SubscriptionMetrics({ subscription, onDevices }: { subscription: SubscriptionView; onDevices?: () => void }) {
  const devices = <><span className="muted">{onDevices ? ru.devices : text('metrics.deviceLimit')}</span>
    {onDevices ? <DeviceUsage subscription={subscription} /> : <strong>{subscription.devices ?? t.unknown}</strong>}
    {onDevices && <span className="metric-link">{ru.manage}<ArrowRight size={18} aria-hidden="true" /></span>}</>;
  return <section className="panel usage-metrics" aria-label={ru.usage}>
    <div className="traffic-metric"><span className="muted">{ru.traffic}</span><strong>{subscription.traffic ?? t.unknown}</strong>
      {subscription.trafficPercent != null && <progress aria-label={ru.traffic} max={100} value={subscription.trafficPercent} />}</div>
    {onDevices ? <button type="button" className="device-metric" onClick={onDevices}>{devices}</button> : <div className="device-metric">{devices}</div>}
  </section>;
}
