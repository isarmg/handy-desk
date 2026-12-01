import { useState } from 'react';
import { useAction } from '../api/hooks.js';
import { ACCOUNT, ADMIN_AUTH, request } from '../api/request.js';
import { Failure } from './Failure.jsx';

export function HeaderIcon({ path }) {
  return <svg width="1em" height="1em" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden="true">
    <path d={path} />
  </svg>;
}

export function RefreshButton({ onClick }) {
  return <button type="button" className="header-icon" aria-label="刷新" title="刷新" onClick={onClick}>
    <HeaderIcon path="M20 11a8 8 0 1 0-2 6M20 4v7h-7" />
  </button>;
}

export function ThemeButton() {
  const [theme, setTheme] = useState(() => document.documentElement.dataset.theme);
  const dark = theme ? theme === 'dark' : matchMedia('(prefers-color-scheme: dark)').matches;
  const label = dark ? '切换到浅色模式' : '切换到深色模式';
  return <button type="button" className="header-icon" aria-label={label} title={label} onClick={() => {
    const next = dark ? 'light' : 'dark';
    document.documentElement.dataset.theme = next;
    setTheme(next);
  }}>
    <HeaderIcon path={dark
      ? 'M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.4 1.4m11.2 11.2L19 19M5 19l1.4-1.4M17.6 6.4 19 5'
      : 'M20.8 13A9 9 0 0 1 11 3.2 9 9 0 1 0 20.8 13Z'} />
  </button>;
}

export default function WorkspaceLayout({ session, onLogout, onExpired, navigation, actions, accountSettings, children }) {
  const { run, busy, error } = useAction(onExpired);
  const api = session.mode === 'admin' ? ADMIN_AUTH : ACCOUNT;
  return <>
    <header className="topbar">
      <div className="topbar-content">
        <div className="topbar-navigation"><span className="brand">Handy Desk Server</span>{navigation}</div>
        <div className="actions topbar-actions">
          {actions}
          <ThemeButton />
          <button type="button" className="header-icon" aria-label="退出登录" title="退出登录" disabled={busy} onClick={() => void run(async () => {
            await request(`${api}/logout`, { session, method: 'POST' });
            onLogout();
          })}><HeaderIcon path="M10 5H5v14h5m-1-7h11m-4-4 4 4-4 4" /></button>
          {accountSettings}
        </div>
      </div>
    </header>
    <main className="workspace"><Failure error={error} />{children}</main>
  </>;
}
