# One-KVM 实例接入

One-KVM 是 Handy Desk 被控端的一种实现。Handy Desk Server 管理实例身份、授权关系和只读诊断；视频、HID、ATX、虚拟媒体和串流参数继续由 One-KVM 设备执行。管理服务不下发硬件配置或控制任务。

## 实例与授权码

管理员创建实例时选择角色和类型：

| 用途 | role | backend |
| --- | --- | --- |
| One-KVM 设备 | `controlled` | `one_kvm` |
| One-KVM 浏览器控制端 | `controller` | `one_kvm` |

创建 API 继续使用 `POST /api/v1/rustdesk/devices`。例如 `{"name":"机房 KVM","role":"controlled","backend":"one_kvm"}`。请求必须提供 `backend`。角色和 backend 创建后不可变；更换类型需创建新实例，旧实例和审计由管理员保留或删除。

One-KVM 浏览器控制端通过管理员授权编辑器获得可连接的 One-KVM 实例。授权要求角色相反，设备列表包含已绑定的授权对端。

浏览器分别绑定控制端实例，KVM 后台绑定被控端实例。One-KVM 后端持有管理凭据并维护 HTTPS/WSS；浏览器只使用同源应用会话，不直接访问拒绝 Origin/cookie 的设备管理接口。初始化、HTTP 会话与流式连接的具体权限边界由 One-KVM 实现和验收。

## 当前设备合同

One-KVM 与原生 Handy Desk 统一使用管理 v4。每个进程在创建管理 owner 时明确自己的 backend 和 role；Hello、配对响应的 backend/role 都必须存在且匹配实例。原生应用不能消费 KVM 绑定码，KVM 浏览器控制端也不能消费原生应用的绑定码。授权后的跨 backend 访问关系继续支持，不通过错误绑定来实现跨类型访问。

One-KVM 管理 owner 复用 Handy Desk 的管理客户端、受保护存储、恢复事务、最终收存和租约检查。浏览器只得到应用会话 cookie 与 CSRF 标记，不得到管理凭据或会话配对密钥。设备诊断使用 `one_kvm_version`，原生应用使用 `rustdesk_version`。

## 数据格式

服务端安装使用 schema revision 7 / application_version v7。

## 验证边界

协议测试覆盖旧 RustDesk 序列化形状与 KVM 真实版本、ARM64 / ARMv7。授权测试覆盖原生/浏览器控制端到 KVM、双方配对密钥和撤权；回环 WebSocket 测试覆盖 KVM Hello、地址更新和实时撤权；旧 v3 身份拒绝测试检查目录字节保持不变；迁移测试使用真实原生实例的加密授权码、管理凭据、配对授权和持久请求验证保留能力。

管理服务测试不替代 One-KVM 的采集、HID、BIOS 画面、ATX、虚拟媒体、原生 Handy Desk 音视频或物理设备验收。

2026-10-26 本地验证：工作区 314 项测试通过、0 失败，基础库 3 个专用子进程 helper 按既有设计标记 ignored；管理 Web 14 项纯逻辑测试通过。Clippy 工作区全 target `-D warnings`、格式、schema-compose 和发行边界 11 项检查通过。显式迁移另有 5 项 Python 行为测试及工作区内真实加密凭据/任务保留测试通过；迁移未用于任何既有部署 ROOT。

管理 Web 已从当前源码生成真实 release WASM 与资源，构建输入哈希逐项匹配。隔离的新 v4 进程已验证 readyz 与管理员登录。ARM64 / ARMv7 合同接受测试不代表本轮完成交叉构建或实机验收；本记录不声明新的发布、推送或部署。
