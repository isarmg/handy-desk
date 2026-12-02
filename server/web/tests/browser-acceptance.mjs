import assert from 'node:assert/strict';
import { stat } from 'node:fs/promises';
import { chromium, expect, firefox } from '@playwright/test';
import { preview } from 'vite';

const password = 'Testing-only-password!';
const admin = { authenticated: true, user_id: 'A'.repeat(43), username: 'admin@example.test', role: 'admin', csrf_token: 'C'.repeat(43) };
const existing = { account_id: '7de87d4a-415e-413d-96e6-c4faf916b540', username: 'alice@example.test', created_at: '2026-11-29T12:00:00Z' };
const created = { account_id: 'db9c581c-5992-4ef1-902c-345ca0010061', username: 'bob@example.test', created_at: '2026-11-30T12:00:00Z' };
const jsonError = (status, code) => ({ status, json: { code } });
const maxEmail = 'a'.repeat(60) + '@b.c';
const maxPassword = 'A1!@'.repeat(256);

async function checkCredentialBoundary(page, input, submit, limit, suffix) {
  async function insert(text) {
    await input.fill('');
    await input.focus();
    await page.keyboard.insertText(text);
    await expect(input).toHaveValue(text);
  }
  await insert(limit);
  await expect(submit).toBeEnabled();
  await insert(limit + suffix);
  await expect(submit).toBeDisabled();
}

async function adminScenario(page, url) {
  const renamed = { ...admin, username: 'renamed@example.test' };
  const newPassword = 'Changed-admin-password!';
  const userPassword = 'Changed-user-password!';
  let session = null, identity = admin, adminPassword = password;
  let users = [existing], unavailable = true, deleteRequests = 0, resetRequests = 0;
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    const method = request.method();
    assert.equal(request.headers().authorization, undefined);
    if (path === '/api/v1/auth/session') return route.fulfill(session ? { json: session } : jsonError(401, 'auth.session_required'));
    if (path === '/api/v1/auth/login') {
      assert.equal(method, 'POST');
      assert.equal(request.headers()['x-csrf-token'], undefined);
      const credentials = request.postDataJSON();
      if (credentials.username !== identity.username || credentials.password !== adminPassword) {
        return route.fulfill(jsonError(401, 'auth.invalid_credentials'));
      }
      session = identity;
      return route.fulfill({ json: session });
    }
    assert.ok(session);
    if (method !== 'GET') assert.equal(request.headers()['x-csrf-token'], admin.csrf_token);
    if (path === '/api/v1/users' && method === 'GET') {
      return route.fulfill(unavailable ? jsonError(503, 'unavailable') : { json: users });
    }
    if (path === '/api/v1/users' && method === 'POST') {
      const body = request.postDataJSON();
      assert.equal(body.password, password);
      if (body.username === existing.username) return route.fulfill(jsonError(409, 'conflict'));
      assert.deepEqual(body, { username: created.username, password });
      users = [...users, created];
      unavailable = true;
      return route.fulfill({ status: 201, json: created });
    }
    if (path === `/api/v1/users/${created.account_id}` && method === 'DELETE') {
      deleteRequests++;
      users = users.filter(user => user.account_id !== created.account_id);
      unavailable = true;
      return route.fulfill({ status: 204 });
    }
    if (path === `/api/v1/users/${created.account_id}/password` && method === 'PUT') {
      assert.deepEqual(request.postDataJSON(), { password: userPassword });
      if (++resetRequests === 1) return route.fulfill(jsonError(400, 'invalid_request'));
      return route.fulfill({ status: 204 });
    }
    if (path === '/api/v1/platform/administrators/self' && method === 'POST') {
      assert.deepEqual(request.postDataJSON(), {
        username: renamed.username, current_password: password, new_password: newPassword,
      });
      identity = renamed;
      adminPassword = newPassword;
      session = null;
      return route.fulfill({ status: 204 });
    }
    if (path === '/api/v1/auth/logout' && method === 'POST') {
      session = null;
      return route.fulfill({ status: 204 });
    }
    throw new Error(`Unexpected admin request ${method} ${path}`);
  });

  await page.emulateMedia({ colorScheme: 'light' });
  await page.goto(url);
  await expect(page).toHaveTitle('Handy Desk Server');
  const loginCard = page.getByRole('region', { name: 'Handy Desk Server' });
  const loginForm = loginCard.locator('form');
  const loginEmail = loginForm.getByLabel('管理员邮箱');
  const loginPassword = loginForm.getByLabel('密码');
  const login = loginForm.getByRole('button', { name: '登录', exact: true });
  await expect(loginCard.getByRole('button')).toHaveCount(1);
  await expect(loginEmail).toHaveAttribute('placeholder', '邮箱');
  await expect(loginPassword).toHaveAttribute('placeholder', '密码');
  await expect(loginCard.getByRole('heading', { name: 'Handy Desk Server' })).toHaveCSS('clip-path', 'inset(50%)');
  await expect(loginForm.locator('#credential-rules')).toHaveCSS('clip-path', 'inset(50%)');
  await expect(loginEmail).toHaveAccessibleDescription(/邮箱仅允许小写字母/);
  await expect(loginCard).toHaveCSS('width', '380px');
  await expect(loginEmail).toHaveCSS('height', '36px');
  assert.equal(await page.evaluate(async () => {
    await document.fonts.ready;
    return [...document.fonts].some(font => font.family.includes('Sarmg Maple') && font.status === 'loaded');
  }), true);
  await expect(loginCard).toHaveCSS('background-color', 'rgb(242, 242, 242)');
  await page.getByRole('button', { name: '切换到深色模式' }).click();
  await expect(loginCard).toHaveCSS('background-color', 'rgb(37, 44, 49)');
  await page.getByRole('button', { name: '切换到浅色模式' }).click();
  await expect(loginCard).toHaveCSS('background-color', 'rgb(242, 242, 242)');

  await loginEmail.fill('Alice@example.test');
  await loginPassword.fill(password);
  await expect(login).toBeDisabled();
  await checkCredentialBoundary(page, loginEmail, login, maxEmail, 'd');
  await loginEmail.fill(existing.username);
  await loginPassword.fill('Testing only password!');
  await expect(login).toBeDisabled();
  await checkCredentialBoundary(page, loginPassword, login, maxPassword, 'Z');
  await loginPassword.fill(password);
  await login.click();
  await expect(loginCard.getByRole('alert')).toContainText('账号或密码错误');
  assert.equal(session, null);
  await loginEmail.fill(admin.username);
  await login.click();

  const heading = page.getByRole('heading', { name: '用户管理' });
  const refresh = page.getByRole('button', { name: '刷新' });
  await expect(heading).toBeVisible();
  assert.deepEqual(await page.evaluate(() => [localStorage.length, sessionStorage.length]), [0, 0]);
  await page.reload();
  await expect(heading).toBeVisible();
  await expect(page.getByRole('alert')).toBeVisible();
  await expect(page.getByText('正在读取用户…')).toHaveCount(0);
  unavailable = false;
  await refresh.click();
  const list = page.getByRole('table', { name: '用户' });
  await expect(list.getByRole('row', { name: /alice@example\.test/ })).toHaveCSS('height', '36px');

  await page.getByRole('button', { name: '新建用户' }).click();
  const creator = page.getByRole('region', { name: '新建用户' });
  const email = creator.getByLabel('账号邮箱');
  const secret = creator.getByLabel('密码');
  const create = creator.getByRole('button', { name: '创建用户' });
  await email.fill('Bob@example.test');
  await secret.fill(password);
  await expect(create).toBeDisabled();
  await email.fill(existing.username);
  await create.click();
  await expect(creator.getByRole('alert')).toBeVisible();
  await email.fill(created.username);
  await create.click();
  await expect(creator).toHaveCount(0);
  const createdRow = list.getByRole('row', { name: /bob@example\.test/ });
  await expect(createdRow).toBeVisible();
  await expect(page.getByRole('alert')).toBeVisible();

  const reset = createdRow.getByRole('button', { name: '重置密码 bob@example.test' });
  const passwordEditor = page.getByRole('region', { name: '重置密码' });
  const resetPassword = passwordEditor.getByLabel('新密码', { exact: true });
  const confirmPassword = passwordEditor.getByLabel('确认新密码');
  const applyReset = passwordEditor.getByRole('button', { name: '重置密码' });
  await reset.click();
  await expect(passwordEditor).toContainText(created.username);
  await expect(resetPassword).toHaveAccessibleDescription(/已有设备绑定和权限可用/);
  await resetPassword.fill('short');
  await confirmPassword.fill('short');
  await expect(applyReset).toBeDisabled();
  await resetPassword.fill(userPassword);
  await expect(applyReset).toBeDisabled();
  await passwordEditor.getByRole('button', { name: '取消' }).click();
  await expect(passwordEditor).toHaveCount(0);
  assert.equal(resetRequests, 0);

  await reset.click();
  await expect(resetPassword).toHaveValue('');
  await resetPassword.fill(userPassword);
  await confirmPassword.fill(userPassword);
  await applyReset.click();
  await expect(passwordEditor.getByRole('alert')).toBeVisible();
  await applyReset.click();
  await expect(passwordEditor).toHaveCount(0);
  await expect(page.getByRole('status').filter({ hasText: '密码已重置。' })).toBeVisible();
  assert.equal(resetRequests, 2);
  await expect(createdRow).toBeVisible();

  const remove = createdRow.getByRole('button', { name: '删除 bob@example.test' });
  const confirm = createdRow.getByRole('button', { name: '确认删除 bob@example.test' });
  await remove.click();
  await expect(confirm).toBeVisible();
  await expect(confirm).toHaveAccessibleDescription('删除会撤销此用户的会话与设备绑定。');
  await createdRow.getByRole('button', { name: '取消' }).click();
  assert.equal(deleteRequests, 0);
  await remove.click();
  await confirm.click();
  await expect(createdRow).toHaveCount(0);
  assert.equal(deleteRequests, 1);
  await expect(list).toContainText(existing.username);
  unavailable = false;

  await page.getByRole('link', { name: '账号设置' }).click();
  const settings = page.getByRole('region', { name: '修改管理员账号' });
  const adminEmail = settings.getByLabel('管理员邮箱');
  const currentSecret = settings.getByLabel('当前密码');
  const nextSecret = settings.getByLabel('新密码（可选）');
  const confirmation = settings.getByLabel('确认新密码');
  const save = settings.getByRole('button', { name: '保存账号设置' });
  await currentSecret.fill(password);
  await checkCredentialBoundary(page, adminEmail, save, maxEmail, 'd');
  await adminEmail.fill(renamed.username);
  await nextSecret.fill(newPassword);
  await confirmation.fill('Other-password!');
  await expect(save).toBeDisabled();
  await confirmation.fill(newPassword);
  await save.click();

  await expect(loginCard.getByRole('status')).toContainText('登录已过期');
  await loginEmail.fill(renamed.username);
  await loginPassword.fill(newPassword);
  await login.click();
  await expect(heading).toBeVisible();
  await page.getByRole('link', { name: '账号设置' }).click();
  await expect(adminEmail).toHaveValue(renamed.username);
  await page.getByRole('button', { name: '退出登录' }).click();
  await expect(loginCard).toBeVisible();
  assert.equal(session, null);
}

const font = await stat(new URL('../dist/fonts/MapleMonoWeb-Regular.woff2', import.meta.url));
assert.ok(font.size <= 64 * 1024, 'Maple Web font must be at most 64 KiB');

const server = await preview({ preview: { host: '127.0.0.1', port: 0 } });
try {
  const url = server.resolvedUrls.local[0];
  const externalBrowser = process.env.HANDY_DESK_SERVER_TEST_CHROMIUM;
  for (const engine of externalBrowser ? [chromium] : [chromium, firefox]) {
    const browser = await engine.launch(externalBrowser ? { executablePath: externalBrowser } : {});
    try {
      const page = await browser.newPage({ locale: 'zh-CN' });
      const pageErrors = [];
      page.on('pageerror', error => pageErrors.push(error.message));
      await adminScenario(page, url);
      assert.deepEqual(pageErrors, []);
      console.log(`${engine.name()}: administrator workflow passed`);
    } finally {
      await browser.close();
    }
  }
} finally {
  await new Promise((resolve, reject) => server.httpServer.close(error => error ? reject(error) : resolve()));
}
