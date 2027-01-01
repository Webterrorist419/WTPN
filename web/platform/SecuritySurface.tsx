import { Account } from '../src/pages/Account';
import { FreeAccount } from './Identity';
import { Authentication, RecoverySettings } from '../src/pages/Security';
import { Shell } from '../src/components/Shell';
import { bindInstallationLanguage, direction } from '../src/i18n/runtime';
import { appText } from '../src/i18n/app';
import { AppContext, useApp } from './runtime/context';
import '../src/styles.css';
import '../src/app.css';

export default function SecuritySurface() {
  const app = useApp();
  const route = app.session ? app.route : ['register', 'reset'].includes(app.route) ? app.route : 'login';
  const language = app.settings.language ?? 'en';
  bindInstallationLanguage(language);
  const Page = !app.session || route === 'credentials' ? Authentication
    : route === 'recovery' ? RecoverySettings : app.bootstrap.edition === 'free' ? FreeAccount : Account;
  return <AppContext.Provider value={{ ...app, route }}>
    <div lang={language} dir={direction(language)}>
      <Shell route={route} activeRoute={app.section} navigate={app.navigate} preset={app.preset} theme={app.theme}
        title={app.settings.title || 'WTPN'} logo={app.settings.logo}
        accountLabel={appText.account} help={() => app.navigate('help')}
        toggleTheme={() => app.setTheme(app.theme === 'dark' ? 'light' : 'dark')}>
        <Page key={route + '/' + app.param + '/' + (app.session?.account_id ?? 'guest')} />
      </Shell>
    </div>
  </AppContext.Provider>;
}
