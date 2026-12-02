# 账号服务架构

Handy Desk Server 验证客户端账号并管理设备授权。安装时创建的唯一管理员登录 Web 后台，创建、查看和删除普通用户，也可更新自己的管理员凭据。

Axum 提供内嵌的 React 网页和 HTTP API。`http/accounts.rs` 处理两组账号入口，`db/accounts.rs` 管理 SQLite 用户与会话。管理员认证、CSRF、安装和离线维护沿用仓库内的基础库。

被控端发布自己的 IP 或域名，并维护当前设备的共享用户。管理通道依据设备归属和共享关系向获准的控制端提供地址及会话许可。控制端直连时与被控端验证授权证明，后续桌面会话由 Sunshine 和 Moonlight 直接传输。[账号 API](access-control.md) · [设备管理协议](client-management-v4.md) · [Handy Desk](https://github.com/isarmg/handy-desk)
