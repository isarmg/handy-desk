# Handy Desk 文档

## 安装和使用

- [桌面与移动端登录、单账号设备访问和跨账号共享](../README.md#账号与连接)
- [Windows 桌面](platforms/windows.md) · [Windows 被控服务](platforms/windows-host-service.md) · [Linux Wayland](platforms/linux.md) · [macOS](platforms/macos.md) · [Android、iOS 和 iPadOS](platforms/mobile.md)
- [账号服务安装、配置、API 和运维](../server/docs/README.md)
- [One-KVM 实例绑定和裸机安装](../one-kvm/docs/managed-kvm-operations.md)

## 开发和维护

| 目录 | 职责 |
| --- | --- |
| [`apps/`](../apps/) | GPUI 桌面和移动应用入口 |
| [`src/`](../src/) | 原生连接、媒体、输入和平台适配 |
| [`crates/`](../crates/) | 管理、身份、会话传输和共享界面 |
| [`libs/`](../libs/) | 捕获、编解码、输入及其他底层库 |
| [`server/`](../server/) | Rust 账号服务、设备协议和 React 管理网页 |
| [`one-kvm/`](../one-kvm/) | 独立裸机 KVM 宿主和浏览器界面 |
| [`packaging/`](../packaging/) | 各平台的打包入口、部署资源和许可证清单 |
| [`tools/`](../tools/) | 开发和诊断工具 |
| [`vendor/`](../vendor/) | 锁定的第三方源码和平台补丁 |

- [开发验证](development/README.md) · [工具链](development/build-toolchain.md) · [源码与依赖来源](development/source-provenance.md)
- [系统架构](architecture/overview.md) · [设备管理](architecture/native-management.md) · [TCP/UDP 会话](architecture/tcp-udp-session-transport.md) · [串流](architecture/streaming.md)
- [验收要求](testing/readiness.md) · [授权 IP／域名直连](testing/lan-direct.md) · [界面验证记录](testing/evidence/) · [发行记录](releases/)
- [历史资料](archive/) · [历史显示控制验证](architecture/session-display-controls.md) · [贡献指南](CONTRIBUTING.md) · [安全问题报告](SECURITY.md)
