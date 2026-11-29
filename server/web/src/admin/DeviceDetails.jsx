import { useEffect, useState } from 'react';
import { isDevice } from '../api/contracts.js';
import { useAction } from '../api/hooks.js';
import { ADMIN_DEVICES, request } from '../api/request.js';
import { AddressList, DeviceStatus, dateFromMicros, deviceBackend, deviceRole } from '../components/DeviceFields.jsx';
import { Failure } from '../components/Failure.jsx';
import { AccessEditor, Enrollment } from './DeviceAccess.jsx';
import DeviceDiagnostics from './DeviceDiagnostics.jsx';

function BasicInfo({ device, path, session, onExpired, refresh }) {
  const [draft, setDraft] = useState(null);
  const { run, busy, error } = useAction(onExpired);
  const name = draft ?? device.name;
  useEffect(() => {
    setDraft(current => current === device.name ? null : current);
  }, [device.name]);
  return <section className="card stack" aria-labelledby="basic-title">
    <div className="section-heading"><h2 id="basic-title">基本信息</h2><DeviceStatus device={device} /></div>
    <Failure error={error} />
    <form className="inline-form" onSubmit={event => {
      event.preventDefault();
      void run(async () => {
        const saved = await request(path, { method: 'PATCH', session, body: { name: name.trim() }, valid: isDevice });
        setDraft(saved.name);
        refresh();
      });
    }}>
      <label>实例名称<input required maxLength={32} disabled={busy || device.revoked} value={name} onChange={event => setDraft(event.target.value)} /></label>
      <button className="primary" disabled={busy || device.revoked || !name.trim() || name.trim() === device.name}>保存名称</button>
    </form>
    <dl>
      <dt>实例 ID</dt><dd><code>{device.id}</code></dd>
      <dt>角色</dt><dd>{deviceRole(device)}</dd>
      <dt>类型</dt><dd>{deviceBackend(device)}</dd>
      <dt>引擎版本</dt><dd>{device.diagnostics?.rustdesk_version || device.diagnostics?.one_kvm_version || '—'}</dd>
      {device.role === 'controlled' && <>
        <dt>被控端上报地址</dt><dd><AddressList device={device} /></dd>
        <dt>最近上报</dt><dd>{dateFromMicros(device.addresses_at_micros)}</dd>
      </>}
    </dl>
  </section>;
}

export default function DeviceDetails({ device, devices, session, onExpired, refresh }) {
  const path = `${ADMIN_DEVICES}/${encodeURIComponent(device.id)}`;
  const common = { device, path, session, onExpired };
  return <div className="stack">
    <a href="#instances">返回实例列表</a>
    <div className="details-grid">
      <BasicInfo {...common} refresh={refresh} />
      <Enrollment {...common} refresh={refresh} />
    </div>
    {device.account_managed === false && <AccessEditor {...common} devices={devices} />}
    <DeviceDiagnostics {...common} />
  </div>;
}
