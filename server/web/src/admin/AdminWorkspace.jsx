import { useEffect, useState } from 'react';
import { credentialRules, isPassword, isUser, isUserList, isUsername } from '../api/contracts.js';
import { useAction, useResource } from '../api/hooks.js';
import { ADMIN_USERS, request } from '../api/request.js';
import { Failure } from '../components/Failure.jsx';
import WorkspaceLayout, { HeaderIcon, RefreshButton } from '../components/WorkspaceLayout.jsx';

function route() {
  return window.location.hash === '#account' ? 'account' : 'users';
}

function CreateUser({ session, onExpired, onCreated, onCancel }) {
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const { run, busy, error } = useAction(onExpired);
  const valid = isUsername(username) && isPassword(password);

  return <section className="card stack" aria-labelledby="new-user">
    <h2 id="new-user">新建用户</h2>
    <Failure error={error} />
    <form className="stack narrow" onSubmit={event => {
      event.preventDefault();
      if (!valid) return;
      void run(async () => {
        const user = await request(ADMIN_USERS, {
          session, method: 'POST', body: { username, password }, valid: isUser,
        });
        onCreated(user);
      });
    }}>
      <label>账号邮箱<input name="username" autoComplete="off" autoCapitalize="none" inputMode="email"
        maxLength={65} required disabled={busy} aria-describedby="new-user-rules"
        value={username} onChange={event => setUsername(event.target.value)} /></label>
      <label>密码<input name="password" type="password" autoComplete="new-password"
        maxLength={1025} required disabled={busy} aria-describedby="new-user-rules"
        value={password} onChange={event => setPassword(event.target.value)} /></label>
      <small id="new-user-rules">{credentialRules}</small>
      <div className="actions">
        <button className="primary" type="submit" disabled={busy || !valid}>创建用户</button>
        <button type="button" disabled={busy} onClick={onCancel}>取消</button>
      </div>
    </form>
  </section>;
}

function UserList({ users, session, onExpired, onRemoved }) {
  const [candidate, setCandidate] = useState(null);
  const { run, busy, error } = useAction(onExpired);

  return <section className="card stack" aria-label="用户列表">
    <Failure error={error} />
    {users.length ? <div className="table-scroll"><table aria-label="用户">
      <thead><tr><th scope="col">账号邮箱</th><th scope="col">操作</th></tr></thead>
      <tbody>{users.map(user => <tr key={user.account_id}>
        <th scope="row">{user.username}</th>
        <td>{candidate === user.account_id ? <div className="actions">
          <small id="delete-user-effect">删除会撤销此用户的会话与设备绑定。</small>
          <button type="button" disabled={busy} onClick={() => setCandidate(null)}>取消</button>
          <button type="button" className="danger" aria-label={`确认删除 ${user.username}`} aria-describedby="delete-user-effect" disabled={busy}
            onClick={() => void run(async () => {
              await request(`${ADMIN_USERS}/${encodeURIComponent(user.account_id)}`, { session, method: 'DELETE' });
              setCandidate(null);
              onRemoved(user.account_id);
            })}>确认删除</button>
        </div> : <button type="button" className="danger" aria-label={`删除 ${user.username}`}
          disabled={busy} onClick={() => setCandidate(user.account_id)}>删除</button>}</td>
      </tr>)}</tbody>
    </table></div> : <p className="muted" role="status">暂无用户。</p>}
  </section>;
}

function AdminAccount({ session, onExpired }) {
  const [name, setName] = useState(session.username);
  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmation, setConfirmation] = useState('');
  const { run, busy, error } = useAction(onExpired);
  const valid = isUsername(name) && isPassword(currentPassword)
    && (!newPassword || (isPassword(newPassword) && confirmation === newPassword));
  return <section className="card stack" aria-labelledby="account-settings">
    <h2 id="account-settings">修改管理员账号</h2>
    <Failure error={error} />
    <form className="stack narrow" onSubmit={event => {
      event.preventDefault();
      if (!valid) return;
      void run(async () => {
        await request('/api/v1/platform/administrators/self', {
          session, method: 'POST', body: {
            username: name, current_password: currentPassword, ...(newPassword ? { new_password: newPassword } : {}),
          },
        });
        onExpired();
      });
    }}>
      <label>管理员邮箱<input autoComplete="username" autoCapitalize="none" inputMode="email" required maxLength={65} disabled={busy} value={name} onChange={event => setName(event.target.value)} /></label>
      <label>当前密码<input type="password" autoComplete="current-password" required maxLength={1025} disabled={busy} value={currentPassword} onChange={event => setCurrentPassword(event.target.value)} /></label>
      <label>新密码（可选）<input type="password" autoComplete="new-password" maxLength={1025} disabled={busy} value={newPassword} onChange={event => setNewPassword(event.target.value)} /></label>
      {newPassword && <label>确认新密码<input type="password" autoComplete="new-password" required maxLength={1025} disabled={busy} value={confirmation} onChange={event => setConfirmation(event.target.value)} /></label>}
      {newPassword && confirmation && confirmation !== newPassword && <small>两次输入的新密码不一致。</small>}
      <div><button className="primary" disabled={busy || !valid}>保存账号设置</button></div>
    </form>
  </section>;
}

export default function AdminWorkspace({ session, onLogout, onExpired }) {
  const [page, setPage] = useState(route);
  const [creating, setCreating] = useState(false);
  const accountPage = page === 'account';
  const { data, error, loading, refresh } = useResource(accountPage ? null : ADMIN_USERS, session, isUserList, onExpired);

  useEffect(() => {
    const onChange = () => {
      setPage(route());
      setCreating(false);
    };
    window.addEventListener('hashchange', onChange);
    return () => window.removeEventListener('hashchange', onChange);
  }, []);

  return <WorkspaceLayout session={session} onLogout={onLogout} onExpired={onExpired}
    navigation={<nav className="tabs workspace-nav" aria-label="管理员导航">
      <a href="#users" className="tab" aria-current={accountPage ? undefined : 'page'}>用户</a>
    </nav>}
    actions={!accountPage && <>
      <button type="button" className="header-icon" aria-label="新建用户" title="新建用户" onClick={() => setCreating(true)}>
        <HeaderIcon path="M12 5v14M5 12h14" />
      </button>
      <RefreshButton onClick={() => refresh()} />
    </>}
    accountSettings={<a href="#account" className="header-icon" aria-label="账号设置" title="账号设置" aria-current={accountPage ? 'page' : undefined}>
      <HeaderIcon path="M15.5 8a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0M4.5 21v-2a7.5 7.5 0 0 1 15 0v2" />
    </a>}>
    <div className="page-heading"><h1>{accountPage ? '账号设置' : '用户管理'}</h1></div>
    {accountPage ? <AdminAccount session={session} onExpired={onExpired} /> : <>
      <Failure error={error} />
      {creating && <CreateUser session={session} onExpired={onExpired} onCancel={() => setCreating(false)}
        onCreated={user => {
          refresh(users => users?.some(item => item.account_id === user.account_id) ? users : [...(users ?? []), user]);
          setCreating(false);
        }} />}
      {data !== null ? <UserList users={data} session={session} onExpired={onExpired}
        onRemoved={id => refresh(users => users.filter(user => user.account_id !== id))} /> :
        loading && <p className="muted" role="status">正在读取用户…</p>}
    </>}
  </WorkspaceLayout>;
}
