import { useEffect, useState } from 'react';
import { credentialRules, isPassword, isUser, isUserList, isUsername, passwordRules } from '../api/contracts.js';
import { useAction, useResource } from '../api/hooks.js';
import { ADMIN_USERS, request } from '../api/request.js';
import { Failure } from '../components/Failure.jsx';
import WorkspaceLayout, { HeaderIcon, RefreshButton } from '../components/WorkspaceLayout.jsx';

const passwordMismatch = '两次输入的新密码不一致。';
const userPath = id => `${ADMIN_USERS}/${encodeURIComponent(id)}`;

function isAccountPage() {
  return window.location.hash === '#account';
}

function UserEditor({ user, session, onExpired, onSaved, onCancel }) {
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [confirmation, setConfirmation] = useState('');
  const { run, busy, error } = useAction(onExpired);
  const valid = isPassword(password) && (user ? password === confirmation : isUsername(username));

  return <section className="card stack" aria-labelledby="user-editor">
    <h2 id="user-editor">{user ? '重置密码' : '新建用户'}</h2>
    {user && <p>{user.username}</p>}
    <Failure error={error} />
    <form className="stack narrow" onSubmit={event => {
      event.preventDefault();
      if (!valid) return;
      void run(async () => {
        const created = user
          ? await request(`${userPath(user.account_id)}/password`, { session, method: 'PUT', body: { password } })
          : await request(ADMIN_USERS, { session, method: 'POST', body: { username, password }, valid: isUser });
        onSaved(created);
      });
    }}>
      {!user && <label>账号邮箱<input name="username" autoComplete="off" autoCapitalize="none" inputMode="email"
        maxLength={65} required disabled={busy} aria-describedby="user-editor-rules"
        value={username} onChange={event => setUsername(event.target.value)} /></label>}
      <label>{user ? '新密码' : '密码'}<input name="password" type="password" autoComplete="new-password"
        maxLength={1025} required disabled={busy} aria-describedby={user ? 'user-editor-rules reset-password-effect' : 'user-editor-rules'}
        value={password} onChange={event => setPassword(event.target.value)} /></label>
      {user && <label>确认新密码<input type="password" autoComplete="new-password" maxLength={1025} required disabled={busy}
        value={confirmation} onChange={event => setConfirmation(event.target.value)} /></label>}
      {user && confirmation && confirmation !== password && <small>{passwordMismatch}</small>}
      <small id="user-editor-rules">{user ? passwordRules : credentialRules}</small>
      {user && <small id="reset-password-effect">重置密码后，已有设备绑定和权限可用。</small>}
      <div className="actions">
        <button className="primary" type="submit" disabled={busy || !valid}>{user ? '重置密码' : '创建用户'}</button>
        <button type="button" disabled={busy} onClick={onCancel}>取消</button>
      </div>
    </form>
  </section>;
}

function UserList({ users, session, onExpired, editing, onResetPassword, onRemoved }) {
  const [candidate, setCandidate] = useState(null);
  const { run, busy, error } = useAction(onExpired);
  const disabled = busy || editing;

  return <section className="card stack" aria-label="用户列表">
    <Failure error={error} />
    {users.length ? <div className="table-scroll"><table aria-label="用户">
      <thead><tr><th scope="col">账号邮箱</th><th scope="col">操作</th></tr></thead>
      <tbody>{users.map(user => <tr key={user.account_id}>
        <th scope="row">{user.username}</th>
        <td>{candidate === user.account_id ? <div className="actions">
          <small id="delete-user-effect">删除会撤销此用户的会话与设备绑定。</small>
          <button type="button" disabled={disabled} onClick={() => setCandidate(null)}>取消</button>
          <button type="button" className="danger" aria-label={`确认删除 ${user.username}`} aria-describedby="delete-user-effect" disabled={disabled}
            onClick={() => void run(async () => {
              await request(userPath(user.account_id), { session, method: 'DELETE' });
              setCandidate(null);
              onRemoved(user.account_id);
            })}>确认删除</button>
        </div> : <div className="actions">
          <button type="button" aria-label={`重置密码 ${user.username}`} disabled={disabled} onClick={() => onResetPassword(user)}>重置密码</button>
          <button type="button" className="danger" aria-label={`删除 ${user.username}`}
            disabled={disabled} onClick={() => setCandidate(user.account_id)}>删除</button>
        </div>}</td>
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
      {newPassword && confirmation && confirmation !== newPassword && <small>{passwordMismatch}</small>}
      <div><button className="primary" disabled={busy || !valid}>保存账号设置</button></div>
    </form>
  </section>;
}

export default function AdminWorkspace({ session, onLogout, onExpired }) {
  const [accountPage, setAccountPage] = useState(isAccountPage);
  const [editor, setEditor] = useState(null);
  const [passwordReset, setPasswordReset] = useState(false);
  const { data, error, loading, refresh } = useResource(accountPage ? null : ADMIN_USERS, session, isUserList, onExpired);

  useEffect(() => {
    const onChange = () => {
      setAccountPage(isAccountPage());
      setEditor(null);
      setPasswordReset(false);
    };
    window.addEventListener('hashchange', onChange);
    return () => window.removeEventListener('hashchange', onChange);
  }, []);

  function openEditor(user) {
    setPasswordReset(false);
    setEditor({ user });
  }

  return <WorkspaceLayout session={session} onLogout={onLogout} onExpired={onExpired} accountPage={accountPage}
    actions={!accountPage && <>
      <button type="button" className="header-icon" aria-label="新建用户" title="新建用户" disabled={editor !== null} onClick={() => openEditor(null)}>
        <HeaderIcon path="M12 5v14M5 12h14" />
      </button>
      <RefreshButton onClick={() => refresh()} />
    </>}>
    <div className="page-heading"><h1>{accountPage ? '账号设置' : '用户管理'}</h1></div>
    {accountPage ? <AdminAccount session={session} onExpired={onExpired} /> : <>
      <Failure error={error} />
      {passwordReset && <p className="muted" role="status">密码已重置。</p>}
      {editor && <UserEditor user={editor.user} session={session} onExpired={onExpired} onCancel={() => setEditor(null)}
        onSaved={user => {
          if (user) refresh(users => users?.some(item => item.account_id === user.account_id) ? users : [...(users ?? []), user]);
          else setPasswordReset(true);
          setEditor(current => current === editor ? null : current);
        }} />}
      {data !== null ? <UserList users={data} session={session} onExpired={onExpired} editing={editor !== null} onResetPassword={openEditor}
        onRemoved={id => refresh(users => users.filter(user => user.account_id !== id))} /> :
        loading && <p className="muted" role="status">正在读取用户…</p>}
    </>}
  </WorkspaceLayout>;
}
