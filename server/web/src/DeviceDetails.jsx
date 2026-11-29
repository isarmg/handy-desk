import { useEffect, useRef, useState } from 'react';
import { ADMIN_DEVICES, isAccess, isAuthorization, isDevice, isOperation, isOperations, request } from './api.js';
import { AddressList, DeviceStatus, Failure, dateFromMicros, dateLabel, deviceBackend, deviceRole, useAction, useResource } from './controls.jsx';

function newCode() {
  const alphabet = '0123456789abcdefghijklmnopqrstuvwxyz';
  let result = '';
  for (let attempt = 0; attempt < 4; attempt++) {
    for (const byte of crypto.getRandomValues(new Uint8Array(64))) {
      if (byte < 252) result += alphabet[byte % 36];
      if (result.length === 36) return result;
    }
  }
  throw new Error('Secure random enrollment code is unavailable');
}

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

const confirmationLabels = {
  reset: ['重置会使旧密码和旧客户端凭据失效。', '确认重置实例密码'],
  revoke: ['撤销会使当前实例永久失效。', '确认撤销凭据'],
  cancel: ['取消绑定码会使当前绑定码失效。', '确认取消绑定码'],
};

function Enrollment({ device, path, session, onExpired, refresh }) {
  const [authorization, setAuthorization] = useState('');
  const [confirmation, setConfirmation] = useState(null);
  const [notice, setNotice] = useState('');
  const { run, busy, error } = useAction(onExpired);
  const disabled = busy || device.revoked;
  const visibleAuthorization = device.pairing_pending && !disabled ? authorization : '';

  useEffect(() => {
    if (!device.pairing_pending || device.revoked) {
      setAuthorization('');
    }
  }, [device.pairing_pending, device.revoked]);

  function reveal() {
    if (visibleAuthorization) {
      setAuthorization('');
      return;
    }
    void run(async () => {
      const value = await request(`${path}/authorization`, { session, valid: isAuthorization });
      setAuthorization(value.authorization_code);
    });
  }

  function confirm() {
    void run(async () => {
      if (confirmation === 'reset') {
        const value = await request(`${path}/authorization`, {
          session, method: 'PUT', valid: isAuthorization, body: { authorization_code: newCode() },
        });
        setAuthorization(value.authorization_code);
        setNotice('新实例密码已生成。请在客户端解除原绑定后重新绑定。');
      } else {
        if (confirmation === 'revoke') await request(`${path}/revoke`, { session, method: 'POST' });
        else await request(`${path}/pairing`, { session, method: 'DELETE' });
        setNotice(confirmation === 'revoke' ? '客户端凭据已撤销。' : '绑定码已取消。');
      }
      setConfirmation(null);
      refresh();
    });
  }

  return <section className="card stack" aria-labelledby="enrollment-title">
    <h2 id="enrollment-title">{device.account_managed ? '账号设备凭据' : '客户端绑定'}</h2>
    <p>{device.revoked ? '已永久撤销' : device.registered ? '已绑定' : device.pairing_pending ? '等待绑定' : '需要重置实例密码'}</p>
    <Failure error={error} />
    {notice && <p className="notice" role="status">{notice}</p>}
    {device.account_managed ? <p className="muted">此设备由所属账号管理。跨账号访问权限在账号设置中编辑。</p> : <label>服务器地址<input readOnly value={window.location.origin} /></label>}
    <div className="actions">
      {!device.account_managed && <button type="button" disabled={disabled || !device.pairing_pending} onClick={reveal}>{visibleAuthorization ? '隐藏实例密码' : '显示实例密码'}</button>}
      {(device.account_managed ? ['revoke'] : ['reset', 'cancel', 'revoke']).map(action => <button key={action} type="button" className={action === 'revoke' ? 'danger' : undefined}
        disabled={disabled || action === 'cancel' && !device.pairing_pending} onClick={() => {
          setAuthorization('');
          setNotice('');
          setConfirmation(action);
        }}>{{ reset: '重置实例密码', cancel: '取消绑定码', revoke: '撤销客户端凭据' }[action]}</button>)}
    </div>
    {visibleAuthorization && <div className="secret" role="status"><span>实例密码</span><code>{visibleAuthorization}</code></div>}
    {confirmation && <div className="confirmation stack">
      <p>{confirmationLabels[confirmation][0]}</p>
      <div className="actions"><button type="button" className={confirmation === 'revoke' ? 'danger' : 'primary'} disabled={disabled}
        onClick={confirm}>{confirmationLabels[confirmation][1]}</button>
        <button type="button" disabled={busy} onClick={() => setConfirmation(null)}>取消</button></div>
    </div>}
  </section>;
}

function AccessEditor({ device, devices, path, session, onExpired }) {
  const [revision, setRevision] = useState(0);
  const { data, error: loadError } = useResource(`${path}/access`, session, isAccess, revision, onExpired);
  const [draft, setDraft] = useState(null);
  const [written, setWritten] = useState(null);
  const [loading, setLoading] = useState(true);
  const [notice, setNotice] = useState(false);
  const { run, busy, error, clearError } = useAction(onExpired);
  const rules = written || data;
  const selected = draft ?? rules?.peer_ids ?? [];
  const peers = devices.filter(peer => !peer.account_managed && peer.role !== device.role);
  const blocked = loading || !!loadError || busy || !rules || device.revoked;

  useEffect(() => {
    if (data || loadError) setLoading(false);
  }, [data, loadError]);

  return <section className="card stack" aria-label="控制权限">
    <h2>{device.role === 'controller' ? '允许控制的被控主机' : '允许连接的控制端'}</h2>
    <Failure error={loadError || error} />
    {loading && <p className="muted" role="status">正在读取授权…</p>}
    {notice && <p className="notice" role="status">控制权限已保存。</p>}
    {peers.length > 0 ? <fieldset className="checkbox-list" disabled={blocked}>
      <legend>授权对端</legend>
      {peers.map(peer => <label key={peer.id}>
        <input type="checkbox" checked={selected.includes(peer.id)} disabled={!selected.includes(peer.id) && (peer.revoked || selected.length >= 32)}
          onChange={event => {
            setDraft(event.target.checked ? [...selected, peer.id] : selected.filter(id => id !== peer.id));
            setNotice(false);
          }} />
        <span>{peer.name} {peer.revoked && <small>已撤销</small>}</span>
      </label>)}
    </fieldset> : <p className="muted">暂无可授权的对端实例。</p>}
    <div className="actions">
      <button className="primary" type="button" disabled={blocked || error?.status === 409} onClick={() => void run(async () => {
        setWritten(await request(`${path}/access`, { session, method: 'PUT', valid: isAccess, body: {
          peer_ids: selected, expected_revision: rules.revision,
        } }));
        setDraft(null);
        setNotice(true);
      })}>保存控制权限</button>
      <button type="button" disabled={busy || loading} onClick={() => {
        setLoading(true);
        setDraft(null);
        setWritten(null);
        setNotice(false);
        clearError();
        setRevision(value => value + 1);
      }}>重新读取授权</button>
    </div>
  </section>;
}

const operationLabels = {
  pending: '排队中', running: '执行中', succeeded: '成功', failed: '失败',
  unknown: '等待核对', dead_letter: '需要处理', resolved: '已核对',
};

function Diagnostics({ device, path, session, onExpired }) {
  const [revision, setRevision] = useState(0);
  const data = useResource(`${path}/tasks?recent=50`, session, isOperations, revision, onExpired, 5000);
  const { run, busy, error } = useAction(onExpired);
  const pendingKey = useRef(null);
  const supported = device.role === 'controlled' && device.client_online && device.registered && !device.revoked
    && device.diagnostics?.integration_state === 'ready';
  return <section className="card stack" aria-labelledby="diagnostics-title">
    <div className="section-heading"><h2 id="diagnostics-title">诊断任务与结果</h2>
      <button type="button" disabled={busy || !supported} onClick={() => void run(async () => {
        pendingKey.current ??= `diagnostics-${Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')}`;
        await request(`${path}/tasks`, { session, method: 'POST', valid: isOperation,
          idempotencyKey: pendingKey.current, body: { kind: 'read_diagnostics' } });
        pendingKey.current = null;
        setRevision(value => value + 1);
      })}>读取主机诊断</button></div>
    <Failure error={error || data.error} />
    {!supported && <p className="muted">被控端完成接入并上线后，可以读取主机诊断。</p>}
    {data.data === null ? <p className="muted" role="status">正在读取任务…</p> : !data.data.length ? <p className="muted">暂无诊断任务。</p> :
      <div className="table-scroll"><table aria-label="最近 50 条任务记录">
        <thead><tr><th>时间</th><th>操作</th><th>状态</th><th>结果</th></tr></thead>
        <tbody>{data.data.map(operation => {
          const report = operation.reconciliation || operation.result;
          return <tr key={operation.operation_id}><td>{dateLabel(operation.created_at_server)}</td>
            <td>{operation.action.includes('diagnostics') ? '读取主机诊断' : operation.action}</td>
            <td>{operationLabels[operation.state]}</td>
            <td>{report ? <details><summary>{report.reason || report.snapshot.integration_state}</summary><pre>{JSON.stringify(report, null, 2)}</pre></details> : '尚无结果'}</td>
          </tr>;
        })}</tbody>
      </table></div>}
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
    {!device.account_managed && <AccessEditor {...common} devices={devices} />}
    <Diagnostics {...common} />
  </div>;
}
