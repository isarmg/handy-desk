# Sunshine 原生串流补丁

补丁基于 Sunshine `v2026.914.233613` 的 `63d35f702ee9e362e43263742981836ec0710384`，以及该提交锁定的 Simple-Web-Server `546895a93a29062bb178367b46c7afb72da9881e`。上游源文件及许可证随上游仓库取得。 [Sunshine](https://github.com/SunshineStream/Sunshine/tree/63d35f702ee9e362e43263742981836ec0710384) · [Simple-Web-Server](https://github.com/LizardByte-infrastructure/Simple-Web-Server/tree/546895a93a29062bb178367b46c7afb72da9881e)

在 XSCC 根目录运行以下命令。将 `sunshine` 参数设为检出到固定提交的源码目录。

```sh
sunshine=/path/to/sunshine
git -C "$sunshine" checkout --detach 63d35f702ee9e362e43263742981836ec0710384
git -C "$sunshine" submodule update --init third-party/Simple-Web-Server
git -C "$sunshine/third-party/Simple-Web-Server" apply --whitespace=error-all "$PWD/patches/sunshine/0001-simple-web-server-request-socket.patch"
git -C "$sunshine" apply --whitespace=error-all "$PWD/patches/sunshine/0002-bind-streams-to-verified-tls-peer.patch"
git -C "$sunshine" apply --whitespace=error-all "$PWD/patches/sunshine/0003-require-xscc-stream-lease.patch"
git -C "$sunshine" apply --whitespace=error-all "$PWD/patches/sunshine/0004-bind-pairing-to-certificate-digest.patch"
```

首个补丁允许请求读取所属连接。第二个补丁将 GameStream 启动、恢复和取消绑定到该连接经验证的客户证书。待激活会话保留配对状态引用。禁用或解除配对时，旧配对状态随即失效，已经排队的会话也会被清理。回归用例覆盖重新启用客户端后旧请求仍然失效，以及单个证书取消时保留其他证书的待激活会话。

第三个补丁在启动、恢复和待激活会话上要求有效的内存租约。回环 HTTPS 管理接口 `POST /api/xscc/lease` 使用 Basic 和 CSRF 校验。请求携带配对客户端的 `uuid` 和 `lease_ms`，后者在 `1` 至 `5000` 时续期，在 `0` 时立即撤销。租约过期后清理对应的活跃串流。

第四个补丁将 PIN 批准绑定到实际配对证书的 DER SHA-256。管理端读取待配对证书和已配对证书的指纹，再为认证连接指定的证书批准配对。XSCC 原生应用仍需把认证连接的设备授权接到配对和续期流程，再切换默认串流后端。 [原生串流接入](../../docs/architecture/streaming.md)
