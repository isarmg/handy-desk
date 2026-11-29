import { useState } from 'react';
import { ACCOUNT, isDeviceList, isGrants, isUsername, request } from './api.js';
import { AddressList, DeviceStatus, Failure, dateFromMicros, deviceRole, useAction, useResource } from './controls.jsx';

function Devices({ devices }) {
  if (!devices.length) return <p className="muted">在客户端登录此账号后，设备将显示在这里。</p>;
  return <div className="table-scroll"><table aria-label="我的设备">
    <thead><tr><th>设备</th><th>角色</th><th>状态</th><th>连接地址</th><th>最近连接</th></tr></thead>
    <tbody>{devices.map(device => <tr key={device.id}>
      <td><strong>{device.name}</strong></td><td>{deviceRole(device)}</td>
      <td><DeviceStatus device={device} /></td><td><AddressList device={device} /></td>
      <td>{dateFromMicros(device.last_seen_at_micros)}</td>
    </tr>)}</tbody>
  </table></div>;
}

function Sharing({ session, devices, onExpired, refresh }) {
  const [revision, setRevision] = useState(0);
  const grants = useResource(`${ACCOUNT}/grants`, session, isGrants, revision + refresh, onExpired);
  const [recipient, setRecipient] = useState('');
  const [draft, setDraft] = useState(null);
  const [notice, setNotice] = useState('');
  const { run, busy, error } = useAction(onExpired);
  const editingBlocked = busy || grants.loading || !!grants.error;
  const username = recipient.trim().toLowerCase();
  const existing = grants.data?.find(grant => grant.username === username);
  const hosts = devices.filter(device => device.role === 'controlled' && !device.revoked);
  const hostNames = new Map(hosts.map(host => [host.id, host.name]));
  const checkedHosts = (draft ?? existing?.device_ids ?? []).filter(id => hostNames.has(id));

  function save(event) {
    event.preventDefault();
    void run(async () => {
      setNotice('');
      await request(`${ACCOUNT}/grants/${encodeURIComponent(username)}`, {
        method: 'PUT', session, body: { device_ids: checkedHosts },
      });
      setDraft(null);
      setNotice(checkedHosts.length ? '访问授权已保存。' : '访问授权已移除。');
      setRevision(value => value + 1);
    });
  }

  return <section className="card stack" aria-labelledby="sharing-title">
    <div><h2 id="sharing-title">允许其他账号访问</h2><p className="muted">选择此账号可以访问的被控设备。取消选择全部设备并保存即可撤销授权。</p></div>
    <Failure error={grants.error || error} />
    <form className="stack" onSubmit={save}>
      <label>对方账号<input name="recipient" autoComplete="off" spellCheck="false" required maxLength={64} disabled={busy}
        value={recipient} onChange={event => {
          const value = event.target.value;
          if (value.trim().toLowerCase() !== username) setDraft(null);
          setRecipient(value);
          setNotice('');
        }} /></label>
      {hosts.length ? <fieldset disabled={editingBlocked} className="checkbox-list">
        <legend>允许访问的设备</legend>
        {hosts.map(host => <label key={host.id}><input type="checkbox" checked={checkedHosts.includes(host.id)}
          disabled={!checkedHosts.includes(host.id) && checkedHosts.length >= 32}
          onChange={event => setDraft(event.target.checked ? [...checkedHosts, host.id] : checkedHosts.filter(id => id !== host.id))} />
          <span>{host.name} <small className="mono">{host.id}</small></span>
        </label>)}
      </fieldset> : <p className="muted">此账号下暂无可授权的被控设备。</p>}
      <div className="actions"><button className="primary" type="submit"
        disabled={editingBlocked || !isUsername(username) || username === session.username || (!existing && !checkedHosts.length)}>保存授权</button></div>
    </form>
    {notice && <p role="status" className="notice">{notice}</p>}
    <h3>已授权的账号</h3>
    {grants.data === null ? <p role="status" className="muted">正在读取授权…</p> : !grants.data.length ? <p className="muted">暂无授权。</p> :
      <ul className="grant-list">{grants.data.map(grant => <li key={grant.username}>
        <span><strong>{grant.username}</strong><small>{grant.device_ids.map(id => hostNames.get(id) || id).join('、')}</small></span>
        <button type="button" disabled={editingBlocked} aria-label={`编辑 ${grant.username} 的授权`} onClick={() => {
          setRecipient(grant.username);
          setDraft(null);
          setNotice('');
        }}>编辑</button>
      </li>)}</ul>}
  </section>;
}

export default function AccountWorkspace({ session, onExpired }) {
  const [page, setPage] = useState('devices');
  const [revision, setRevision] = useState(0);
  const { data, error } = useResource(`${ACCOUNT}/devices`, session, isDeviceList, revision, onExpired, 5000);
  return <>
    <nav className="tabs workspace-nav" aria-label="账号管理">
      <button type="button" className="tab" aria-pressed={page === 'devices'} onClick={() => setPage('devices')}>我的设备</button>
      <button type="button" className="tab" aria-pressed={page === 'sharing'} onClick={() => setPage('sharing')}>访问设置</button>
    </nav>
    <div className="page-heading"><h1>{page === 'devices' ? '我的设备' : '访问设置'}</h1>
      <button type="button" onClick={() => setRevision(value => value + 1)}>刷新</button>
    </div>
    <Failure error={error} />
    {data === null ? <p role="status" className="muted">正在读取设备…</p> :
      page === 'devices' ? <section className="card"><Devices devices={data} /></section> :
        <Sharing session={session} devices={data} onExpired={onExpired} refresh={revision} />}
  </>;
}
