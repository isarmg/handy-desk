# Handy Desk 5.0.0

## 桌面客户端

- 控制端和「被控设置」在同一个主窗口。登录一次后即可启用被控，Server 为同一台桌面设备登记一个设备 ID。Windows 启用被控仍需要管理员确认，权限操作由无窗口辅助进程完成。
- 可在「被控设置」修改本机 TCP 监听端口，默认 21118。「被控地址」支持填写控制端可访问的 IP、域名及转发端口。
- 在支持的平台上，可以从被控设置或已授权设备卡片配置虚拟显示器。结束该设备的串流后可调整数量，随后连接时重新枚举屏幕。
- 桌面标准画质按会话窗口所在屏幕的实际像素尺寸协商 60 FPS 串流，过大的尺寸等比缩小到 H.264 尺寸上限。低带宽模式仍为 720p / 30 FPS。
- 被控后台启动 Sunshine，控制端为独立会话窗口启动运行 Moonlight 的子进程。关闭控制端时结束其会话子进程。

## 配套服务端

启用单设备身份需要 Handy Desk Server 5.0.0。现有安装应先备份服务端数据，准备新的 Server 5.0.0 实例，再登录并登记设备。[服务端发行说明](https://github.com/isarmg/handy-desk-server/releases/tag/v5.0.0)

## 下载与校验

- 提供 Windows 11 x86_64、Linux x86_64（Wayland）、macOS 26 Apple Silicon、Android ARM64 和 iOS/iPadOS 26 ARM64 安装包。
- Windows 和 macOS 安装包未签名。iOS IPA 需签名后安装，Android APK 沿用预览签名。
- 使用 `SHA256SUMS` 校验下载文件。包对应的源码提交和构建记录见 `release-provenance.json`。Windows 的 UAC 交互仍需真机验证。
