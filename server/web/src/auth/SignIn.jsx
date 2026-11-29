import { useState } from 'react';
import { isAccount, isAccountLogin, isAdminLogin, isUsername } from '../api/contracts.js';
import { useAction } from '../api/hooks.js';
import { ACCOUNT, ADMIN_AUTH, request } from '../api/request.js';
import { Failure } from '../components/Failure.jsx';

const labels = { account: '账号登录', register: '注册账号', admin: '管理员登录' };

export default function SignIn({ onLogin, expired }) {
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
