# Handy Desk 4.1.1

## Windows 被控设置

- 从控制端打开「被控设置」时，Windows 管理员授权在后台执行。等待授权期间，主窗口可以继续响应。启动失败时会显示原因。
- 在被控机的「被控设置」窗口填写「被控地址」。首次设置时随登录保存，已登录时点击「保存地址」。填入控制端可访问的 IP 或域名，默认端口为 TCP 21118。[Windows 使用说明](https://github.com/isarmg/handy-desk/blob/gpui-v4.1.1/docs/platforms/windows.md)
- 控制端和被控端共用普通用户账号。每个角色首次使用时各自登记设备身份。

## 下载与校验

- 提供 Windows 11 x86_64、Linux x86_64（Wayland）、macOS 26 Apple Silicon、Android ARM64 和 iOS/iPadOS 26 ARM64 安装包。
- Windows 和 macOS 安装包未签名。iOS IPA 需签名后安装，Android APK 沿用预览签名。
- 使用 `SHA256SUMS` 校验下载文件。包对应的源码提交和构建记录见 `release-provenance.json`。Windows 的 UAC 交互仍需真机验证。
