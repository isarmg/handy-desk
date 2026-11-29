import { useEffect, useState } from 'react';
import { isAccess, isAuthorization } from '../api/contracts.js';
import { useAction, useResource } from '../api/hooks.js';
import { request } from '../api/request.js';
import { Failure } from '../components/Failure.jsx';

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

const confirmationLabels = {
  reset: ['重置会使旧密码和旧客户端凭据失效。', '确认重置实例密码'],
  revoke: ['撤销会使当前实例永久失效。', '确认撤销凭据'],
  cancel: ['取消绑定码会使当前绑定码失效。', '确认取消绑定码'],
};

export function Enrollment({ device, path, session, onExpired, refresh }) {
  const [authorization, setAuthorization] = useState('');
  const [confirmation, setConfirmation] = useState(null);
  const [notice, setNotice] = useState('');
  const { run, busy, error } = useAction(onExpired);
  const provisioned = device.account_managed === false;
  const disabled = busy || device.revoked;
  const visibleAuthorization = provisioned && device.pairing_pending && !disabled ? authorization : '';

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
    <h2 id="enrollment-title">{provisioned ? '客户端绑定' : '账号设备凭据'}</h2>
    <p>{device.revoked ? '已永久撤销' : device.registered ? '已绑定' : device.pairing_pending ? '等待绑定' : '需要重置实例密码'}</p>
    <Failure error={error} />
    {notice && <p className="notice" role="status">{notice}</p>}
    {provisioned ? <label>服务器地址<input readOnly value={window.location.origin} /></label> : <p className="muted">此设备由所属账号管理。跨账号访问权限在账号设置中编辑。</p>}
    <div className="actions">
      {provisioned && <button type="button" disabled={disabled || !device.pairing_pending} onClick={reveal}>{visibleAuthorization ? '隐藏实例密码' : '显示实例密码'}</button>}
      {(provisioned ? ['reset', 'cancel', 'revoke'] : ['revoke']).map(action => <button key={action} type="button" className={action === 'revoke' ? 'danger' : undefined}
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

export function AccessEditor({ device, devices, path, session, onExpired }) {
  const [revision, setRevision] = useState(0);
  const { data, error: loadError, loading } = useResource(`${path}/access`, session, isAccess, revision, onExpired);
  const [draft, setDraft] = useState(null);
  const [written, setWritten] = useState(null);
  const [notice, setNotice] = useState(false);
  const { run, busy, error, clearError } = useAction(onExpired);
  const rules = written || data;
  const selected = draft ?? rules?.peer_ids ?? [];
  const peers = devices.filter(peer => peer.account_managed === false && peer.role !== device.role);
  const blocked = loading || !!loadError || busy || !rules || device.revoked;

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
        setDraft(null);
        setWritten(null);
        setNotice(false);
        clearError();
        setRevision(value => value + 1);
      }}>重新读取授权</button>
    </div>
  </section>;
}
