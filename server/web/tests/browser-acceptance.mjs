import assert from 'node:assert/strict';
import { stat } from 'node:fs/promises';
import { chromium, expect, firefox } from '@playwright/test';
import { preview } from 'vite';

const password = 'Testing-only-password!';
const admin = { authenticated: true, user_id: 'A'.repeat(43), username: 'admin@example.test', role: 'admin', csrf_token: 'C'.repeat(43) };
const account = { username: 'alice@example.test', token: 'a'.repeat(64) };
const existing = { account_id: '7de87d4a-415e-413d-96e6-c4faf916b540', username: account.username, created_at: '2026-11-29T12:00:00Z' };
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

async function accountScenario(page, url) {
  let registered = false, signedIn = false;
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    if (path === '/api/v1/auth/session') return route.fulfill(jsonError(401, 'auth.session_required'));
    assert.equal(request.method(), 'POST');
    assert.equal(request.headers()['x-csrf-token'], undefined);
    if (path === '/api/v1/account/register') {
      assert.ok(!registered);
      assert.deepEqual(request.postDataJSON(), { username: account.username, password });
      registered = true;
      return route.fulfill({ status: 201, json: { username: account.username } });
    }
    if (path === '/api/v1/account/login') {
      assert.ok(registered);
      const credentials = request.postDataJSON();
      assert.equal(credentials.username, account.username);
      if (credentials.password !== password) return route.fulfill(jsonError(401, 'auth.invalid_credentials'));
      signedIn = true;
      return route.fulfill({ json: account });
    }
    if (path === '/api/v1/account/logout') {
      assert.ok(signedIn);
      assert.equal(request.headers().authorization, `Bearer ${account.token}`);
      signedIn = false;
      return route.fulfill({ status: 204 });
    }
    throw new Error(`Unexpected account request ${path}`);
  });

  await page.emulateMedia({ colorScheme: 'light' });
  await page.goto(url);
  await expect(page).toHaveTitle('Handy Desk Server');
  const loginCard = page.getByRole('region', { name: 'Handy Desk Server' });
  await expect(loginCard).toHaveCSS('width', '380px');
  await expect(loginCard.getByLabel('账号邮箱')).toHaveCSS('height', '36px');
  assert.equal(await page.evaluate(async () => {
    await document.fonts.ready;
    return [...document.fonts].some(font => font.family.includes('Sarmg Maple') && font.status === 'loaded');
  }), true);
  await expect(loginCard).toHaveCSS('background-color', 'rgb(242, 242, 242)');
  await page.getByRole('button', { name: '切换到深色模式' }).click();
  await expect(loginCard).toHaveCSS('background-color', 'rgb(37, 44, 49)');
  await page.getByRole('button', { name: '切换到浅色模式' }).click();
  await expect(loginCard).toHaveCSS('background-color', 'rgb(242, 242, 242)');

  await loginCard.getByRole('button', { name: '注册账号', exact: true }).click();
  const form = loginCard.locator('form');
  const email = form.getByLabel('账号邮箱');
  const secret = form.getByLabel('密码');
  const register = form.getByRole('button', { name: '注册账号' });
  await email.fill('Alice@example.test');
  await secret.fill(password);
  await expect(register).toBeDisabled();
  await checkCredentialBoundary(page, email, register, maxEmail, 'd');
  await email.fill(account.username);
  await secret.fill('Testing only password!');
  await expect(register).toBeDisabled();
  await checkCredentialBoundary(page, secret, register, maxPassword, 'Z');
  await secret.fill(password);
  await register.click();
  await expect(loginCard.getByRole('status')).toContainText('账号已创建');

  const login = form.getByRole('button', { name: '账号登录' });
  await secret.fill('Incorrect-password!');
  await login.click();
  await expect(loginCard.getByRole('alert')).toContainText('账号或密码错误');
  await secret.fill(password);
  await login.click();
  await expect(page.getByRole('heading', { name: '我的账号' })).toBeVisible();
  await expect(page.getByRole('region', { name: '账号信息' })).toContainText(account.username);
  assert.deepEqual(await page.evaluate(() => [localStorage.length, sessionStorage.length]), [0, 0]);
  await page.getByRole('button', { name: '退出登录' }).click();
  await expect(login).toBeVisible();
  assert.equal(signedIn, false);
}

async function adminScenario(page, url) {
  const renamed = { ...admin, username: 'renamed@example.test' };
  const newPassword = 'Changed-admin-password!';
  let session = admin, users = [existing], unavailable = true, deleteRequests = 0;
  await page.route('**/api/v1/**', async route => {
    const request = route.request();
    const path = new URL(request.url()).pathname;
    const method = request.method();
    assert.equal(request.headers().authorization, undefined);
    if (path === '/api/v1/auth/session') return route.fulfill(session ? { json: session } : jsonError(401, 'auth.session_required'));
    if (path === '/api/v1/auth/login') {
      assert.equal(method, 'POST');
      assert.deepEqual(request.postDataJSON(), { username: renamed.username, password: newPassword });
      session = renamed;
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
    if (path === '/api/v1/platform/administrators/self' && method === 'POST') {
      assert.deepEqual(request.postDataJSON(), {
        username: renamed.username, current_password: password, new_password: newPassword,
      });
      session = null;
      return route.fulfill({ status: 204 });
    }
    if (path === '/api/v1/auth/logout' && method === 'POST') {
      session = null;
      return route.fulfill({ status: 204 });
    }
    throw new Error(`Unexpected admin request ${method} ${path}`);
  });

  await page.goto(url);
  const heading = page.getByRole('heading', { name: '用户管理' });
  const refresh = page.getByRole('button', { name: '刷新' });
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

  const loginCard = page.getByRole('region', { name: 'Handy Desk Server' });
  await expect(loginCard.getByRole('status')).toContainText('登录已过期');
  await loginCard.getByRole('button', { name: '管理员登录', exact: true }).click();
  const loginForm = loginCard.locator('form');
  await loginForm.getByLabel('账号邮箱').fill(renamed.username);
  await loginForm.getByLabel('密码').fill(newPassword);
  await loginForm.getByRole('button', { name: '管理员登录' }).click();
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
      console.log(`${engine.name()}: account and administrator workflows passed`);
    } finally {
      await browser.close();
    }
  }
} finally {
  await new Promise((resolve, reject) => server.httpServer.close(error => error ? reject(error) : resolve()));
}
