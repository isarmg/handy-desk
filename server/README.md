# 远控账号服务

服务端、设备协议和管理网页随原生应用维护。Linux x86_64 GNU 服务进程使用 `handy-desk-server --root ROOT` 启动。`ROOT` 是由 [安装工具](tools/installer/README.md) 创建的物理绝对路径。账号系统使用 schema revision 6，部署时请使用全新安装根。

新版本使用独立的安装根目录和服务名，不会迁移或删除 XSCS 的旧安装。先备份并停止旧实例，再安装配套服务端与客户端并重新绑定。

## 构建与验证

在 `server/` 内准备 Rust 1.100.0 和 `.node-version` 指定的 Node，然后运行：

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --locked
cargo test --locked --workspace --all-targets -- --test-threads=2
```

Axum 将编译好的网页嵌入服务端。开发网页时运行 `npm --prefix web run dev`，Vite 将 API 请求转发到本地 `127.0.0.1:18104`。正式安装包的验证流程见 [发行包说明](docs/server-release-readme.md)。

## 账号与设备

打开服务地址，用符合[凭据规则](docs/account-settings.md)的小写邮箱和密码注册远控账号。桌面或移动应用登录后，即可查看同账号下授权访问的设备。跨账号共享在网页「账号设置」中按接收账号和设备授权。管理员通过独立入口维护服务与设备状态。

本机或私网测试可使用 `config/config.http-test.json.example`。公网部署使用 HTTPS / WSS。服务端启动、实例设置与日志位置见 [配置](docs/configuration.md) 和 [运行与维护](docs/operations.md)。

- [服务端文档](docs/README.md) · [软件来源](SOURCE.json)
- [独立 Handy Desk Server 的邮箱凭据改动](https://github.com/isarmg/xscs/commit/4fd73f4b11e5160d3e3fc3d8aeb9296c0293ca56)已同步到内嵌服务端；打包和设备协议保持原样。
