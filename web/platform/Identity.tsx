import { useEffect } from 'react';
import { useApp, useAction, useResource } from './runtime/context';
import type { Bootstrap, Subscription } from './api/contracts';
import { Button, PageHeading } from '../src/components/Ui';
import { Failure, Resource } from '../src/components/Forms';
import { Help } from '../src/pages/Information';
import { Account, TelegramLink } from '../src/pages/Account';
import { SubscriptionDetails, Connection, Devices, KeyOperation } from '../src/pages/SubscriptionAccount';
import { text } from '../src/i18n/runtime';
import { appText as t } from '../src/i18n/app';

export function FreeAccount() {
  const { route } = useApp();
  switch (route) {
    case 'more':
    case 'account': return <Account/>;
    case 'telegram-link': return <TelegramLink/>;
    case 'help': return <Help/>;
    case 'operation': return <KeyOperation/>;
    case 'subscription': return <SubscriptionDetails/>;
    case 'connect': return <Connection/>;
    case 'devices': return <Devices/>;
    default: return <FreeHome/>;
  }
}
function FreeHome() {
  const { api, route, navigate, environment, refresh } = useApp();
  const state = useResource<{items: Subscription[]}>('/subscriptions');
  const config = useResource<Bootstrap>('/bootstrap');
  const action = useAction();
  useEffect(() => {
    const resume = () => { if (!document.hidden) refresh(); };
    document.addEventListener('visibilitychange', resume);
    return () => document.removeEventListener('visibilitychange', resume);
  }, [refresh]);
  const donation = config.data?.donation;
  return <div className="stack"><PageHeading title="FREE WTPN"/>
    <Resource state={state}>{data => <section className="panel form-panel">
      <h2>{data.items[0]?.name || t.subscription}</h2>
      {data.items[0] ? <Button onClick={() => navigate('subscription/'+data.items[0].id)}>{text('free.mine')}</Button>
        : <Button disabled={action.busy || !config.data?.features.free_subscription} onClick={() => action.run(async () => {
          const key = await api.request<Subscription>('/subscriptions/free','POST',{});
          refresh(); navigate('subscription/'+key.id);
        })}>{config.data && !config.data.features.free_subscription ? text('free.paused') : text('free.get')}</Button>}
      <Failure error={action.error}/>
    </section>}</Resource>
    {route !== 'subscriptions' && <section className="panel form-panel">
      <Button tone="secondary" onClick={() => navigate('account')}>{t.account}</Button>
      <Button tone="secondary" onClick={() => navigate('help')}>{t.help}</Button>
      {donation?.enabled && <Button tone="quiet" onClick={() => environment.openLink(donation.url)}>{donation.title}</Button>}
    </section>}</div>;
}
