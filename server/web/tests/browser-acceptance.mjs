import assert from 'node:assert/strict';
import { chromium, expect, firefox } from '@playwright/test';
import { preview } from 'vite';

const admin = { authenticated: true, user_id: 'A'.repeat(43), username: 'admin@example.test', role: 'admin', csrf_token: 'C'.repeat(43) };
const account = { username: 'alice@example.test', token: 'a'.repeat(64) };
const diagnostics = { backend: 'rustdesk', execution_mode: 'embedded', integration_state: 'ready', rustdesk_version: '1.5.1' };
const capabilities = { protocol: 'device-management/4', client_version: '4.0.0', role: 'controlled', os: 'windows_x86_64', backend: 'rustdesk', execution_mode: 'embedded', diagnostics: true };
const host = { id: 'host', name: '办公室电脑', role: 'controlled', backend: 'rustdesk', account_managed: false, addresses: [{ host: '192.168.1.10', port: 21118 }, { host: 'office.example', port: 21118 }], addresses_at_micros: 1750000000000000, registered: true, pairing_pending: false, revoked: false, client_online: true, diagnostics, capabilities, last_seen_at_micros: 1750000000000000 };
const controller = { ...host, id: 'controller', name: '我的手机', role: 'controller', addresses: [], diagnostics: null, capabilities: { ...capabilities, role: 'controller' } };
const secondHost = { ...host, id: 'other-host', name: '备用电脑' };
const accountHost = { ...host, id: 'account-host', name: '账号设备', account_managed: true };
const jsonError = (status, code) => ({ status, json: { code, message: code } });

const maxEmail = 'a'.repeat(60) + '@b.c';
const maxPassword = 'A1!@'.repeat(256);
const credentialBoundaryFailures = [];

async function checkCredentialBoundary(page, input, submit, field, limit, suffix, afterEdit) {
  async function insert(text) {
    await input.fill('');
    await input.focus();
    await page.keyboard.insertText(text);
    await afterEdit?.();
  }

  await insert(limit);
  await expect(input).toHaveValue(limit);
  await expect(submit).toBeEnabled();

  const overflow = limit + suffix;
  await insert(overflow);
  const retained = await input.inputValue();
  const submitEnabled = await submit.isEnabled();
  if (retained !== overflow || submitEnabled) credentialBoundaryFailures.push({
    engine: page.context().browser().browserType().name(), field, inserted: overflow.length,
    retained: retained.length, exactValidPrefix: retained === limit, submitEnabled,
  });
}

async function accountScenario(page, url) {
  let grants = [], session = false, registrationCount = 0;
  let anotherGrant = false;
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === '/api/v1/auth/session') return route.fulfill(jsonError(401, 'auth.session_required'));
    if (path === '/api/v1/account/register') {
      assert.deepEqual(request.postDataJSON(), { username: 'alice@example.test', password: 'Testing-only-password!' });
      registrationCount++;
      return route.fulfill({ status: 201, json: { username: 'alice@example.test' } });
    }
    if (path === '/api/v1/account/login') {
      assert.deepEqual(request.postDataJSON(), { username: 'alice@example.test', password: 'Testing-only-password!' });
      session = true;
      return route.fulfill({ json: account });
    }
    assert.ok(session);
    assert.equal(request.headers().authorization, `Bearer ${account.token}`);
    assert.equal(request.headers()['x-csrf-token'], undefined);
    if (path.endsWith('/devices')) return route.fulfill({ json: [host, secondHost, controller].map(device => ({ ...device, account_managed: true })) });
    if (path.endsWith('/grants')) return route.fulfill({
      json: anotherGrant ? [...grants, { username: 'carol@example.test', device_ids: [secondHost.id] }] : grants,
    });
    if (path.endsWith('/grants/bob%40example.test')) {
      assert.equal(request.method(), 'PUT');
      const { device_ids } = request.postDataJSON();
      assert.deepEqual(device_ids, grants.length ? [] : [host.id]);
      grants = device_ids.length ? [{ username: 'bob@example.test', device_ids }] : [];
      return route.fulfill({ status: 204 });
    }
    if (path.endsWith('/logout')) {
      session = false;
      return route.fulfill({ status: 204 });
    }
    throw new Error(`Unexpected account API request ${path}`);
  });

  await page.goto(url);
  await expect(page).toHaveTitle('Handy Desk Server');
  await page.getByRole('button', { name: '注册账号', exact: true }).click();
  const form = page.locator('form');
  const email = form.getByLabel('账号邮箱');
  const password = form.getByLabel('密码');
  const register = form.getByRole('button', { name: '注册账号' });
  await email.fill('Alice@example.test');
  await password.fill('Testing-only-password!');
  await expect(register).toBeDisabled();
  await email.fill('alice@example.test');
  await password.fill('Testing only password!');
  await expect(register).toBeDisabled();
  await password.fill('Testing-only-password!');
  await checkCredentialBoundary(page, email, register, 'registration email', maxEmail, 'd');
  await email.fill('alice@example.test');
  await checkCredentialBoundary(page, password, register, 'registration password', maxPassword, 'Z');
  await password.fill('Testing-only-password!');
  await register.click();
  await expect(page.getByRole('status', { name: '' })).toContainText('账号已创建');
  assert.equal(registrationCount, 1);
  await form.getByLabel('密码').fill('Testing-only-password!');
  await form.getByRole('button', { name: '账号登录' }).click();
  await expect(page.getByRole('table', { name: '我的设备' })).toContainText('192.168.1.10:21118');
  await expect(page.getByRole('table', { name: '我的设备' })).toContainText('office.example:21118');
  assert.deepEqual(await page.evaluate(() => [localStorage.length, sessionStorage.length]), [0, 0]);
  await page.getByRole('button', { name: '访问设置' }).click();
  const recipient = page.getByLabel('对方账号邮箱');
  const saveShare = page.getByRole('button', { name: '保存授权' });
  await recipient.fill('Bob@example.test');
  await expect(page.getByRole('checkbox', { name: /我的手机/ })).toHaveCount(0);
  const office = page.getByRole('checkbox', { name: /办公室电脑/ });
  await office.check();
  await expect(saveShare).toBeDisabled();
  await checkCredentialBoundary(page, recipient, saveShare, 'sharing recipient', maxEmail, 'd', () => office.check());
  await recipient.fill('bob@example.test');
  await office.check();
  await saveShare.click();
  const grant = page.getByRole('button', { name: '编辑 bob@example.test 的授权' });
  await expect(grant).toBeVisible();
  await grant.click();
  await expect(page.getByRole('checkbox', { name: /备用电脑/ })).not.toBeChecked();
  const hostAccess = page.getByRole('checkbox', { name: /办公室电脑/ });
  await hostAccess.uncheck();
  anotherGrant = true;
  await page.getByRole('button', { name: '刷新', exact: true }).click();
  await expect(page.getByRole('button', { name: '编辑 carol@example.test 的授权' })).toBeVisible();
  await expect(hostAccess).not.toBeChecked();
  await page.getByRole('button', { name: '保存授权' }).click();
  await expect(grant).toHaveCount(0);
  await page.getByRole('button', { name: '退出登录' }).click();
  await expect(form.getByRole('button', { name: '账号登录' })).toBeVisible();
  assert.equal(session, false);
}

async function adminScenario(page, url) {
  let devices = [host, controller, accountHost], operations = [], accessRevision = 0, allowed = [], diagnosisKey;
  let omitOwnership = true;
  let accessReload;
  const created = { ...host, id: 'new-host', name: '新电脑', diagnostics: null, capabilities: null, registered: false, pairing_pending: true, client_online: false, addresses: [], addresses_at_micros: null };
  const access = () => ({ peer_ids: allowed, revision: accessRevision.toString(16).padStart(64, '0') });
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === '/api/v1/auth/session') return route.fulfill({ json: admin });
    if (path === '/api/v1/auth/login') {
      assert.deepEqual(request.postDataJSON(), { username: 'renamed@example.test', password: 'Changed-admin-password!' });
      return route.fulfill({ json: { ...admin, username: 'renamed@example.test' } });
    }
    if (request.method() !== 'GET') assert.equal(request.headers()['x-csrf-token'], admin.csrf_token);
    if (path === '/api/v1/platform/administrators/self') {
      assert.deepEqual(request.postDataJSON(), {
        username: 'renamed@example.test', current_password: 'Current-admin-password!', new_password: 'Changed-admin-password!',
      });
      return route.fulfill({ status: 204 });
    }
    if (path === '/api/v1/rustdesk/devices') {
      if (request.method() === 'POST') {
        assert.deepEqual(request.postDataJSON(), { name: created.name, role: 'controlled', backend: 'rustdesk' });
        devices = [...devices, created];
        return route.fulfill({ status: 201, json: { device: created, manager_id: 'manager', token: 'b'.repeat(36) } });
      }
      return route.fulfill({ json: omitOwnership ? [{ ...host, account_managed: undefined }] : devices });
    }
    if (path.endsWith('/authorization')) return route.fulfill({ json: { manager_id: 'manager', device_id: created.id, authorization_code: 'b'.repeat(36) } });
    if (path.endsWith('/access')) {
      if (request.method() === 'PUT') {
        if (accessRevision === 1) {
          assert.deepEqual(request.postDataJSON(), { peer_ids: [], expected_revision: access().revision });
          accessRevision++;
          return route.fulfill(jsonError(409, 'access_revision_conflict'));
        }
        assert.deepEqual(request.postDataJSON(), { peer_ids: [controller.id], expected_revision: access().revision });
        allowed = [controller.id];
        accessRevision++;
      } else if (accessReload) {
        await accessReload;
      }
      return route.fulfill({ json: access() });
    }
    if (path.endsWith('/tasks')) {
      if (request.method() === 'GET') return route.fulfill({ json: operations });
      const key = request.headers()['idempotency-key'];
      assert.ok(key);
      assert.deepEqual(request.postDataJSON(), { kind: 'read_diagnostics' });
      if (!diagnosisKey) {
        diagnosisKey = key;
        return route.fulfill(jsonError(503, 'unavailable'));
      }
      assert.equal(key, diagnosisKey);
      const operation = { operation_id: 'op_test', device_id: host.id, action: 'rustdesk.diagnostics.read', state: 'succeeded', created_at_server: '2026-11-29T12:00:00Z', result: { kind: 'diagnostics_read', snapshot: diagnostics }, reconciliation: null };
      operations = [operation];
      return route.fulfill({ status: 202, json: operation });
    }
    throw new Error(`Unexpected admin API request ${path}`);
  });

  await page.goto(url);
  await expect(page.getByRole('alert')).toContainText('服务器返回了无法识别的数据');
  await expect(page.getByRole('link', { name: host.name })).toHaveCount(0);
  omitOwnership = false;
  await page.getByRole('button', { name: '刷新', exact: true }).click();
  const rows = page.getByRole('table', { name: '远程控制实例' }).getByRole('rowheader');
  const search = page.getByRole('searchbox', { name: '搜索实例' });
  const role = page.getByLabel('筛选角色');
  await search.fill('  ');
  await expect(rows).toHaveText(devices.map(device => device.name));
  await role.selectOption('controller');
  await expect(rows).toHaveText([controller.name]);
  await role.selectOption('all');
  await search.fill('  AcCoUnT-HoSt  ');
  await expect(rows).toHaveText([accountHost.name]);
  await page.getByRole('link', { name: accountHost.name }).click();
  await expect(page.getByRole('heading', { name: '账号设备凭据' })).toBeVisible();
  await expect(page.getByRole('button', { name: '撤销客户端凭据' })).toBeVisible();
  await expect(page.getByRole('button', { name: '重置实例密码' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: '显示实例密码' })).toHaveCount(0);
  await expect(page.getByRole('region', { name: '控制权限' })).toHaveCount(0);
  await page.getByRole('link', { name: '返回实例列表' }).click();
  await page.getByRole('button', { name: '新建实例', exact: true }).click();
  await page.getByLabel('实例名称').fill(created.name);
  const confirmedCreation = page.waitForResponse(async response =>
    new URL(response.url()).pathname === '/api/v1/rustdesk/devices'
    && response.request().method() === 'GET'
    && (await response.json()).some(device => device.id === created.id));
  await page.getByRole('button', { name: '创建实例并生成密码' }).click();
  await confirmedCreation;
  await expect(page.getByRole('heading', { name: '实例详情' })).toBeVisible();
  await page.getByRole('button', { name: '显示实例密码' }).click();
  await expect(page.getByText('b'.repeat(36))).toBeVisible();
  await page.getByRole('button', { name: '隐藏实例密码' }).click();
  await expect(page.getByText('b'.repeat(36))).toHaveCount(0);
  devices = devices.filter(device => device.id !== created.id);
  await page.getByRole('button', { name: '刷新', exact: true }).click();
  await expect(page.getByText('实例不存在。')).toBeVisible();
  await expect(page.getByRole('button', { name: '显示实例密码' })).toHaveCount(0);
  await page.getByRole('link', { name: '实例', exact: true }).click();
  await page.getByRole('link', { name: host.name }).click();
  const peer = page.getByRole('checkbox', { name: controller.name });
  const saveAccess = page.getByRole('button', { name: '保存控制权限' });
  await peer.check();
  await saveAccess.click();
  await expect(page.getByText('控制权限已保存。')).toBeVisible();
  await peer.uncheck();
  await saveAccess.click();
  await expect(page.getByRole('alert')).toContainText('授权已发生变化');
  await expect(peer).not.toBeChecked();
  await expect(saveAccess).toBeDisabled();
  let finishReload;
  accessReload = new Promise(resolve => { finishReload = resolve; });
  try {
    await page.getByRole('button', { name: '重新读取授权' }).click();
    await expect(page.getByText('正在读取授权…')).toBeVisible();
    await expect(peer).toBeDisabled();
    await expect(saveAccess).toBeDisabled();
  } finally {
    finishReload();
  }
  await expect(peer).toBeChecked();
  await expect(saveAccess).toBeEnabled();
  const diagnose = page.getByRole('button', { name: '读取主机诊断' });
  await diagnose.click();
  await expect(page.getByRole('alert')).toBeVisible();
  await diagnose.click();
  await expect(page.getByRole('table', { name: '最近 50 条任务记录' })).toContainText('成功');

  await page.getByRole('link', { name: '账号设置' }).click();
  const email = page.getByLabel('管理员邮箱');
  const newPassword = page.getByLabel('新密码（可选）');
  const saveAccount = page.getByRole('button', { name: '保存账号设置' });
  await email.fill('Renamed@example.test');
  await page.getByLabel('当前密码').fill('Current-admin-password!');
  await newPassword.fill('Changed-admin-password!');
  await expect(saveAccount).toBeDisabled();
  await email.fill('renamed@example.test');
  await newPassword.fill('Changed admin password!');
  await expect(saveAccount).toBeDisabled();
  await newPassword.fill('Changed-admin-password!');
  const currentPassword = page.getByLabel('当前密码');
  await checkCredentialBoundary(page, email, saveAccount, 'administrator email', maxEmail, 'd');
  await email.fill('renamed@example.test');
  await checkCredentialBoundary(page, currentPassword, saveAccount, 'administrator current password', maxPassword, 'Z');
  await currentPassword.fill('Current-admin-password!');
  await checkCredentialBoundary(page, newPassword, saveAccount, 'administrator new password', maxPassword, 'Z');
  await newPassword.fill('Changed-admin-password!');
  await saveAccount.click();

  await page.getByRole('button', { name: '管理员登录', exact: true }).click();
  const form = page.locator('form');
  const login = form.getByRole('button', { name: '管理员登录' });
  await form.getByLabel('账号邮箱').fill('Renamed@example.test');
  await form.getByLabel('密码').fill('Changed-admin-password!');
  await expect(login).toBeDisabled();
  await form.getByLabel('账号邮箱').fill('renamed@example.test');
  await login.click();
  await expect(page.getByText('renamed@example.test', { exact: true })).toBeVisible();
}

const server = await preview({ preview: { host: '127.0.0.1', port: 0 } });
try {
  const url = server.resolvedUrls.local[0];
  const externalBrowser = process.env.HANDY_DESK_SERVER_TEST_CHROMIUM;
  for (const engine of externalBrowser ? [chromium] : [chromium, firefox]) {
    const browser = await engine.launch(externalBrowser ? { executablePath: externalBrowser } : {});
    try {
      for (const scenario of [accountScenario, adminScenario]) {
        const page = await browser.newPage({ locale: 'zh-CN' });
        const pageErrors = [];
        page.on('pageerror', error => pageErrors.push(error.message));
        try {
          await scenario(page, url);
          assert.deepEqual(pageErrors, []);
        } finally {
          await page.close();
        }
      }
      console.log(`${engine.name()}: account sharing and administrator workflows passed`);
    } finally {
      await browser.close();
    }
  }
  assert.deepEqual(credentialBoundaryFailures, [], 'credential text-insertion boundaries');
} finally {
  await new Promise((resolve, reject) => server.httpServer.close(error => error ? reject(error) : resolve()));
}
