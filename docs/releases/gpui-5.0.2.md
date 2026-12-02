# Handy Desk 5.0.2

## Windows 客户端

- 打开「被控设置」时使用普通窗口。点击「管理被控」后才申请管理员权限。
- Windows 无法读取光标位置或转换窗口坐标时，客户端会将光标视为在窗口外，避免错误触发悬停。
- 内置 Sunshine 串流进程随对应的被控进程退出。安装包的卸载测试会等待被控服务完成移除。

## 配套 Server

继续使用 [Handy Desk Server 5.0.1](https://github.com/isarmg/handy-desk-server/releases/tag/v5.0.1)。设备管理协议和 SQLite schema 7 沿用上一版。

## 下载与校验

- 提供 Windows 11 x86_64、Linux x86_64（Wayland）、macOS 26 Apple Silicon、Android ARM64 和 iOS/iPadOS 26 ARM64 安装包。
- Windows 和 macOS 安装包未签名。iOS IPA 需签名后安装，Android APK 沿用预览签名。
- 使用 `SHA256SUMS` 校验下载文件。各平台的源码提交和验证记录见 `release-provenance.json`。
