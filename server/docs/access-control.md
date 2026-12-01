# 账号、授权与地址

用户从管理网页注册远控账号，在原生应用以账号密码登录。登录时服务端为本地安装登记角色和设备凭据。同一账号内的控制端可使用该账号下的被控设备。跨账号访问由被控设备的账号所有者在网页访问设置中授予，可逐台设备撤销。

硬件、编码器、编码格式、画质、帧率等设置由 RustDesk 主控端选择，并由 RustDesk 与被控端协商支持范围。account server 只管理身份、绑定、控制关系、连接地址和只读诊断，不保存或下发这些具体设置。

## 账号 API

- `POST /api/v1/account/register` 和 `POST /api/v1/account/login` 接受 `username`、`password`。登录返回供账号 API 使用的 Bearer 令牌。
- `GET /api/v1/account/devices` 列出当前账号的设备，`GET /api/v1/account/grants` 列出已共享给其他账号的设备。
- `PUT /api/v1/account/grants/{username}` 以 `device_ids` 原子替换此接收账号可使用的设备。空数组撤回对此账号的全部访问权限。
- `POST /api/v1/account/logout` 结束网页会话。原生应用通过 `POST /device-management/v4/account/enroll` 登记设备和管理通道凭据。

## 独立硬件 KVM 实例

管理员可为 One-KVM 配置独立的配对实例和访问关系。

- 使用 `POST /api/v1/rustdesk/devices` 创建实例，例如 `{"name":"主控机","role":"controller","backend":"one_kvm"}`。可省略 `name`，必须提供 `role` 和 `backend`。
- `GET /api/v1/rustdesk/devices/{id}/access`：返回 `peer_ids`、`revision`。
- `PUT /api/v1/rustdesk/devices/{id}/access`：提交 `peer_ids` 和从 GET 获得的 `expected_revision`，原子替换当前实例的全部关系。过期 revision 返回 409，重新读取后再保存。

控制端页面选择“允许控制的被控主机”；被控端页面选择“允许连接的控制端”。两侧操作同一张定向关系表，不要求重复批准。只允许角色相反、未撤销且存在的实例；可先配置未绑定实例，客户端列表仅下发已绑定的对端。禁止自身、重复 ID 和同角色授权，每个实例最多 32 个对端，写入时检查关系两侧容量。删除实例级联删除关系；凭据撤销/重新绑定期间不下发该实例。授权规则属于实例，重新绑定后继续沿用，列表中的 installation_id 随新绑定更新。

接口沿用管理员会话、同源和 CSRF 校验，授权修改写入审计。客户端无权修改角色、关系或其他实例地址。

## 被控端地址

客户端在已有 WSS 上发送 `{"type":"heartbeat","diagnostics":null,"addresses":[{"host":"host.example.com","port":21118},{"host":"2001:db8::10","port":21118}]}`。

host 是规范 IPv4、无方括号的规范 IPv6，或小写 ASCII DNS 名（国际域名先转 punycode）；port 是 1–65535。最多四个不重复地址，禁止 URL、路径、带端口的 host、未指定/组播 IP。上报的是主机明确提供的可连接地址，服务端不猜测公网地址、不解析 DNS 或探测网络；不保证穿透 NAT 或地址可达。主控端不能上报被控地址。

每个心跳整体替换地址，空数组撤回旧地址。服务端从当前已认证安装及会话确定上报者，不接受指定目标实例的地址更新。每次重新连接清除旧观察，地址时间超过 45 秒或主机离线时，控制端列表里的 addresses 为空。Web 可查看上次上报及时间，不能修改地址。

## RustDesk 获取列表

`GET /device-management/v4/access` 使用绑定后的 Bearer 管理凭据，返回自己的 `binding`、`role`、`valid_for_ms:30000` 和 `peers`。每个 peer 含完整 `binding`（manager/device/installation）、名称、相反角色、online、addresses 和 `session_key`；控制端获取获准控制的被控端，被控端获取获准接入的控制端。仅返回直接授权关系，不返回全局设备清单、管理凭据或授权码；响应 no-store，不接受浏览器 Origin/cookie。

现有 WSS 在 Hello 后及每 5 秒发送 `{"type":"access_policy","policy":{...}}`，因此在线实例无需重连即可看到关系、绑定、名称、地址和在线状态变化。删除、撤销或凭据更换会使旧客户端失效；其他客户端下次刷新会移除无效对端。HTTP 和 WSS 返回同一份数据库快照。

native client 暴露 `ManagerConnection::access_policy()` watch 接收器。宿主每次使用观察时调用 `AccessObservation::policy()` 或 `permits(&authenticated_binding)`；使用单调时间检查 30 秒租约，断线、撤销或正常退出立即清空观察。宿主即使保留旧观察副本也不能越过租约。正常网络下策略变更在下一次 5 秒刷新传播；断线不能继续信任历史列表。

`session_key` 是仅向关系两侧通过认证管理通道下发的 256-bit 实例对证明密钥，由独立 HKDF 域派生，绑定双方完整安装身份及凭据摘要。同一关系两侧得到相同密钥，不同对端、安装或凭据代际不同；凭据轮换会使旧会话证明失效。它不是管理凭据，不允许持久化、写入日志或转发给 GUI。Web 实例与授权管理接口不包含此密钥，协议 Debug 输出自动隐藏它。

原生会话在加密直接传输之后，用该密钥对双方实例绑定、角色方向、双方随机挑战和实际传输主机公钥做 HMAC-SHA-256 双向证明，不能仅信任来源 IP、实例名或自报 UUID。连接期间持续核对最新授权和密钥代际，管理连接断开、租约过期或关系撤销时关闭已有会话。编码和硬件设置仍由主控端在会话中选择。

`POST /device-management/v4/unbind` 使用客户端自身 Bearer 凭据，清除本次绑定、凭据、连接和观察，并终结旧代际任务。账号设备可用账号密码重新登录。

## 安装

账号系统使用 schema revision 6，首次部署用安装工具创建新的数据目录。

## 平台与角色

控制端支持 Linux amd64、macOS 26 Apple Silicon、Windows 11 amd64、iOS 26 arm64 和 Android arm64（API 35 起）。被控功能支持前三个桌面平台。客户端报告实际平台，服务端拒绝移动端进入被控管理通道。
