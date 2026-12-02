# 远程访问架构

Handy Desk Server 提供管理员用户管理、客户端登录、设备地址和访问许可，控制端与被控端通过原生加密通道直接连接。

| 边界 | 职责 |
| --- | --- |
| `server/crates/server`、`server/web` | 唯一管理员的 Web 后台，客户端账号认证，设备地址和授权 |
| `crates/native-management` | 设备绑定、共享设置与对等会话证明 |
| `src/direct_server.rs`、`src/management` | 桌面监听、连接身份校验、本地设置与串流授权 |
| `apps/desktop`、`apps/mobile` | 设备和地址配置、连接界面与本地平台交互 |
| `vendor/sunshine`、`crates/moonlight-client` | 桌面采集、加密串流、音频与输入 |
| `crates/session-model`、`crates/native-ui` | 帧交付和可复用的 GPUI 表现层 |
| `crates/session-transport` | 连接加密控制流与原生 UDP 媒体传输 |

## 建立会话

1. 被控端登录账号后发布可达的 IP 或域名，并在被控设置维护共享用户。
2. 服务端检查设备归属与共享关系，向获准的控制端提供地址和会话许可。
3. 控制端与被控端通过加密连接相互验证许可。权限撤销或连接中断结束会话。
4. 桌面会话使用 Sunshine 采集和编码，Moonlight 解码并返回输入。连接及媒体通道均在控制端与被控端之间建立。

服务端沿用 schema revision 7。被控端配置连接地址及共享用户。控制端也可为已授权设备指定手动地址，设备身份验证沿用同一会话许可。

[直连设置和验收](../testing/lan-direct.md) · [串流实现](streaming.md) · [账号 API](../../server/docs/access-control.md)
