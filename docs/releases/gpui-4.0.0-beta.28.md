# Handy Desk 4.0.0-beta.28

更名后的 Handy Desk 客户端预览版。桌面端支持控制和被控，移动端用于控制。

## 变化

- 使用 Sunshine / Moonlight 固定帧率串流时，连接成功后不再发送不适用的帧率调整请求。One-KVM 的自适应帧率不变。
- 统计面板将“编码目标”与实测“接收速率”分开显示。

## 安装与校验

- 从 XSCC/XSCS 切换前，请备份旧配置。安装 Handy Desk 和 Handy Desk Server 后，重新登录并绑定设备；新版本不迁移旧配置。
- 提供 Windows x64、Linux x64、macOS ARM64、Android ARM64 和 iOS ARM64 包。Windows、macOS 和 iOS 包未签名；iOS 设备预览包需自行签名后部署。Android 管理 APK 使用现有预览签名。
- 下载后用 `SHA256SUMS` 校验。源码版本和构建记录见 `release-provenance.json`。
