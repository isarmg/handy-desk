import { useState } from 'react';
import { credentialRules, isAccount, isAccountLogin, isAdminLogin, isPassword, isUsername } from '../api/contracts.js';
import { useAction } from '../api/hooks.js';
import { ACCOUNT, ADMIN_AUTH, request } from '../api/request.js';
import { Failure } from '../components/Failure.jsx';
import { HeaderIcon, ThemeButton } from '../components/WorkspaceLayout.jsx';

const labels = { account: '账号登录', register: '注册账号', admin: '管理员登录' };

export default function SignIn({ onLogin, expired }) {
  const [mode, setMode] = useState('account');
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [registered, setRegistered] = useState(false);
  const { run, busy, error, clearError } = useAction();
  const valid = isUsername(username) && isPassword(password);
  const admin = mode === 'admin';

  function submit(event) {
    event.preventDefault();
    if (!valid) return;
    void run(async () => {
      setRegistered(false);
      const body = { username, password };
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
    <div className="login-actions"><ThemeButton /></div>
    <section className="login-card" aria-labelledby="login-title">
      <h1 className="visually-hidden" id="login-title">Handy Desk Server</h1>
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
        <label className="login-field"><HeaderIcon path="M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0m6-2a3 3 0 1 0 6 0 3 3 0 0 0-6 0m-3 8a6 6 0 0 1 12 0" />
          <span className="visually-hidden">账号邮箱</span>
          <input autoComplete="username" autoCapitalize="none" inputMode="email" maxLength={65} disabled={busy}
            name="username" required placeholder="账号邮箱" aria-describedby="credential-rules"
            value={username} onChange={event => setUsername(event.target.value)} />
        </label>
        <label className="login-field"><HeaderIcon path="M7 10V7a5 5 0 0 1 10 0v3M5 10h14v11H5z" />
          <span className="visually-hidden">密码</span>
          <input type="password" autoComplete={mode === 'register' ? 'new-password' : 'current-password'}
            maxLength={1025} disabled={busy} required name="password" placeholder="密码" aria-describedby="credential-rules"
            value={password} onChange={event => setPassword(event.target.value)} />
        </label>
        <small id="credential-rules">{credentialRules}</small>
        <button className="primary" type="submit" disabled={busy || !valid}><HeaderIcon path="M12 4h7v16h-7M4 12h11m-4-4 4 4-4 4" />
          {busy ? '正在提交…' : labels[mode]}</button>
      </form>
    </section>
  </main>;
}
