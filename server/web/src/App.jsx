import { useCallback, useEffect, useState } from 'react';
import AccountWorkspace from './account/AccountWorkspace.jsx';
import AdminWorkspace from './admin/AdminWorkspace.jsx';
import { isAdminLogin } from './api/contracts.js';
import { ADMIN_AUTH, request } from './api/request.js';
import SignIn from './auth/SignIn.jsx';
import { Failure } from './components/Failure.jsx';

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
  if (session) {
    const Workspace = session.mode === 'admin' ? AdminWorkspace : AccountWorkspace;
    return <Workspace session={session} onLogout={onLogout} onExpired={onExpired} />;
  }
  return <>
    {initialError && <div className="workspace"><Failure error={initialError} /></div>}
    <SignIn expired={expired} onLogin={value => {
      setInitialError(null);
      setExpired(false);
      setSession(value);
    }} />
  </>;
}
