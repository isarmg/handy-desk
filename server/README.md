# 远控账号服务

Web 后台只接受安装时创建的唯一管理员账号。管理员创建普通用户，普通用户通过客户端登录。服务端还接收被控端发布的 IP 或域名，向获准的控制端提供地址和连接授权。Linux x86_64 GNU 服务进程使用 `handy-desk-server --root ROOT` 启动。`ROOT` 是由安装工具创建的物理绝对路径。账号数据使用 SQLite schema revision 7。[安装工具](tools/installer/README.md)

同一账号数据格式的已有安装可按发行包升级流程保留账号。4.0.0 及更早的安装应先备份，使用独立安装根部署账号服务。[运维](docs/operations.md)

## 构建与验证

在 `server/` 内准备 Rust 1.100.0 和 `.node-version` 指定的 Node，然后运行：

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --locked
cargo test --locked --workspace --all-targets -- --test-threads=2
```

Axum 将编译好的网页嵌入服务端。开发网页时运行 `npm --prefix web run dev`，Vite 将 API 请求转发到本地 `127.0.0.1:18104`。正式安装包的验证流程见 [发行包说明](docs/server-release-readme.md)。

## 账号与直连

管理员打开服务网页后登录，可查看、新建和删除用户，并维护自己的管理员凭据。[账号设置](docs/account-settings.md)

桌面被控端配置可达地址及共享用户。桌面和移动控制端取得允许访问的设备地址后直连。本机测试可使用 `config/config.http-test.json.example`。公网部署使用 HTTPS 和 WSS。[直连设置](../docs/testing/lan-direct.md) · [配置](docs/configuration.md)

- [服务端文档](docs/README.md) · [软件来源](SOURCE.json)
