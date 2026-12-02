import { useState } from 'react';
import { credentialRules, isAdminSession, isPassword, isUsername } from '../api/contracts.js';
import { useAction } from '../api/hooks.js';
import { ADMIN_AUTH, request } from '../api/request.js';
import { Failure } from '../components/Failure.jsx';
import { HeaderIcon, ThemeButton } from '../components/WorkspaceLayout.jsx';

export default function SignIn({ onLogin, expired }) {
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const { run, busy, error } = useAction();
  const valid = isUsername(username) && isPassword(password);

  function submit(event) {
    event.preventDefault();
    if (!valid) return;
    void run(async () => {
      const session = await request(`${ADMIN_AUTH}/login`, {
        method: 'POST', body: { username, password }, valid: isAdminSession,
      });
      onLogin(session);
    });
  }

  return <main className="login-layout">
    <div className="login-actions"><ThemeButton /></div>
    <section className="login-card" aria-labelledby="login-title">
      <h1 className="visually-hidden" id="login-title">Handy Desk Server</h1>
      {expired && !error && <p role="status" className="muted">登录已过期，请重新登录。</p>}
      <Failure error={error} />
      <form onSubmit={submit} className="stack">
        <label className="login-field"><HeaderIcon path="M3 12a9 9 0 1 0 18 0 9 9 0 0 0-18 0m6-2a3 3 0 1 0 6 0 3 3 0 0 0-6 0m-3 8a6 6 0 0 1 12 0" />
          <span className="visually-hidden">管理员邮箱</span>
          <input autoComplete="username" autoCapitalize="none" inputMode="email" maxLength={65} disabled={busy}
            name="username" required placeholder="邮箱" aria-describedby="credential-rules"
            value={username} onChange={event => setUsername(event.target.value)} />
        </label>
        <label className="login-field"><HeaderIcon path="M7 10V7a5 5 0 0 1 10 0v3M5 10h14v11H5z" />
          <span className="visually-hidden">密码</span>
          <input type="password" autoComplete="current-password"
            maxLength={1025} disabled={busy} required name="password" placeholder="密码" aria-describedby="credential-rules"
            value={password} onChange={event => setPassword(event.target.value)} />
        </label>
        <small className="visually-hidden" id="credential-rules">{credentialRules}</small>
        <button className="primary" type="submit" disabled={busy || !valid}><HeaderIcon path="M12 4h7v16h-7M4 12h11m-4-4 4 4-4 4" />
          {busy ? '正在提交…' : '登录'}</button>
      </form>
    </section>
  </main>;
}
