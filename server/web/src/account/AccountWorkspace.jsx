import { useState } from 'react';
import { isDeviceList } from '../api/contracts.js';
import { useResource } from '../api/hooks.js';
import { ACCOUNT } from '../api/request.js';
import { AddressList, DeviceStatus, dateFromMicros, deviceRole } from '../components/DeviceFields.jsx';
import { Failure } from '../components/Failure.jsx';
import SharingEditor from './SharingEditor.jsx';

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
        <SharingEditor session={session} devices={data} onExpired={onExpired} refresh={revision} />}
  </>;
}
