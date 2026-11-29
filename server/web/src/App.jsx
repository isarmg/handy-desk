import { useCallback, useEffect, useState } from 'react';
import { ACCOUNT, ADMIN_AUTH, isAccount, isAccountLogin, isAdminLogin, isUsername, request } from './api.js';
import { Failure, useAction } from './controls.jsx';
import AccountWorkspace from './AccountWorkspace.jsx';
import AdminWorkspace from './AdminWorkspace.jsx';

const labels = { account: '账号登录', register: '注册账号', admin: '管理员登录' };

function SignIn({ onLogin, expired }) {
  const [mode, setMode] = useState('account');
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [registered, setRegistered] = useState(false);
  const { run, busy, error, clearError } = useAction();
  const accountName = username.trim().toLowerCase();
  const admin = mode === 'admin';

  function submit(event) {
    event.preventDefault();
    void run(async () => {
      setRegistered(false);
      const body = { username: admin ? username.trim() : accountName, password };
      if (mode === 'register') {
        await request(`${ACCOUNT}/register`, { method: 'POST', body, valid: isAccount });
        setMode('account');
        setPassword('');
        setRegistered(true);
        return;
      }
      const session = await request(`${admin ? ADMIN_AUTH : ACCOUNT}/login`, {
        method: 'POST', body, valid: admin ? isAdminLogin : isAccountLogin,
      });
      setPassword('');
      onLogin({ ...session, mode });
    });
  }

  return <main className="login-layout">
    <section className="login-card" aria-labelledby="login-title">
      <div className="login-heading">
        <span className="brand-mark" aria-hidden="true"><span /></span>
        <h1 id="login-title">远程设备管理</h1>
      </div>
      <div className="tabs" aria-label="登录方式">
        {Object.entries(labels).map(([key, label]) => <button key={key} type="button" className="tab" aria-pressed={mode === key}
          disabled={busy} onClick={() => {
            setMode(key);
            setRegistered(false);
            clearError();
            setPassword('');
          }}>{label}</button>)}
      </div>
      {expired && !error && !registered && <p role="status" className="muted">登录已过期，请重新登录。</p>}
      {registered && <p role="status" className="notice">账号已创建，可以登录。</p>}
      <Failure error={error} />
      <form onSubmit={submit} className="stack">
        <label>账号<input autoComplete="username" maxLength={64} disabled={busy} name="username" required
          value={username} onChange={event => setUsername(event.target.value)} /></label>
        {mode === 'register' && <small>账号需 3–64 个字符，以字母或数字开头和结尾。密码需至少 12 字节。</small>}
        <label>密码<input type="password" autoComplete={mode === 'register' ? 'new-password' : 'current-password'}
          maxLength={1024} disabled={busy} required name="password" value={password}
          onChange={event => setPassword(event.target.value)} /></label>
        <button className="primary" type="submit" disabled={busy || !admin && !isUsername(accountName)}>{busy ? '正在提交…' : labels[mode]}</button>
      </form>
    </section>
  </main>;
}

function Dashboard({ session, onLogout, onExpired }) {
  const { run, busy, error } = useAction(onExpired);
  const admin = session.mode === 'admin';
  return <>
    <header className="topbar">
      <div className="topbar-content">
        <div className="brand"><span className="brand-mark" aria-hidden="true"><span /></span><span>远程设备管理</span></div>
        <div className="actions"><span className="username">{session.username}</span>
          <button type="button" disabled={busy} onClick={() => void run(async () => {
            await request(`${admin ? ADMIN_AUTH : ACCOUNT}/logout`, { session, method: 'POST' });
            onLogout();
          })}>退出登录</button>
        </div>
      </div>
    </header>
    <main className="workspace">
      <Failure error={error} />
      {admin ? <AdminWorkspace session={session} onExpired={onExpired} /> : <AccountWorkspace session={session} onExpired={onExpired} />}
    </main>
  </>;
}

export default function App() {
  const [session, setSession] = useState(undefined);
  const [expired, setExpired] = useState(false);
  const [initialError, setInitialError] = useState(null);
  useEffect(() => {
    const controller = new AbortController();
    request(`${ADMIN_AUTH}/session`, { valid: isAdminLogin, signal: controller.signal })
      .then(value => setSession({ ...value, mode: 'admin' }))
      .catch(error => {
        if (controller.signal.aborted) return;
        if (error.status !== 401) setInitialError(error);
        setSession(null);
      });
    return () => controller.abort();
  }, []);

  const onLogout = useCallback(() => {
    window.location.hash = '';
    setSession(null);
  }, []);
  const onExpired = useCallback(() => {
    setExpired(true);
    onLogout();
  }, [onLogout]);

  if (session === undefined) return <main className="workspace"><p role="status">正在读取登录状态…</p></main>;
  if (session) return <Dashboard session={session} onLogout={onLogout} onExpired={onExpired} />;
  return <>
    {initialError && <div className="workspace"><Failure error={initialError} /></div>}
    <SignIn expired={expired} onLogin={value => {
      setInitialError(null);
      setExpired(false);
      setSession(value);
    }} />
  </>;
}
