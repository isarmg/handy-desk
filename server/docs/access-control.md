# 账号 API

## 普通用户

| 方法与路径 | 用途 |
| --- | --- |
| `POST /api/v1/account/register` | 提交 `username`、`password` 注册账号 |
| `POST /api/v1/account/login` | 提交相同格式的凭据，返回 `username` 和会话 `token` |
| `GET /api/v1/account` | 使用 Bearer 令牌读取当前账号 |
| `POST /api/v1/account/logout` | 使用 Bearer 令牌注销当前会话 |

## 管理员

| 方法与路径 | 用途 |
| --- | --- |
| `GET /api/v1/users` | 列出普通用户，每项含 `account_id`、`username` 和 RFC 3339 `created_at` |
| `POST /api/v1/users` | 提交 `username`、`password` 创建用户，返回用户记录 |
| `DELETE /api/v1/users/{account_id}` | 删除用户并注销其会话，成功返回 204 |

管理员接口需要管理员会话。写操作还要通过同源与 CSRF 检查，并写入审计。账号密码格式、管理员登录与自助设置见 [账号设置](account-settings.md)。

## 被控端共享

账号绑定的被控端使用自己的设备 Bearer 凭据管理当前设备的共享用户。

| 方法与路径 | 用途 |
| --- | --- |
| `GET /device-management/v4/sharing` | 读取获准访问当前被控端的共享用户邮箱列表 `users` |
| `PUT /device-management/v4/sharing/{username}` | 提交 `{"allowed":true}` 授权，提交 `{"allowed":false}` 撤销 |

被控端发布自己的 IP 或域名。设备归属与共享记录共同确定控制端的访问权限，服务端只向获准的控制端提供当前可达地址。撤销共享会更新会话许可，被控端据此关闭现有连接。[设备管理协议](client-management-v4.md)
