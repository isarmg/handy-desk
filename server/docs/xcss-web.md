# React 管理界面

管理界面使用 React 与 Vite，源码位于 `web/src/`。账号登录后可以查看自己绑定的设备，并在「访问设置」为其他账号选择允许访问的被控设备。保存空列表即可撤销该账号的权限。设备地址按被控端上报的顺序显示。

管理员可以通过单独的入口维护实例和读取诊断。管理员 API 使用同源会话 Cookie 与 CSRF 令牌。设备账号 API 使用存在当前页面内存中的 Bearer 令牌，刷新页面后需重新登录。

## 构建与开发

```sh
npm ci --prefix web
npm run build --prefix web
npm run dev --prefix web
```

需要 Node.js 20.19 或 22.12 及以上版本。生成的 `web/dist` 由 Axum 编译进服务端二进制。Vite 开发服务器将 `/api` 代理到 `http://127.0.0.1:18104`，需要连接其他本地实例时可设置 `HANDY_DESK_SERVER_WEB_API_ORIGIN`。

```sh
npm --prefix web exec playwright install --with-deps chromium firefox
npm --prefix web run test:browser
```

浏览器验收覆盖账号注册、登录、指定设备授权与撤销，以及管理员实例创建、凭据显隐、控制授权和诊断幂等重试。发行流程中的二进制资源校验见 [Web 资源嵌入及发行校验](rust-native-web.md)。
