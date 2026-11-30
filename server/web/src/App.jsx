import { useCallback, useEffect, useState } from 'react';
import AccountWorkspace from './account/AccountWorkspace.jsx';
import AdminWorkspace from './admin/AdminWorkspace.jsx';
import { isAdminLogin } from './api/contracts.js';
import { useAction } from './api/hooks.js';
import { ACCOUNT, ADMIN_AUTH, request } from './api/request.js';
import SignIn from './auth/SignIn.jsx';
import { Failure } from './components/Failure.jsx';

function Dashboard({ session, onLogout, onExpired }) {
  const { run, busy, error } = useAction(onExpired);
  const admin = session.mode === 'admin';
  return <>
    <header className="topbar">
      <div className="topbar-content">
        <div className="brand"><span className="brand-mark" aria-hidden="true"><span /></span><span>Handy Desk Server</span></div>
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
