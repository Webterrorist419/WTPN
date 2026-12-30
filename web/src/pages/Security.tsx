import { useEffect, useRef, useState } from 'react';
import { ApiError } from '../api/client';
import type { Profile, Session } from '../api/contracts';
import { Failure, Field, Form, Resource } from '../components/Forms';
import { Button, PageHeading } from '../components/Ui';
import { appText as t } from '../i18n/app';
import { text } from '../i18n/runtime';
import { useAction, useApp, useBack, useResource } from '../runtime/context';

type Recovery = { recovery_code: string };

export function downloadKey(key: string) {
  const blob = new Blob([JSON.stringify({ wtpn: 1, origin: location.origin, key })], { type: 'application/octet-stream' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = 'WTPN-' + location.hostname + '-' + Date.now() + '.wtpn';
  document.body.append(a);
  try { a.click(); } finally { a.remove(); window.setTimeout(() => URL.revokeObjectURL(a.href), 60000); }
}

export function KeyReceipt({ code, recovered, done }: { code: string; recovered?: boolean; done: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const { theme, preset, settings, navigate } = useApp();
  useEffect(() => { dialog.current?.showModal(); }, []);
  return <dialog ref={dialog} onCancel={done} data-theme={theme} data-preset={preset} lang={settings.language}
    className="key-receipt" aria-labelledby="key-title">
    <section className="panel form-panel">
      <h2 id="key-title">{text('app.recoveryCode')}</h2>
      <p>{text('app.recoverySave')}</p>
      <Button onClick={() => downloadKey(code)}>{text('app.saveFile')}</Button>
      {recovered && <Button tone="secondary" onClick={() => { done(); navigate('credentials'); }}>{t.newPassword}</Button>}
      <Button tone="quiet" onClick={done}>{t.continue}</Button>
    </section>
  </dialog>;
}

async function fileKey(file: File): Promise<string> {
  const invalid = new ApiError('invalid_key_file');
  if (file.size > 1024 || !file.size) throw invalid;
  const data = await file.text().then(JSON.parse).catch(() => null);
  if (data?.wtpn !== 1 || data.origin !== location.origin || typeof data.key !== 'string'
      || !/^[a-zA-Z0-9_-]{43}$/.test(data.key)) throw invalid;
  return data.key;
}

export function Authentication() {
  const { api, authenticated, launch, route, navigate } = useApp();
  const back = useBack(), action = useAction();
  const changing = route === 'credentials', registering = route === 'register';
  const state = useResource<Profile>(changing ? '/me' : null);
  const [login, setLogin] = useState<string>();
  const [password, setPassword] = useState('');
  const [current, setCurrent] = useState('');
  const picker = useRef<HTMLInputElement>(null);
  const needCurrent = changing && !state.data?.credentials.recovered;
  const newPassword = registering || changing;
  const title = changing ? t.credentials : registering ? t.register : route === 'reset' ? t.reset : t.login;
  const username = login ?? state.data?.credentials.login ?? '';

  function restore(file: File) {
    void action.run(async () => {
      const key = await fileKey(file);
      try { authenticated(await api.request<Session>('/auth/recover', 'POST', { key })); }
      catch (error) {
        if (error instanceof ApiError && error.code === 'authentication_failed') throw new ApiError('invalid_key_file');
        throw error;
      }
    });
  }
  function submit() {
    void action.run(async () => {
      const path = changing ? '/account/credentials' : registering ? '/auth/register' : '/auth/login';
      const identity = await api.request<Session>(path, 'POST', {
        login: username.trim(), password, current_password: needCurrent ? current : undefined,
        referral_code: registering ? launch.ref : undefined,
      });
      authenticated(identity);
    });
  }
  return <div className="login-page">
    <PageHeading title={title} back={route === 'login' ? undefined : back}/>
    <section className="panel form-panel">
      {route === 'reset' ? <>
        <p>{text('app.recoveryOptions')}</p>
        <input hidden ref={picker} type="file" accept=".wtpn" aria-label={text('app.openFile')} onChange={event => {
          const file = event.target.files?.[0];
          event.target.value = '';
          if (file && !action.busy) restore(file);
        }}/>
        <Button disabled={action.busy} onClick={() => picker.current?.click()}>{action.busy ? t.loading : text('app.openFile')}</Button>
      </> : <>
        <Failure error={state.error} retry={state.retry}/>
        <Form onSubmit={submit} busy={action.busy || state.loading} submitDisabled={changing && !state.data} submit={changing ? t.save : title}>
          <Field label={text('app.loginName')}>
            <input autoComplete="username" required autoCapitalize="none" spellCheck={false} minLength={3} maxLength={32}
              pattern="[a-zA-Z0-9_\-]{3,32}" title={text('app.login_invalid')} dir="ltr"
              value={username} onChange={event => setLogin(event.target.value)} />
          </Field>
          {newPassword && <small className="muted">{text('app.login_invalid')}</small>}
          {needCurrent && <Field label={t.currentPassword}>
            <input type="password" autoComplete="current-password" required maxLength={128}
              value={current} onChange={event => setCurrent(event.target.value)} />
          </Field>}
          <Field label={changing ? t.newPassword : t.password}>
            <input type="password" autoComplete={newPassword ? 'new-password' : 'current-password'} required
              minLength={newPassword ? 12 : undefined} maxLength={128} value={password} onChange={event => setPassword(event.target.value)} />
          </Field>
          {newPassword && <small className="muted">{text('app.password_invalid')}</small>}
        </Form>
      </>}
      <Failure error={action.error} />
      {route === 'login' ? <>
        <Button tone="secondary" onClick={() => navigate('register')}>{t.register}</Button>
        <Button tone="quiet" onClick={() => navigate('reset')}>{t.reset}</Button>
      </> : !changing && <Button tone="quiet" onClick={() => navigate('login')}>{t.login}</Button>}
    </section>
  </div>;
}

export function RecoverySettings() {
  const { api } = useApp();
  const back = useBack(), action = useAction(), state = useResource<Profile>('/me');
  const [password, setPassword] = useState(''), [code, setCode] = useState('');
  function replace() {
    void action.run(async () => {
      const result = await api.request<Recovery>('/account/recovery/code', 'POST', { password });
      setPassword(''); setCode(result.recovery_code); downloadKey(result.recovery_code);
    });
  }
  return <div className="login-page">
    <PageHeading title={text('app.recoverySettings')} back={back} />
    <Resource state={state}>{value => <section className="panel form-panel">
      <p>{text('app.recoverySave')}</p>
      <Form onSubmit={replace} busy={action.busy} submit={text('app.replaceFile')}>
        {!value.credentials.recovered && <Field label={t.currentPassword}>
          <input type="password" autoComplete="current-password" required maxLength={128} value={password} onChange={event => setPassword(event.target.value)}/>
        </Field>}
      </Form>
      <Failure error={action.error}/>
    </section>}</Resource>
    {code && <KeyReceipt code={code} done={() => setCode('')}/>}
  </div>;
}
