# XSCC

本仓库包含远控服务端、React 管理网页和 GPUI 原生应用。Windows、Linux 和 macOS 在同一个桌面应用里提供控制和被控功能。Android、iOS 和 iPadOS 提供控制功能。

## One-KVM Web 被控服务

[one-kvm/](one-kvm/README.md) 是同仓库维护的独立裸机 Web KVM 宿主，支持 Linux 和 Windows。一个宿主可绑定多个 XSCS 被控实例，分别设置视频、键鼠及音频等设备。它保留独立 Cargo 锁文件和构建入口；浏览器界面不替代以下 GPUI 原生应用。部署与实例绑定见 [操作说明](one-kvm/docs/managed-kvm-operations.md)。

## 产品入口

| 产品 | 源码入口 | 构建特性 |
| --- | --- | --- |
| Windows / Linux / macOS 桌面应用 | `apps/desktop` | 默认启用 `native-host`，包含控制和被控功能 |
| Android / iOS / iPadOS 控制端 | `apps/mobile` | `mobile-management,mobile-session` |
| Linux x86_64 服务端 | `server/crates/server` | `xscs --root ROOT` |
| 管理网页 | `server/web` | `npm ci` 和 `npm run build` |

`experiments/` 是沿用的目录名称，上述路径是当前 GPUI 产品源码入口。桌面不带 `live-session` 的构建是本地渲染诊断；移动不带 `mobile-session` 的构建只验证实例管理。`gpui-android-smoke` 是独立的平台测试应用。

准备各平台原生依赖后，从仓库根目录运行桌面应用：

```sh
cargo run --locked -p xscc-desktop
```

从桌面应用首页打开「被控设置」，也可使用同一可执行文件加 `--host` 直接打开。平台依赖与安装方式见 [Windows](docs/gpui-windows-beta.md)、[Linux Wayland](docs/gpui-linux.md)、[macOS](docs/gpui-macos.md) 和 [移动端](docs/gpui-mobile.md)。服务端构建和安装见 [服务端文档](server/README.md)。

## 账号与连接

1. 全新安装服务端，在管理网页注册账号。桌面和移动应用用同一个服务地址和账号密码登录。桌面被控功能有独立的设备凭据，首次打开被控设置时用该账号登录。
2. 同一账号的控制端可连接该账号下的在线被控设备。在网页的账号设置里添加其他账号，勾选允许其访问的被控设备。移除勾选会撤销相应设备的访问权。
3. 在桌面被控设置填写可达地址，保存最多四个 IP 或域名，端口可逐项指定。控制端按保存顺序尝试连接，默认端口为 `21118`。也可输入已授权设备的地址直连，或先选择授权设备，再输入用于连接的地址。

设备连接始终校验接收方身份和当前账号授权。服务端的公网地址使用 HTTPS，在本机或私网测试时可填写 `http://127.0.0.1:18104` 或私网 IP 加端口。

## 仓库与维护

- `src/`、`libs/`：共享 Rust 原生会话、传输、捕获、编解码与输入核心。
- `crates/management/`、`crates/native-management/`：应用内管理逻辑、私有存储、后台生命周期和会话证明。
- `server/`：同仓库的服务端、前端和双方共用的设备协议。运行服务端和构建原生应用分别使用锁定的依赖图。
- `vendor/gpui/`：本仓库维护的 GPUI 平台后端与渲染实现。
- 外部依赖按 Cargo 和 npm 锁文件解析。原生离线构建可使用 [本地 Cargo 仓库](vendor/cargo-registry/README.md)。有平台行为差异的补丁及其来源记录见 [vendor/platform](vendor/platform/README.md)。
- 原生库的源码和构建配方位于 `res/vcpkg` 和 One-KVM 的 [native-sources](one-kvm/build/native-sources/)。Rust 1.99、Cargo、平台 SDK 和构建工具由开发机或 CI 提供。
- Windows 虚拟显示控制位于 `libs/windows-display-control`，Rust 间接显示驱动位于 [drivers/virtual-display](drivers/virtual-display/NOTICE.md)。
- `flutter/` 和旧 Rust 前端适配仍有历史源码与回归夹具，保留源码不代表产品入口继续支持它们。GPUI 应用直接使用 Rust 核心，不需要 Flutter SDK、Dart 或 Flutter bridge 生成。旧 `build.py --flutter` 不是 GPUI 产品构建命令。

[开发验证](docs/development.md) · [原生工具链](docs/BUILD-TOOLCHAIN.md) · [管理接入](docs/native-management.md) · [验收条件](docs/readiness.md) · [性能优化记录](docs/performance-2026-10-24.txt) · [源码来源](docs/rustdesk-source.md)

支持 Windows 11 x86_64、Linux x86_64 Wayland、macOS 26 Apple Silicon、iOS / iPadOS 26 ARM64，以及 Android ARM64 API 29 起。硬件能力按实际捕获、codec 和渲染后端探测。

RustDesk 来源许可证见 [LICENCE](LICENCE)，管理库许可证见 [LICENSE-APACHE](crates/management/LICENSE-APACHE)。来源快照记录在 [rustdesk-source.json](rustdesk-source.json)，旧版说明作为 [历史资料](docs/upstream-rustdesk-README.md) 保存。

账号授权、设备协议和原生应用的源码边界见 [系统架构](docs/system-architecture-v4.md)。
