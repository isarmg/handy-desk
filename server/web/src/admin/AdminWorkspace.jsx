import { useEffect, useState } from 'react';
import { isDeviceList, isEnrollment, isPassword, isUsername } from '../api/contracts.js';
import { useAction, useResource } from '../api/hooks.js';
import { ADMIN_DEVICES, request } from '../api/request.js';
import { DeviceStatus, dateFromMicros, deviceBackend, deviceRole } from '../components/DeviceFields.jsx';
import { Failure } from '../components/Failure.jsx';
import DeviceDetails from './DeviceDetails.jsx';

function route() {
  const [page, id] = window.location.hash.slice(1).split('/');
  return { page: ['account', 'details'].includes(page) ? page : 'instances', id };
}

function CreateDevice({ session, onExpired, onCreated, onCancel }) {
  const [name, setName] = useState('');
  const [role, setRole] = useState('controlled');
  const [backend, setBackend] = useState('rustdesk');
  const { run, busy, error } = useAction(onExpired);
  return <section className="card stack" aria-labelledby="new-instance">
    <h2 id="new-instance">新建实例</h2>
    <Failure error={error} />
    <form className="stack" onSubmit={event => {
      event.preventDefault();
      void run(async () => onCreated(await request(ADMIN_DEVICES, {
        session, method: 'POST', valid: isEnrollment, body: { name: name.trim(), role, backend },
      })));
    }}>
      <div className="fields">
        <label>实例名称<input required maxLength={32} disabled={busy} value={name} onChange={event => setName(event.target.value)} /></label>
        <label>新实例角色<select value={role} disabled={busy} onChange={event => setRole(event.target.value)}>
          <option value="controlled">被控端</option><option value="controller">控制端</option>
        </select></label>
        <label>实例类型<select value={backend} disabled={busy} onChange={event => setBackend(event.target.value)}>
          <option value="rustdesk">RustDesk</option><option value="one_kvm">One-KVM</option>
        </select></label>
      </div>
      <div className="actions"><button className="primary" disabled={busy || !name.trim()}>创建实例并生成密码</button>
        <button type="button" disabled={busy} onClick={onCancel}>取消</button></div>
    </form>
  </section>;
}

const integrationLabels = {
  awaiting_integration: '等待引擎接入', ready: '已接入', unavailable: '不可用',
};

function DeviceTable({ devices, session, onExpired, onRemoved }) {
  const [search, setSearch] = useState('');
  const [role, setRole] = useState('all');
  const [candidate, setCandidate] = useState(null);
  const { run, busy, error } = useAction(onExpired);
  const query = search.trim().toLowerCase();
  const matches = !query && role === 'all' ? devices
    : devices.filter(device => (role === 'all' || device.role === role)
      && (!query || [device.name, device.id, device.capabilities?.os].some(text => text?.toLowerCase().includes(query))));
  return <section className="card stack" aria-label="实例列表">
    <div className="fields table-filters">
      <label>搜索实例<input type="search" placeholder="名称、实例 ID 或平台" value={search} onChange={event => setSearch(event.target.value)} /></label>
      <label>筛选角色<select value={role} onChange={event => setRole(event.target.value)}>
        <option value="all">全部角色</option><option value="controller">控制端</option><option value="controlled">被控端</option>
      </select></label>
      <p className="muted result-count" role="status">{matches.length} / {devices.length}</p>
    </div>
    <Failure error={error} />
    {matches.length ? <div className="table-scroll"><table aria-label="远程控制实例">
      <thead><tr><th>名称</th><th>角色</th><th>类型</th><th>管理连接</th><th>引擎状态</th><th>平台</th><th>最近连接</th><th>操作</th></tr></thead>
      <tbody>{matches.map(device => <tr key={device.id}>
        <th scope="row"><a href={`#details/${device.id}`}>{device.name}</a></th><td>{deviceRole(device)}</td>
        <td>{deviceBackend(device)}</td><td><DeviceStatus device={device} /></td>
        <td>{integrationLabels[device.diagnostics?.integration_state] || '—'}</td>
        <td>{device.capabilities?.os || '—'}</td><td>{dateFromMicros(device.last_seen_at_micros)}</td>
        <td>{candidate === device.id ? <div className="actions">
          <button type="button" disabled={busy} onClick={() => setCandidate(null)}>取消</button>
          <button type="button" className="danger" disabled={busy} onClick={() => void run(async () => {
            await request(`${ADMIN_DEVICES}/${encodeURIComponent(device.id)}`, { session, method: 'DELETE' });
            setCandidate(null);
            onRemoved(device.id);
          })}>确认删除</button>
        </div> : <button type="button" className="danger" disabled={busy} onClick={() => setCandidate(device.id)}>删除</button>}</td>
      </tr>)}</tbody>
    </table></div> : <p className="muted">{devices.length ? '没有符合条件的实例。' : '暂无实例。'}</p>}
  </section>;
}

function AdminAccount({ session, onExpired }) {
  const [name, setName] = useState(session.username);
  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const { run, busy, error } = useAction(onExpired);
  const valid = isUsername(name) && isPassword(currentPassword) && (!newPassword || isPassword(newPassword));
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
      <div><button className="primary" disabled={busy || !valid}>保存账号设置</button></div>
    </form>
  </section>;
}

export default function AdminWorkspace({ session, onExpired }) {
  const [location, setLocation] = useState(route);
  const [creating, setCreating] = useState(false);
  const [revision, setRevision] = useState(0);
  const { data, error, loading } = useResource(ADMIN_DEVICES, session, isDeviceList, revision, onExpired, 5000);
  const selected = data?.find(device => device.id === location.id);

  useEffect(() => {
    const onChange = () => setLocation(route());
    window.addEventListener('hashchange', onChange);
    return () => window.removeEventListener('hashchange', onChange);
  }, []);

  function refresh() { setRevision(value => value + 1); }

  return <>
    <nav className="tabs workspace-nav" aria-label="管理员导航">
      <a href="#instances" className="tab" aria-current={location.page === 'instances' ? 'page' : undefined}>实例</a>
      {location.page === 'details' && <a href={`#details/${location.id}`} className="tab" aria-current="page">详细信息</a>}
      <a href="#account" className="tab" aria-current={location.page === 'account' ? 'page' : undefined}>账号设置</a>
    </nav>
    {location.page === 'account' ? <><h1>账号设置</h1><AdminAccount session={session} onExpired={onExpired} /></> : <>
      <div className="page-heading"><h1>{location.page === 'details' ? '实例详情' : '实例管理'}</h1>
        <div className="actions"><button type="button" onClick={refresh}>刷新</button>
          <button type="button" className="primary" onClick={() => { setCreating(true); window.location.hash = 'instances'; }}>新建实例</button></div>
      </div>
      <Failure error={error} />
      {location.page === 'instances' && creating && <CreateDevice session={session} onExpired={onExpired} onCancel={() => setCreating(false)}
        onCreated={value => { setCreating(false); window.location.hash = `details/${value.device.id}`; refresh(); }} />}
      {location.page === 'details' ? selected ?
        <DeviceDetails key={selected.id} device={selected} devices={data} session={session} onExpired={onExpired} refresh={refresh} /> :
        <p className="muted" role="status">{loading || data === null ? '正在读取实例…' : '实例不存在。'}</p> :
        data === null ? <p className="muted" role="status">正在读取实例…</p> : <DeviceTable devices={data} session={session}
          onExpired={onExpired} onRemoved={refresh} />}
    </>}
  </>;
}
