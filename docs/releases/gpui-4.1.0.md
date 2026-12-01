# Handy Desk 4.1.0

## 桌面客户端

- 远程连接默认在独立、可拖动的窗口中打开。可同时控制多台设备，也可用「展开屏幕」分别打开同一桌面被控端的多个显示器。各个窗口可自由移到任意本地屏幕。
- 「新会话画质」为 Sunshine 串流提供标准档和低带宽档。标准档为 720p / 60 FPS，目标码率 6 Mbps。低带宽档为 720p / 30 FPS，目标码率 2.5 Mbps。
- 缩短串流高负载时输入和音频等待解码的时间，减少视频帧处理中的复制和临时分配。

## 账号与连接

- 被控端可按账号授予或撤销共享。控制端从 Handy Desk Server 获取已授权设备的 IP 或域名，并直接连接设备。

## 下载与校验

- 提供 Windows 11 x86_64、Linux x86_64（Wayland）、macOS 26 Apple Silicon、Android ARM64 和 iOS/iPadOS 26 ARM64 包。桌面端支持控制和被控，移动端用于控制。
- Windows 和 macOS 安装包未签名，iOS IPA 需签名后安装。Android APK 沿用预览签名。
- 下载后可用 `SHA256SUMS` 校验完整性，包对应的源码提交和构建记录见 `release-provenance.json`。
