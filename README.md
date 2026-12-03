# Handy Desk

本仓库包含 GPUI 远控应用和带 React 管理网页的账号服务。Windows、Linux 和 macOS 在同一个桌面应用里提供控制和被控功能。Android、iOS 和 iPadOS 提供控制功能。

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

桌面设备页顶部是固定工具栏，下方是一份设备列表，「本机」位于首行。平台依赖与安装方式见 [Windows](docs/platforms/windows.md)、[Linux Wayland](docs/platforms/linux.md)、[macOS](docs/platforms/macos.md) 和 [移动端](docs/platforms/mobile.md)。服务端构建和安装见 [服务端文档](server/README.md)。

## 从旧安装切换

先备份旧配置并停止旧被控服务。桌面和移动应用使用管理员在 Web 后台创建的账号登录；设备授权和地址由服务端传递。Windows 上应停止占用相同端口的旧服务。

## 直接连接

1. 在桌面主窗口登录账号，点击「本机」行的「设置」展开被控选项。Windows 需再点击「管理被控」并确认管理员提示。在该行启用被控、设置监听端口和地址、添加共享用户，或配置系统支持的虚拟显示器。
2. 在控制端登录后选择有权访问的设备。也可以为该设备填写手动地址，默认端口为 `21118`。
3. 服务端下发连接地址和许可。控制端与被控端验证授权后直接建立画面、音频和输入通道。

在桌面设备列表点击获准的设备，或聚焦设备后按 Enter，会在新的普通窗口中连接。指定手动 IP 或域名发起连接时也会打开新的普通窗口。「展开屏幕」为每个可用的远端输出打开一个可移动的窗口，并继续使用已打开的输出窗口。本机只有一块显示器时也可同时打开全部输出。Web 后台只接受唯一管理员账号登录，并提供用户管理。[直连设置和验收](docs/testing/lan-direct.md) · [账号服务](server/README.md)

## 文档和源码

[文档首页](docs/README.md) 提供目录职责、安装、开发和验收入口。设备账号和会话边界见 [系统架构](docs/architecture/overview.md)。

支持 Windows 11 x86_64、Linux x86_64 Wayland、macOS 26 Apple Silicon、iOS / iPadOS 26 ARM64，以及 Android 15（API 35）及以上的 ARM64 设备。硬件能力按实际捕获、codec 和渲染后端探测。

RustDesk 来源许可证见 [LICENCE](LICENCE)，管理库许可证见 [LICENSE-APACHE](crates/management/LICENSE-APACHE)。应用和依赖的原始修订见 [源码来源](docs/development/source-provenance.md)。
