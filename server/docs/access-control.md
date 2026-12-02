# 账号 API

## 客户端账号

普通账号由管理员创建。桌面和移动客户端使用 `POST /device-management/v4/account/enroll` 验证账号凭据并绑定设备。之后，设备使用自己的 Bearer 凭据请求设备管理接口。[设备管理协议](client-management-v4.md)

## 管理员

| 方法与路径 | 用途 |
| --- | --- |
| `GET /api/v1/users` | 列出普通用户，每项含 `account_id`、`username` 和 RFC 3339 `created_at` |
| `POST /api/v1/users` | 提交 `username`、`password` 创建用户，返回用户记录 |
| `PUT /api/v1/users/{account_id}/password` | 提交新 `password`，重置普通用户密码，成功返回 204 |
| `DELETE /api/v1/users/{account_id}` | 删除用户并撤销其所属设备凭据和访问权限，成功返回 204 |

安装时创建的唯一管理员使用 `POST /api/v1/auth/login` 登录 Web 后台。用户管理接口需要管理员会话。写操作还要通过同源与 CSRF 检查，并写入审计。账号密码格式、管理员登录与自助设置见 [账号设置](account-settings.md)。

## 被控端共享

账号绑定的被控端使用自己的设备 Bearer 凭据管理当前设备的共享用户。

| 方法与路径 | 用途 |
| --- | --- |
| `GET /device-management/v4/sharing` | 读取获准访问当前被控端的共享用户邮箱列表 `users` |
| `PUT /device-management/v4/sharing/{username}` | 提交 `{"allowed":true}` 授权，提交 `{"allowed":false}` 撤销 |

被控端发布自己的 IP 或域名。设备归属与共享记录共同确定控制端的访问权限，服务端只向获准的控制端提供当前可达地址。撤销共享会更新会话许可，被控端据此关闭现有连接。[设备管理协议](client-management-v4.md)
