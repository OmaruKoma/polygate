# QwenWork（千问办公）接入记录

本文记录 QwenWork 桌面客户端 2.3.3（Electron 38.8.6，2026-11-29 实测）的登录态、
换票与推理协议，以及 PolyGate `qwenwork` Provider 的实现边界。所有结论都标注来源：
**实测**（真实账号请求）、**静态**（解包/反编译结论）或**未验证**。

## 1. 数据文件

| 文件 | 位置 | 内容 |
| --- | --- | --- |
| `Local State` | `%APPDATA%\QwenWorkCN\` | `os_crypt.encrypted_key`：DPAPI 包裹的 32 字节 AES 密钥 |
| `auth-v2.dat` | 同上 | 整文件一个 `v10` 密文：`"v10" + nonce(12) + ciphertext + tag(16)`，AES-256-GCM |

解开后是 JSON（schemaVersion 3）：

```json
{
  "endpoints": {"authOrigin": "https://qwenwork.cn", "apiOrigin": "https://gateway.qwenwork.cn", ...},
  "token": "eyJhbGciOi…",
  "refreshToken": "ory_rt_…",
  "expiresAt": "2026-12-06T07:14:47.365Z",
  "refreshTokenExpiresAt": "2026-11-29T08:14:47.366Z",
  "user": {"id": "…", "name": "…", "email": "…", "planName": "个人免费版", …}
}
```

`tools/qwenwork-extract.js` 完成 DPAPI + AES-GCM 解密并输出
`{access_token, refresh_token, expires_at, refresh_expires_at, user, endpoints}`；
只读，不生成任何身份字段。

## 2. 令牌链

1. **OAuth access token**：JWT，`iss=qwenwork.cn`、`aud=oauth_app`、
   scope `openid offline_access qwen_work`，约 7 天。
2. **refresh token**：`ory_rt_…`，约 25 天。续期（实测）：
   `POST https://qwenwork.cn/oauth2/token`，
   `grant_type=refresh_token&refresh_token=…&client_id=qwenwork-desktop-app`，
   成功返回新的 `access_token`（可能同时返回新 refresh token）。
3. **MaaS token**：推理不用 OAuth 令牌（实测）。换票：
   `POST https://gateway.qwenwork.cn/api/desktop-sessions`
   （`Authorization: Bearer <access_token>`，body `{}`）→ **201**：

   ```json
   {"access_token": "…", "base_url": "https://api9.qwenwork.cn",
    "expires_at_ms": 1795945932464, "session_id": "…", "ttl_ms": 7200000}
   ```

   `expires_at_ms` 实测常早于 `now + ttl_ms`，网关以 `expires_at_ms` 为准，提前 5 分钟重换。
4. **业务 API**（Bearer access token）：`GET /api/v1/userinfo`、
   `GET /api/desktop/chat-modes`。

网关不发送设备指纹：`getMachineIdentityRequestFields`（machine_id / machine_token）
在换票与推理链路上都不被要求（实测）。

## 3. 模型目录

`GET https://gateway.qwenwork.cn/api/desktop/chat-modes` → `{"catalog": [ … ]}`，
每条关键字段：

| 字段 | 含义 |
| --- | --- |
| `key` | 上游模型 id（`qwen4-max`、`flash`、`deepseek-flash` …） |
| `format` | 线路协议：`anthropic/messages` 或 `openai/chat-completions` |
| `max_input_tokens` | 上下文窗口（前沿模型 1,000,000） |
| `is_vl` | 视觉模型标记 |
| `enable` | `false` 的条目不展示 |
| `i18n.display_name.zh/en` | 显示名 |

实测 14 个可用模型，MaaS 主机 `api9.qwenwork.cn` 上 `GET /v1/models` 返回 404，
目录只此一处。

## 4. 推理

两种方言共用同一个 MaaS token：

```text
Anthropic: POST {base_url}/v1/messages
  x-api-key: <maas token>
  anthropic-version: 2023-06-01
OpenAI:    POST {base_url}/v1/chat/completions
  Authorization: Bearer <maas token>
```

- Anthropic 侧返回 `thinking` / `text` / `tool_use` 块，SSE 为
  `message_start` → `content_block_*` → `message_delta`（带 usage）→ `message_stop`；
  `max_tokens` 必填。
- OpenAI 侧返回 `reasoning_content` 与 `tool_calls`，SSE 为标准 `data:` + `[DONE]`，
  `stream_options.include_usage` 可用。
- 实测：`qwen4-max`（Anthropic）与 `flash`（OpenAI）的文本、思维链、工具调用
  （含流式 `input_json_delta` 转发）都正常。

## 5. PolyGate 实现

| 环节 | 实现 |
| --- | --- |
| 凭据 | `{access_token, refresh_token, expires_at}`（ISO 时间也接受），`security::SecretBox` 加密存储 |
| 导入 | `POST /admin/api/auth/qwenwork/session`，先 `chat-modes` 只读探测，再落库；外部 id = `qwenwork:cn:<refresh token 哈希>`，重导轮换同一行 |
| 续期 | access token 过期时在内存中刷新；**新令牌只在进程内缓存**，重启后按存储的 refresh token 再刷；过期（约 25 天）需重新导入 |
| 换票 | 按凭据指纹缓存 MaaS token，`expires_at_ms - 5 min` 后重换 |
| 目录 | 启动发现 + `POST /admin/api/models/refresh`；每条模型按 `format` 绑定方言 |
| 对话 | 双方言 builder/parser；未知 id 缺省按 OpenAI 方言处理 |
| 额度 | `GET /api/v1/adapter/user/balance` → `data.balance`（credits，钱包合计）；无总额字段，`total = null` |

## 6. 错误映射

| 上游 | 网关 |
| --- | --- |
| 401 / 403 | `AuthExpired`（管理台会提示重导） |
| 402 | `QuotaExhausted` |
| 404 | `ModelUnavailable` |
| 429 | `RateLimited` |
| 5xx | `UpstreamServer` |
| 其他 4xx | `BadRequest` |

## 7. 实测矩阵（2026-11-29，真实账号）

| 能力 | 结果 |
| --- | --- |
| OAuth 导入 + `userinfo` 探测 | 通过 |
| 模型目录（14 个，1M 上下文） | 通过 |
| `qwen4-max` 非流式 / 流式 | 通过（含 thinking） |
| `flash` 非流式 / 流式 | 通过（含 reasoning_content） |
| 工具调用（两种方言，含流式参数分片） | 通过 |
| OAuth refresh grant | 结构已按客户端常量实现；本次 refresh token 在测试窗口内已过期，未在网关内实测 |
| 视觉（`is_vl`） | 未验证（目录标记存在，图片转发未实测） |
| 额度（balance 2551.4273 credits） | 通过 |
| 签到 | 未实现（`daily-credit-notice/claim` 路径未确认） |

> 说明：桌面端本地的 `127.0.0.1:59411` 代理按会话注入一次性令牌，不可外部复用；
> 网关直接走 MaaS 主机，不依赖本地代理。

## 6. 浏览器授权（不装客户端也能登录，0.2.111，2026-12-09）

桌面客户端的登录是**公开客户端 PKCE**：`client_id=qwenwork-desktop-app`
（discovery 里 `token_endpoint_auth_methods_supported` 含 `none`，无需 secret），
回调固定为 `http://127.0.0.1:<任意端口>/oauth/callback`。PolyGate 现在**自己跑这套流程**，
不再依赖 `auth-v2.dat` 或 `tools/qwenwork-extract.js`：

- `POST /admin/api/auth/qwenwork/start` → 生成 PKCE verifier/challenge 与 32 字节
  `state`，返回 `authorize_url`（`https://qwenwork.cn/oauth2/auth?…`）。
- 浏览器登录后停在 `http://127.0.0.1:<port>/oauth/callback?code=…&state=…`；网关不在
  这台机器上，所以把**地址栏链接粘回面板**（与 CodeArts 同构）：
  `POST /admin/api/auth/qwenwork/{flow_id}/complete {url}`。
- 网关校验 `state` 一致后，`POST /oauth2/auth/token`（先试 `/auth/oauth/token`，再回退
  `/oauth2/token`）用 `code_verifier` 换回 `access_token`/`refresh_token`，交给
  `persist_qwenwork_session` 落库；令牌绝不回显。

**回调白名单实测**（2026-12-09，live）：

| redirect_uri | 结果 |
| --- | --- |
| `http://127.0.0.1:45678/oauth/callback` | 302 `/biz/signin`（接受，任意端口） |
| `http://127.0.0.1:45678/x` | `invalid_request`（路径写死为 `/oauth/callback`） |
| `http://localhost:23534/oauth/callback` | `invalid_request`（host 必须是字面 `127.0.0.1`） |
| `https://evil.example.com/...` | `invalid_request`（非回环拒绝） |

`state` 短于 8 字符会被上游判 `invalid_state`，所以生成的 `state` 是 32 字节 base64url。

代码：`src/providers/qwenwork/login.rs`（begin / code_from_callback / exchange）、
`src/admin/auth/qwenwork.rs`（flow 生命周期，复用 `auth_flows` 单槽表）。
测试：登录模块 6 条、flow 1 条、`/admin/api` 端到端 2 条（真换票 + 真落库 + 不泄漏）。
