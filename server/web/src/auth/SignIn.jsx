import { useState } from 'react';
import { isAccount, isAccountLogin, isAdminLogin, isPassword, isUsername } from '../api/contracts.js';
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
    <section className="login-card" aria-labelledby="login-title">
      <div className="login-heading">
        <span className="brand-mark" aria-hidden="true"><span /></span>
        <h1 id="login-title">Handy Desk Server</h1>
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
        <label>账号邮箱<input autoComplete="username" autoCapitalize="none" inputMode="email" maxLength={65} disabled={busy} name="username" required
          value={username} onChange={event => setUsername(event.target.value)} /></label>
        <small>邮箱仅允许小写字母、数字、@ 和点号。密码需 12–1024 个可打印 ASCII 字符，不能含空白。</small>
        <label>密码<input type="password" autoComplete={mode === 'register' ? 'new-password' : 'current-password'}
          maxLength={1025} disabled={busy} required name="password" value={password}
          onChange={event => setPassword(event.target.value)} /></label>
        <button className="primary" type="submit" disabled={busy || !valid}>{busy ? '正在提交…' : labels[mode]}</button>
      </form>
    </section>
  </main>;
}
