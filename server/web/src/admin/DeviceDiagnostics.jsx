import { useRef, useState } from 'react';
import { isOperation, isOperations } from '../api/contracts.js';
import { useAction, useResource } from '../api/hooks.js';
import { request } from '../api/request.js';
import { dateLabel } from '../components/DeviceFields.jsx';
import { Failure } from '../components/Failure.jsx';

const operationLabels = {
  pending: '排队中', running: '执行中', succeeded: '成功', failed: '失败',
  unknown: '等待核对', dead_letter: '需要处理', resolved: '已核对',
};

export default function DeviceDiagnostics({ device, path, session, onExpired }) {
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
