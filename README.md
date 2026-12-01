# Handy Desk

本仓库包含远控服务端、React 管理网页和 GPUI 原生应用。Windows、Linux 和 macOS 在同一个桌面应用里提供控制和被控功能。Android、iOS 和 iPadOS 提供控制功能。

## One-KVM Web 被控服务

[one-kvm/](one-kvm/README.md) 是同仓库维护的独立裸机 Web KVM 宿主，支持 Linux 和 Windows。一个宿主可绑定多个 Handy Desk Server 被控实例，分别设置视频、键鼠及音频等设备。它保留独立 Cargo 锁文件和构建入口；浏览器界面不替代以下 GPUI 原生应用。部署与实例绑定见 [操作说明](one-kvm/docs/managed-kvm-operations.md)。

## 产品入口

| 产品 | 源码入口 | 构建特性 |
| --- | --- | --- |
| Windows / Linux / macOS 桌面应用 | `apps/desktop` | 默认启用 `native-host`，包含控制和被控功能 |
| Android / iOS / iPadOS 控制端 | `apps/mobile` | `mobile-management,mobile-session` |
| Linux x86_64 服务端 | `server/crates/server` | `handy-desk-server --root ROOT` |
| 管理网页 | `server/web` | `npm ci` 和 `npm run build` |

准备各平台原生依赖后，从仓库根目录运行桌面应用：

```sh
cargo run --locked -p desktop-app
```

从桌面应用首页打开「被控设置」，也可使用同一可执行文件加 `--host` 直接打开。平台依赖与安装方式见 [Windows](docs/platforms/windows.md)、[Linux Wayland](docs/platforms/linux.md)、[macOS](docs/platforms/macos.md) 和 [移动端](docs/platforms/mobile.md)。服务端构建和安装见 [服务端文档](server/README.md)。

## 从旧安装切换

Handy Desk 使用新的应用标识和安装位置，不覆盖旧安装。先保存旧配置、停止旧服务，再安装配套的 Handy Desk Server 和客户端，并重新登录及绑定设备。新安装不会删除或迁移旧应用的数据；Windows 上不要让新旧被控服务同时占用相同端口。

## 账号与连接

1. 全新安装服务端，在管理网页用小写邮箱注册账号（例如 `name@example.com`）。桌面和移动应用用同一个服务地址和账号密码登录。桌面被控功能有独立的设备凭据，首次打开被控设置时用该账号登录。
2. 同一账号的控制端可连接该账号下的在线被控设备。在网页的账号设置里添加其他账号，勾选允许其访问的被控设备。移除勾选会撤销相应设备的访问权。
3. 在桌面被控设置填写可达地址，保存最多四个 IP 或域名，端口可逐项指定。控制端按保存顺序尝试连接，默认端口为 `21118`。也可输入已授权设备的地址直连，或先选择授权设备，再输入用于连接的地址。

设备连接始终校验接收方身份和当前账号授权。服务端的公网地址使用 HTTPS，在本机或私网测试时可填写 `http://127.0.0.1:18104` 或私网 IP 加端口。[授权直连与多地址验收](docs/testing/lan-direct.md)

## 文档和源码

[文档首页](docs/README.md) 提供目录职责、安装、开发和验收入口。设备账号和会话边界见 [系统架构](docs/architecture/overview.md)。

支持 Windows 11 x86_64、Linux x86_64 Wayland、macOS 26 Apple Silicon、iOS / iPadOS 26 ARM64，以及 Android 15（API 35）及以上的 ARM64 设备。硬件能力按实际捕获、codec 和渲染后端探测。

RustDesk 来源许可证见 [LICENCE](LICENCE)，管理库许可证见 [LICENSE-APACHE](crates/management/LICENSE-APACHE)。应用和依赖的原始修订见 [源码来源](docs/development/source-provenance.md)。
