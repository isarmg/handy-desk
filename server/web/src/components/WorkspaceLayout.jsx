import { useState } from 'react';
import { useAction } from '../api/hooks.js';
import { ADMIN_AUTH, request } from '../api/request.js';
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

export default function WorkspaceLayout({ session, onLogout, onExpired, accountPage, actions, children }) {
  const { run, busy, error } = useAction(onExpired);
  return <>
    <header className="topbar">
      <div className="topbar-content">
        <div className="topbar-navigation">
          <span className="brand">Handy Desk Server</span>
          <nav className="workspace-nav" aria-label="管理员导航">
            <a href="#users" className="tab" aria-current={accountPage ? undefined : 'page'}>用户</a>
          </nav>
        </div>
        <div className="actions topbar-actions">
          {actions}
          <ThemeButton />
          <button type="button" className="header-icon" aria-label="退出登录" title="退出登录" disabled={busy} onClick={() => void run(async () => {
            await request(`${ADMIN_AUTH}/logout`, { session, method: 'POST' });
            onLogout();
          })}><HeaderIcon path="M10 5H5v14h5m-1-7h11m-4-4 4 4-4 4" /></button>
          <a href="#account" className="header-icon" aria-label="账号设置" title="账号设置" aria-current={accountPage ? 'page' : undefined}>
            <HeaderIcon path="M15.5 8a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0M4.5 21v-2a7.5 7.5 0 0 1 15 0v2" />
          </a>
        </div>
      </div>
    </header>
    <main className="workspace"><Failure error={error} />{children}</main>
  </>;
}
