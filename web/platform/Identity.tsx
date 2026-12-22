import { useState, useEffect } from 'react';
import { useApp, useAction, useResource } from './runtime/context';
import type { Bootstrap, Session, Subscription } from './api/contracts';
import { Button, PageHeading } from '../src/components/Ui';
import { Field, Failure, Resource } from '../src/components/Forms';
import { Help } from '../src/pages/Information';
import { Account, TelegramLink } from '../src/pages/Account';
import { SubscriptionDetails, Connection, Devices, KeyOperation } from '../src/pages/SubscriptionAccount';
import { appText as t } from '../src/i18n/app';

export function EmailLogin() {
  const { api, authenticated, bootstrap, environment, session, refresh, launch } = useApp();
  const [email, setEmail] = useState(''), [code, setCode] = useState('');
  const [pending, setPending] = useState(false), [wait, setWait] = useState(0);
  const action = useAction();
  useEffect(() => {
    if (!wait) return;
    const id = setTimeout(() => setWait(wait - 1), 1000);
    return () => clearTimeout(id);
  }, [wait]);
  if (!bootstrap.auth.email_login_available) return <p className="muted">Вход по почте пока не настроен.</p>;
  const send = () => action.run(async () => {
    await api.request('/auth/otp/request', 'POST', { email });
    setPending(true); setWait(60); setCode('');
  });
  const confirm = () => action.run(async () => {
    const result = await api.request<Session>('/auth/otp/verify', 'POST', { email, code, mini: environment.kind === 'telegram', referral_code: launch.ref });
    if (session) { setPending(false); setEmail(''); refresh(); }
    else authenticated(result);
  });
  return <section className="panel form-panel">
    <h2>{session ? 'Привязать или изменить почту' : environment.kind === 'telegram' ? 'Вход по почте' : 'Вход и регистрация по почте'}</h2>
    <form className="stack" onSubmit={e => { e.preventDefault(); void (pending ? confirm() : send()); }}>
      <Field label="Email"><input type="email" required autoComplete="email" value={email} onChange={e => { setEmail(e.target.value); setPending(false); }} /></Field>
      {pending && <><Field label="Код из письма · 10 минут"><input inputMode="numeric" pattern="[0-9]{6}" autoComplete="one-time-code" maxLength={6} required value={code} onChange={e => setCode(e.target.value)} /></Field>
        <Button type="button" tone="quiet" disabled={action.busy || wait > 0} onClick={send}>Отправить снова {wait || ''}</Button></>}
      <Button type="submit" disabled={action.busy}>{pending ? 'Подтвердить' : 'Получить код'}</Button>
    </form><Failure error={action.error} />
  </section>;
}

const preferences = { telegram: 'Telegram', mail: 'Электронная почта', subscription: 'События подписки', news: 'Хочу получать новости проекта', ads: 'Согласен получать рекламу' };
type Contact = Record<keyof typeof preferences, number> & {
  id: number; telegram_id: number | null; email: string | null; created_at: string; language: string;
  sessions: { current: number; source: string; created_at: number; authentication_method: string }[];
};
export function Profile() {
  const { api, refresh, logout, environment } = useApp();
  const state = useResource<Contact>('/account/contact'), action = useAction();
  function save(key: string, value: boolean | string) {
    void action.run(async () => { await api.request('/account/contact','POST',{ action: 'preferences', [key]: value }); refresh(); });
  }
  function detach(name: string) {
    if (window.confirm('Подтвердите действие. Все активные сеансы завершатся.')) void action.run(async () => {
      await api.request('/account/contact','POST',{ action: name }); await logout();
    });
  }
  return <div className="stack"><Account /><Resource state={state}>{p => <>
    <section className="panel form-panel"><h2>Мой профиль · №{p.id}</h2>
      <p>{p.email ? p.email + ' · подтверждено' : 'Почта не привязана'}</p>
      <p>Telegram · {p.telegram_id || '—'}<br/>Регистрация · {p.created_at}</p>
      <Field label="Язык уведомлений"><select value={p.language} disabled={action.busy} onChange={e => save('language',e.target.value)}>
        {['ru','en','ar','de','es','fa','fr','id','ja','pt','sk','tr','vi','zh-CN','zh-TW'].map(x => <option key={x}>{x}</option>)}</select></Field>
      {p.email && p.telegram_id && <>{environment.kind !== 'telegram' && <Button tone="quiet" onClick={() => detach('email')}>Отвязать почту</Button>}
        <Button tone="quiet" onClick={() => detach('telegram')}>Отвязать Telegram</Button></>}
    </section>
    <EmailLogin />
    <section className="panel form-panel"><h2>Уведомления</h2>
      {(Object.keys(preferences) as (keyof typeof preferences)[]).map(k => <label key={k} className="list-row">
        {preferences[k]} <input type="checkbox" checked={!!p[k]} disabled={action.busy} onChange={e => save(k,e.target.checked)} /></label>)}
      <small>Коды входа и сообщения безопасности приходят независимо от этих настроек.</small>
    </section>
    <section className="panel form-panel"><h2>Активные сеансы</h2>
      {p.sessions.map((v,i) => <p key={i}>{v.current ? '● ' : ''}{v.source} · {v.authentication_method} · {new Date(v.created_at*1000).toLocaleString()}</p>)}
      <Button tone="secondary" onClick={() => detach('all')}>Завершить все сеансы</Button>
    </section></>}</Resource><Failure error={action.error}/></div>;
}
export function Unsubscribe() {
  const { api, param } = useApp();
  const [done,setDone] = useState(false), action = useAction();
  const [topic,token] = param.split('/');
  return <section className="panel form-panel"><h2>{done ? 'Вы отписались' : 'Управление рассылкой'}</h2>
    {!done && <Button onClick={() => action.run(async () => { await api.request('/auth/unsubscribe','POST',{topic,token}); setDone(true); })}>Отписаться</Button>}
    <Failure error={action.error}/></section>;
}
export function FreeAccount() {
  const { route } = useApp();
  switch (route) {
    case 'more':
    case 'account': return <Profile/>;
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
      {data.items[0] ? <Button onClick={() => navigate('subscription/'+data.items[0].id)}>📱 Моя подписка</Button>
        : <Button disabled={action.busy || !config.data?.features.free_subscription} onClick={() => action.run(async () => {
          const key = await api.request<Subscription>('/subscriptions/free','POST',{});
          refresh(); navigate('subscription/'+key.id);
        })}>{config.data && !config.data.features.free_subscription ? 'Выдача приостановлена' : '🔑 Получить подписку'}</Button>}
      <Failure error={action.error}/>
    </section>}</Resource>
    {route !== 'subscriptions' && <section className="panel form-panel">
      <Button tone="secondary" onClick={() => navigate('account')}>{t.account}</Button>
      <Button tone="secondary" onClick={() => navigate('help')}>{t.help}</Button>
      {donation?.enabled && <Button tone="quiet" onClick={() => environment.openLink(donation.url)}>{donation.title}</Button>}
    </section>}</div>;
}
