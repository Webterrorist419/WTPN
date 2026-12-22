import { EmailLogin, Profile, FreeAccount, Unsubscribe } from './Identity';
import { Authentication, RecoverySettings } from '../src/pages/Security';
import { Shell } from '../src/components/Shell';
import { bindInstallationLanguage, direction } from '../src/i18n/runtime';
import { appText } from '../src/i18n/app';
import { AppContext, useApp } from './runtime/context';
import '../src/styles.css';
import '../src/app.css';

const publicPages = ['unsubscribe', 'login', 'register', 'claim-login', 'reset', 'request-email', 'verify-email', 'reset-email'];

export default function SecuritySurface() {
  const app = useApp();
  const mini = app.environment.kind === 'telegram';
  const legacy = [...publicPages.slice(1), 'credentials', 'recovery', 'reset-telegram'];
  const route = mini && app.route !== 'unsubscribe' && (!app.session || legacy.includes(app.route))
    ? app.session ? 'account' : 'login'
    : !app.session && (!publicPages.includes(app.route) || (app.bootstrap.edition === 'free' && app.route === 'register')) ? 'login' : app.route;
  const language = app.settings.language ?? 'en';
  bindInstallationLanguage(language);
  const Page = route === 'unsubscribe' ? Unsubscribe
    : mini && !app.session ? EmailLogin
    : app.session && app.bootstrap.edition === 'free' && !['credentials','recovery','reset-telegram'].includes(route) ? FreeAccount
    : route === 'account' ? Profile : route === 'recovery' ? RecoverySettings : Authentication;
  return <AppContext.Provider value={{ ...app, route }}>
    <div lang={language} dir={direction(language)}>
      <Shell route={route} activeRoute={app.section} navigate={app.navigate} preset={app.preset} theme={app.theme}
        title={app.settings.title || 'WTPN'} accountLabel={appText.account} help={() => app.navigate('help')}
        toggleTheme={() => app.setTheme(app.theme === 'dark' ? 'light' : 'dark')}>
        {!mini && !app.session && ['login','register','reset'].includes(route) && <EmailLogin/>}
        <Page key={route + '/' + app.param + '/' + (app.session?.account_id ?? 'guest')} />
      </Shell>
    </div>
  </AppContext.Provider>;
}
