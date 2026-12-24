# Provider 接入规范（规划）

本文档描述每个上游 Provider 的接入边界、已验证事实、未验证项与允许的能力声明。
**原则：未用真实账号测试通过的 Provider 一律标记 `experimental` / `unavailable`，不得标记 `verified`。**

> M10 已按 Coding2API 源码重新盘点 8 个上游（含 OfficeAce/Kilo）并给出迁移判断，
> 见 `docs/PROVIDER_MIGRATION.md`；签到专项见 `docs/CHECKIN_RESEARCH.md`。
> 本文 §9/§13 的既有状态不因 M10 改变；冲突时以 M10 文档的证据与日期为准。

## 0. 状态定义

| 状态 | 含义 |
| --- | --- |
| `verified` | 真实账号实测通过：授权、模型发现、普通请求、流式、会话保持、额度、错误处理 |
| `experimental` | 依据公开源码/协议研究实现，仅部分验证或无真实凭据 |
| `unsupported` | 平台不支持或本项目不实现 |
| `unavailable` | 无法验证（无凭据/无访问/区域不可用） |
| `mock` | 本地确定性测试 Provider，不连接上游 |

## 1. Huawei CodeArts

- **工程边界**：CodeArts 只有一个 Provider。核心服务是 `codearts2api`（账号池、签名、网关），`codearttray` 是同一工程的 Windows 托盘前端，**不是独立 Provider**，也不单独计入能力矩阵。托盘对 `/api/ui/*` 的调用只作为管理 API 需求参考（见 `RESEARCH.md` §10.17）。
- **签到门控**：`/v1/ops/claim` + `/v1/ops/confirm` 属权益领取，只有 `checkin.claim_enabled = true` 的账号才会执行。
- **签到协议（Live Verified 2026-11-01，`newhuawei.trace`）**：`GET /v1/ops/delivery?channel=WEB`
  列出全部活动；每日签到是 `type = USER_LOGIN` 的那条（2026-11-01 为 `campaignId=34`，
  100 积分，`triggerMode: MANUAL_CLAIM`）。随后 `POST /v1/ops/claim`
  `{"campaignId":"34","idempotentKey":"claim_34_<ms>","channel":"WEB"}` 与
  `POST /v1/ops/confirm` `{"campaignId":"34"}`。**campaign id 会随活动周期变化**，必须从
  delivery 读取，不能写死（早期按参考实现硬编码 id 1 + `channel=IDE`，delivery 里根本没有该活动，
  于是所有账号都报 “activity is not available” 且从未真正领到积分）。
- **区域**：CN（`cn-north-4`）；国际站（`ap-southeast-1`）存在，但未验证，默认 `unavailable`。
- **基址**：`https://snap-access.cn-north-4.myhuaweicloud.com`
- **认证**：STS 临时 AK/SK + `security_token` + `refresh_token` + `client_id` + P-256 DPoP 私钥 + `domain_id`/`uid`。签名 `SDK-HMAC-SHA256`，头 `X-Security-Token`。refresh_token 一次性，刷新后必须原子替换。**刷新必须复用签发 refresh token 的 `client_id`**（登录默认 `codearts-snap`；用错 client 会得到终态 `invalid_grant`，表现为 STS 到期即掉线）。
- **模型发现**：`GET /v1/model/builtin`（`Agent-Type: PromptCenter`）给模型清单；长度/输出上限从
  `GET /v1/agent-center/agents/useragents` + `GET /v1/agent-center/agents/detail?agent_id=…`
  （`Agent-Type: AgentCenter`）的 `model_parameters` 合并，最多探测 6 个 agent，失败不影响清单。
- **推理**：`POST /api/v2/chat/completions`（OpenAI 形状，SSE），头 `x-auth-token`、`app-id: CodeAgent3.0`、`is_confidential: false`。
- **会话**：上游以 `x-ot-session-id` / `user-session-id` 头识别；本地 Go 参考实现存在 3 slot 上限。本项目按“每账号最大并发 + 上游会话上限”双重限制，不通过轮换突破。
- **额度**：`GET /snap-manager/v1/statistics/plugin`。同一响应有两种套餐口径，按账号的套餐自动识别：付费号取 `metrics[].name=="usageTotalPackageCredit"` 的 `package_credit_amount`/`package_credit_remain`（单位 `credits`）；体验版/教育/福利号取 `metrics[].name=="usageTokenChatMessages"` 的 `package_token_amount`(总额)/`usage_token_num`(已用)，剩余 = 总额 − 已用（单位 `tokens`），并保留 `package.*` 与 `model_metrics[]`。两者同时存在时积分优先；缺失总量一律 `unknown`，绝不用 0 代替。
- **错误分类**：401/403→AuthInvalid；402/14018→QuotaExhausted；1005→ChannelRestricted/Plan；11102→ModelNotFound；`APIG.0602`/`TM.00001041`/并发文本→RateLimited/Concurrency；HTTP 200 内嵌 `error_code` 必须解析。
- **当前状态**：`experimental`（凭据与刷新流程仅源码核对）。

## 2. Alibaba Qoder（CN / International）

- **区域独立配置**：CN 与 Intl 的 gateway / openapi 主机不同，账号与 Token 不假定互通。
- **基址**：CN `https://gateway.qoder.com.cn`、`https://openapi.qoder.com.cn`；Intl `https://api3.qoder.sh`、`https://openapi.qoder.sh`。
- **认证**：COSY 私有协议。随机 AES-128 密钥（CBC，key=IV）加密身份 JSON，RSA 包装为 `Cosy-Key`，`Authorization: Bearer COSY.<payload>.<sig>`；配套 `Cosy-User/Date/Version/Machineid/...`。不对“设备指纹伪造”做迁移；机器标识只能由用户提供静态值或留空。
- **模型发现**：`GET /algo/api/v2/model/list?Encode=1`（自定义编码）。
- **推理**：`POST /algo/api/v2/service/pro/sse/agent_chat_generation?FetchKeys=llm_model_result&AgentId=agent_common&Encode=1`；SSE 为普通 `data:` JSON，可能带内错误。
- **额度**：`GET /sash/api/v2/me/usage`，读取 `user_quota`/`add_on_quota`（total/remaining/expiresAt）；备选 `/api/v2/quota/usage`。
- **错误**：`110`/`10605`/`1210`/429→RateLimited；`105`/`TOKEN_EXPIRE`→AuthInvalid；402→QuotaExhausted；
  `[FAIL]node:<model>-node msg:Execution failed` → **ModelUnavailable**（模型专属节点失败，账号本身健康，
  不进入账号冷却，不影响同一账号的其他模型）。2026-11-01 实测 `qfmodel`（Qwen3.8-Flash，CN 与 Intl）
  三个请求全部返回该错误，`dfmodel` 同账号仍可用。
- **签到（CN / Intl 同一套 campaign API）**：`GET /sash/api/v1/me/campaigns` →
  `POST /sash/api/v1/me/campaigns/{campaignId}/claim`，两者都必须带 `cosy-clienttype: 10`；
  缺这个头时上游返回 **200 + `showCampaign:false` + 空 `campaigns`**（静默降级，不是“没有活动”）。
  **活动列表按账号下发**：没有每日签到的账号仍会收到全局订阅促销
  （`Untitledtest1.trace`，Intl 2026-11-01：`showCampaign:true`、`claimable:false`，
  `campaigns` 只有一条 `VIEW_DETAILS`/`CLAIMED`），因此“没有签到”表现为**非空列表中没有
  `CLAIM_BENEFIT`**，判为 Unsupported；空列表仍是降级/异常，可重试。
  `showCampaign` 是增长页功能开关（缺头即 false），**不是**账号活动标记。
  只领取 `actionType=CLAIM_BENEFIT && claimStatus=CLAIMABLE`；claim 响应 `replayed:true` 表示重复领取。
  Intl 抓包（`qoder-intel.trace`，桌面端 0.5.1，2026-11-01）：每日 100 credits，**10:00（UTC+8）刷新**，
  领取后 30 天有效；桌面端 claim 用空 body，`{}` 同样被接受。
- **Intl 需要原生设备身份（2026-11-05 实测）**：只带 `cosy-clienttype: 10` 时，两个 Intl 账号都只返回
  全局 `VIEW_DETAILS`，没有每日 `CLAIM_BENEFIT`；加上 Qoder 自带 `runtime-info` 输出的
  `machineToken` / `machineType`（`cosy-machinetoken` / `cosy-machinetype`）后立即出现
  100 credits 活动。自行派生的合成身份**无效**，而且会让 CN 的每日活动也消失。
  因此这两个值必须由运维从已安装的 Qoder 客户端取（见 `config.example.toml` 的
  `qoder.machine_token` / `qoder.machine_type`），网关不生成、不伪造。
- **中国移动联名（CN，`china_mobile` / `cmcc`）**：没有独立客户端，联名能力编在同一份
  Qoder CN 包内，靠「合作方方案 + 外部模型渠道」两级开关激活。授权走 openapi
  （`GET /api/v1/me/partner_plans?partner_codes=china_mobile`、
  `POST /api/v1/partner_plan/authorize`），由桌面端完成，网关**不自动授权**。
  资格：个人版 + 手机号登录；响应要求 `partner_code=china_mobile` 且
  `subscription_status ∈ {ACTIVE,INACTIVE}`。
  模型目录：CN 网关 `GET /algo/api/v2/model/list?Encode=1&outerProviders=cmcc`，
  返回的 key 带 `<provider>/<model>` 前缀（如 `cmcc/<model>`）；推理仍走
  `/algo/api/v2/service/pro/sse/agent_chat_generation`，但必须在
  `parameters.outerProvider` 回显同一前缀，否则上游报
  `get_model_policy model must use the outerProvider key prefix`；
  且不能与 `custom_model`（BYOK）并存。这类模型的计费走移动侧 Token 套餐，
  不是 Qoder credits（`/api/v2/quota/usage?outerProviders=cmcc` 提供
  用量/购买链接）。
  PolyGate：CN 目录请求先带 `outerProviders=cmcc`，账号未获授权/被拒时回退到普通
  目录，不会因联名不可用而丢模型；聊天按 key 前缀自动填 `outerProvider`。
- **当前状态**：`experimental`。COSY 实现工作量大，需完整签名/编码测试向量后才可发布为可用。

## 3. ByteDance TRAE（CN / International）

- **基址**：CN chat `https://trae-api-cn.mchost.guru`、pay/签到 `https://api.trae.cn`、oauth `https://api.trae.com.cn`；Intl chat `https://coresg-normal.trae.ai`、pay `https://growsg-normal.trae.ai`（Intl oauth 无源码证据）。模型目录 `/api/ide/v1/get_detail_param`；聊天 `/api/agent/v3/llm_utils_chat`。
- **认证**：`Authorization: Cloud-IDE-JWT <token>` + `X-Ide-Token` + `X-Cloudide-Token`，可选 `X-Uid` 与运维导入的 `X-Machine-Id`/`X-Device-Id`。官方 IDE 还会发送 `X-App-Id`、版本族、设备/OS 头与 `Trae/…` UA；本项目**不迁移**（客户端身份冒充），见 `docs/TRAE_MIGRATION.md` §13。
- **协议**：自有信封 `function=solo_work_lite` / `config_name` / `model` / `stream=true`；消息需改写（`developer`→`system`、content 数组化、`tool_calls[].function`→`function_call`、`tools.parameters` 字符串化）；SSE 为命名事件 `output` / `token_usage` / `done` / `error`（`[DONE]` 兜底）。
- **会话**：源码未发现稳定上游会话头或取消端点；连续性靠客户端消息历史。`native_session=false`、`cancellation=false`、`agent_task=false`。
- **额度（已实现，MockVerified）**：CN `POST /trae/api/v2/pay/ide_user_ent_usage`（`{}`）逐包汇总，单位 credits，保留逐包到期阶梯，未知保持 `Unknown`（从不写 0）；Intl `POST /trae/api/v1/pay/ide_user_pay_status` 只报订阅计划，数值全部 `null`。
- **签到（已实现，CN，默认不领取）**：`/trae/api/v2/ug/checkin_credits/status|claim`；设备号必须是运维提供的 16 位数字，缺失即 `Unsupported` 且零请求；claim 需 `checkin.claim_enabled=true`，成功后回查 `checked_in` 与 credits 增量。不生成设备号。
- **登录/刷新（3.4.x 流程，MockVerified）**：授权 URL `client_id=ono9krqynydwx5`、`auth_from=trae`、`plugin_version=2.3.119685`、`x_app_version=3.4.38`、PKCE S256、`doubao_passport=1&loginScope=toc&channel_name=common`，回调 `auth_callback_url=http://127.0.0.1:<port>/authorize`；3.4.x 授权页落到回调带 `authCodeInfo`（`AuthCode`）+ `loginTraceID`（每次登录随机 UUID），旧 `refreshToken` 回调仍兼容解析。换票走 `POST api.trae.cn/trae/api/v3/oauth/ExchangeToken`（`ClientID` + `AuthCode` + `CodeVerifier` + `DeviceInfo` + `IDEVersion`），`DeviceInfo` 带机器/设备号与 P-256 `DevicePublicKey`；该密钥对与 verifier 随授权流加密保存并写入凭据。刷新用同端点 + `DeviceProof`（ES256 签 6 行内容（`POST`、`/trae/api/v3/oauth/ExchangeToken`、`ClientID`、`RefreshToken`、`timestamp`、`nonce`，以 `
` 连接））；无设备密钥的旧凭据回退到 `api.trae.com.cn/cloudide/api/v3/trae/oauth/ExchangeToken` 无签名刷新。提前 300 s、跨进程 60 s 租约、revision CAS、401 后强制刷新一次重试；Intl 登录 `Unsupported`，可用导入凭据的 `apiHost` 刷新。
- **错误**：`401` AuthExpired；`402`/`14018`/`4008` 额度；`1005` 权益/渠道；`11102` 账号受限；`404` 软限流；`429` 限流（`6004` 模型不可用）；`400` 请求无效；流内错误码同表。
- **管理台**：`/admin/api/auth/trae/*` 支持 start / status / complete / cancel；machineId/deviceId 可选（留空本次登录生成 hex32 对并随凭据保存），回调页落在 `http://127.0.0.1:<端口>/authorize`（网关同路由回粘贴提示页，不回显/不落库 token），把地址栏链接粘贴回面板完成绑定。
- **当前状态**：`experimental`。M14-D 协议核心 + M14-E 认证刷新/额度/CN 签到/管理台均已实现，全部 **MockVerified**，**无真实账号、未发真实请求**。协议与差异见 **`docs/TRAE_MIGRATION.md`**，执行记录见 `PROGRESS.md` §38/§39 与 `docs/MIGRATION_MATRIX.md` §10/§11。

## 4. Tencent WorkBuddy（CN / International）

- **基址**：CN `https://copilot.tencent.com`（计费 `https://www.codebuddy.cn`）；Intl `https://www.workbuddy.ai`。`workbuddy.ai` 与 `codebuddy.ai` Token **不可互换**。
- **认证**：`Authorization: Bearer` + `X-User-Id` + `X-Enterprise-Id` + `X-Tenant-Id` + `X-Domain`；UA/`X-Product`/会话头族。凭据包含 access/refresh token、uid、enterpriseId、domain、expiresAt。
- **模型**：CN `GET /v2/enterprises/{personal|eid}/models`；Intl `GET /v3/config`（仅桌面 UA）。
- **推理**：`POST /v2/chat/completions`（OpenAI 形状，上游实际偏流式；非流式由网关聚合）。
  **思考开关**：上游只认扁平 `reasoning_effort` 与 `thinking:{"type":"disabled"}`；两者都不带时由模型默认决定，
  部分模型会把思维链写进可见 `content`（`WORKBUDDY_MIGRATION.md` §5；参考 `workbuddy2api/upstream_compat.py`）。
  网关按调用方意图翻译（2026-11-01）：显式档位原样小写透传；`off/none/disabled/false/0`
  改写成 `thinking.disabled`（上游对 `off` 报 `11150`，`none` 反而开启）；`enable_thinking=true`
  且无档位时取参考实现的偏好档 `high`；调用方未表态则两个字段都不发。
- **刷新**：`POST /v2/plugin/auth/token/refresh`（`X-Refresh-Token` + `X-Auth-Refresh-Source: plugin`）。加密来源（`$wbEncrypted`）只读，不回写。reference 语义：refresh token 轮换时先持久化再使用；轮换后写库失败不得当作成功。
- **设备码授权**：`POST /v2/plugin/auth/state?platform=CLI` → 官方 `authUrl` + `state`；`GET /v2/plugin/auth/token?state=`（`11217` 等待）→ `GET /v2/plugin/login/account?state=`（`12151` 等待）。上游不提供单独的短用户码，界面只展示真实 URL。
- **额度**：`POST /v2/billing/meter/get-user-resource`；月度包 `CycleCapacity*`、一次性包 `Capacity*`，`*Precise` 优先；单位 credits，**不得**当 token 换算；无有效包保持 `null`。
- **签到（仅 CN）**：`POST /v2/billing/meter/checkin-activity-status`（只读）与 `POST /v2/billing/meter/daily-checkin`。`1001`/`10001`/“已签到”归一为已签到；claim 只在 `checkin.claim_enabled = true` 时发送。Intl 明确 `Unsupported`。
- **错误分类（必须区分）**：
  - 登录态失效：`401`、`12153`、“Offline user session not found” → AuthExpired（可先刷新一次），刷新失败则 AuthInvalid（标记账号，不换号）。
  - 账号/授权：`11140`、`11142`、`14015`、`14016`、`14017` → AuthInvalid/AccountDisabled/ChannelRestricted。
  - 额度：`402`、`412`、`14001`、`14012-14014`、`14018`、`14019` → QuotaExhausted。
  - 限流：`6000-6007`、`6020-6022`、`14003` → RateLimited（账号级/队列级）。
  - 模型级：`6004`/`6008` → 该账号该模型冷却，不是账号失效；`11102`/`11158` → 模型对当前用户类型
    不可用（`model [...] is not allowed for user type [personal_free_user]`，无权限/未订阅），
    归一为 ModelUnavailable，不冷却整账号。
  - 渠道：`11128` → 请求级（渠道/提示词风控，语义未定），不得转成普通 429，也不得自动改写提示词。
    Intl 实测还有一种来源：首条消息不是 `system` 时同样返回 `11128`
    （`first message is not system prompt`），并且会**掩盖真实的 11158 权限错误**——
    排查模型权限时先补 system 再看第二个错误码。
    该文案变体只取决于请求形状，网关按 `BadRequest` 处理：账号**不进入冷却**，请求按
    目标回退继续尝试（0.2.16）。其余 `11128`（如 unapproved channel）仍是上游错误。
  - M14-A 修正：本节旧文本曾把 `402`、`3004` 列入“会话失效”，并把 `12153` 当作 SessionInvalid。`402`/`412` 实为 credits 用尽（`dsh` 与 Coding2API 一致）；`3004` 仅见于一张编码损坏的错误表，已撤回。
- **设备令牌**：`X-Device-Token` 由腾讯 Turing Shield SDK 生成。本项目**不实现**该 SDK、不伪造设备指纹；仅在运维显式提供静态头时透传，否则功能可能被上游降级/拒绝，状态保持 `experimental`。
- **当前状态**：`experimental`。M14-B 已实现原生 Rust 核心（凭据读取、模型发现、非流式/SSE、工具调用、错误归一化、CN/Intl 隔离）；M14-C 补齐刷新生命周期、设备码授权、额度与 CN 签到。全部为 **MockVerified**，**无真实账号、未发真实请求**。协议、架构适配、CN/Intl 矩阵与诚实头探针见 **`docs/WORKBUDDY_MIGRATION.md`**，执行记录见 `PROGRESS.md` §37 与 `docs/MIGRATION_MATRIX.md` §9。

## 5. Tencent CodeBuddy（CN / International）— 已移除

> **2026-10-29：CodeBuddy 已从本项目范围移除。** `ProviderKind::Codebuddy` 枚举、
> 管理台子导航与产品文档中的计划均已删除；本节仅保留历史协议研究，不得据此实现。

- **基址**：CN `https://copilot.tencent.com`；Intl `https://www.codebuddy.ai`。
- **认证/协议**：与 WorkBuddy 同源，Bearer + 企业/域头，`POST /v2/chat/completions`；模型与额度端点同族。
- **与 WorkBuddy 的关系**：可能共享企业积分。默认**不共享**；只有同一 `Quota Group` 且运维确认“同一余额池”时，聚合才按 `shared=true` 去重（取最新余额而非求和）。
- **错误**：`1005` 套餐、`6004` 模型限流、`11102` 模型不可用、`11140` 风控/账号限制。
- **当前状态**：`experimental`。

## 6. ZCode（明确排除 / Explicitly Excluded）

- **状态**：2026-10-29 起从 PolyGate 支持范围中移除。不实现 `ZCodeProvider`，不迁移 `zcode2api` 的任何功能，不注册、不出现在模型列表、不提供配置或管理界面。
- **原因**：参考仓库为 AGPL-3.0（禁止复制），其可用性依赖第三方验证码参数与设备指纹，与本项目边界冲突；且不在当前必需 Provider 列表内。
- **残留资料**：`docs/RESEARCH.md` §12 与 `.refs/liu5269_zcode2api` 仅作为历史审计记录保留，**不得据此实现或重新纳入**。

## 6.5 ByteDance Doubao（豆包 / DoubaoWork，CN）

- **证据**：`docs/DOUBAO_MIGRATION.md`，来源是 Apache-2.0 参考网关
  `2951461586/Doubao2API`（只取协议事实，未复制代码）＋ 2026-11-13 对真实上游的探测。
- **入口**：`POST https://www.doubao.com/chat/completion`，只有流式（SSE）。
- **鉴权**：登录 Cookie（`sessionid` / `sid_guard` / `ttwid` / `odin_tt`）＋
  `x-tt-passport-csrf-token`（取自 `passport_csrf_token`）。
- **设备身份（关键边界）**：`device_id` / `web_id` / `fp` 是**上游风控必需项**。实测：
  只带会话 Cookie、不带设备参数 → `710022004 rate limited` + `shark_admin` 滑动验证；
  带桌面端自己的三件套 → 正常。因此本 Provider **只接受导入的设备参数，绝不生成**，
  缺失时在本地直接报 `AuthInvalid`，不发请求。
- **不伪装客户端**：实测 `Origin`、`Referer`、浏览器 UA 均可省略，故一律不带，UA 用
  `polygate/<version>`。
- **模型**：对话泳道上游不按模型名路由，只有 `need_deep_think` 三档（0/1/3）。对外暴露
  `doubao` / `doubao-think` / `doubao-expert`；未知模型名回落到快速档（与上游一致）。
  **豆包工作（实验性）**：桌面端「工作」菜单里的第三方模型走同一条 `/chat/completion`
  的另一条泳道（`need_deep_think=10001` + `agent_mode=1` + `model_config.model_item_key`），
  对外暴露 `doubao-deepseek-v4.1-flash` / `doubao-glm-5.3` / `doubao-glm-5.3-flash` /
  `doubao-kimi-k3-pro` / `doubao-kimi-k3-pro-highspeed`。名单是按账号菜单抓包硬编码的，
  key 随灰度变化，非法 key 上游静默回落默认模型且**不会报错**，因此这些 id 一律标注 `实验性`。
- **响应**：私有补丁流。`SSE_ACK` 会话 id；`block_type=10040` 第 1 个容器开启思维链、
  第 2 个起是正文；`{"text": ...}` 紧凑增量按当前阶段归属；`STREAM_ERROR` /
  `error_code` 转成流内错误（`710022004` → `RateLimited`）。响应里的 `model_id` 恒为
  agent 编号、`mode_downgrade_reason` 对伪造 key 也是 `success`，**响应体无法判断后端模型**；
  工作泳道的自我认知固定是「豆包」（官方客户端选 DeepSeek 后同样如此）。
- **用量**：上游不返回 token 数，`usage` 保持 `null`。额度走
  `POST /alice/commerce/sale/subscription/quota/summary/`（`{"product_line":"doubao"}`，
  无需 `a_bogus`）：有额度时取 `window_limit_section.window_limit_groups[0]`；
  没有数值（免费账号 `hasActiveSubscription:false`）保持 `unknown`，不写 0、不估算。
- **不支持**：工具调用（无 tool surface）、图片/文件（上游只认自家资源中心 `uri`，
  转存链路未实现）、会话续接、取消、签到。
- **状态**：Provider `experimental` —— 对话（流式/非流式）、三档、思维链、额度汇总均已用
  真实登录态在路由器上端到端实测；**豆包工作的五个第三方模型为实验性**：可用性取决于账号
  菜单是否下发对应 key，网关无法校验。图片与工具明确不支持。

## 6.6 China Telecom TeleAgent（星辰超级智能体，CN）

- **证据**：`docs/TELEAGENT_MIGRATION.md`，来自桌面端 3.1.0 的 `app.asar` 明文、Go 引擎
  IDA 反编译与 `llm_tap` 抓包（2026-11-18），并已对真实上游端到端实测（2026-11-19）。
- **入口**：`POST https://agent.teleai.com.cn/superCowork/sapi/api/v1/chat/completions`，
  OpenAI 协议 + 电信自研 `X-SA-*` 签名。
- **鉴权**：产品常量 `Authorization: Bearer sk-uvptyXtdMUmf1iuokBw7`（**3.1.1 轮换**，
  旧 `sk-qvp4m6h9g20uM6PgYP7E` 在不带签名时会触发 `40105 疑似攻击`）＋ 账号令牌
  `X-Token: <tenant>:<JWT>`（约 7 天）＋（可选）两段 HMAC-SHA256 请求签名（`X-SA-*`）。
  签名 key 是 JWT 第三段，body 必须对**实际发送字节**取哈希。
- **3.1.1 客户端不再发 HMAC**：新客户端只用明文头 `X-Token` + `X-SuperAgent-*` +
  `X-Route-Target: ops-gateway` + 新 key 即过安全层（实测到 `40109`，非 `40101`）；
  网关保留签名无害（旧签名形状上游仍接受），但 key 必须用新值。详见
  `docs/TELEAGENT_MIGRATION.md` §3.1。
- **设备身份**：`deviceId` / `installId` 从客户端 `device-meta.json` 导入；实测上游不校验
  （任意 UUID 都能过），网关既不生成也不伪造。
- **模型**：`GET /model-options` 实时发现，实测 `chat-pro` / `chat-flagship` / `chat-flash`。
  `context_limit` 上游恒为 `null`，只有 `chat-pro` 用文档值（400k / 64k）；操作者可用 provider 选项 `model.context` / `model.max_output` 覆盖（仅用于展示与
  请求预算，上游并不回报），例如桌面端把上下文调成 1M 时设 `"model.context" = "1000000"`。
- **额度**：`GET /superCowork/sapi/user/portal/companyStore/userCenter` 的
  `current_points_balance`（字符串）→ credits；无总额字段，`total = null`，不估算。
- **签到**：福利社每日 100 积分。`GET /companyStore/v3/checkDayTask` 读卡片状态
  （`action_status` 为 `incomplete` / `completed`），
  `GET /companyStore/checkTask?type=daily_login` 领取（实测余额 +100、卡片转 completed），
  幂等；一次性礼包按 `task_code` best-effort 领取。领取由 provider 选项
  `checkin.claim_enabled` 显式开启，未开启时只做只读探测。
- **不支持**：视觉（目录无视觉模型）、会话续接、取消。
- **状态**：`experimental` —— 授权探测、模型目录、对话（流式/非流式）、额度、签到均已用
  真实账号实测；工具调用按 OpenAI 协议透传，未用真实账号验证。

## 6.7 QwenWork（千问办公，CN）

- **证据**：`docs/QWENWORK_MIGRATION.md`，来自桌面端 2.3.3 的 Electron 产物与
  `auth-v2.dat`（safeStorage v10 + DPAPI）解密（2026-11-29），并已用真实账号端到端实测。
- **鉴权**：OAuth（realm `qwenwork.cn`，client `qwenwork-desktop-app`）。导入
  `auth-v2.dat` 里的 access JWT（约 7 天）与 `ory_rt_…` refresh（约 25 天）；
  访问令牌过期时网关用 `POST https://qwenwork.cn/oauth2/token`（refresh grant）在内存中续期，
  但只有重新导入才会把新令牌写回数据库。
- **换票**：推理不用 OAuth 令牌。`POST https://gateway.qwenwork.cn/api/desktop-sessions`
  （Bearer，body `{}`）返回 201 与短时 `access_token` + `base_url`（实测
  `https://api9.qwenwork.cn`，`expires_at_ms` 约 40 分钟～2 小时）；网关按凭据指纹缓存，
  到期前 5 分钟重换。
- **模型**：`GET /api/desktop/chat-modes`（唯一目录，MaaS 主机无 `/v1/models`）。每条声明
  `format`（`anthropic/messages` 或 `openai/chat-completions`）、`max_input_tokens`
  （前沿模型 1M）、`is_vl` 与中英显示名。实测 14 个可用模型。对话按 `format` 选择
  Anthropic `/v1/messages` 或 OpenAI `/v1/chat/completions`。
- **对话**：两种方言都支持思维链（Anthropic `thinking` / OpenAI `reasoning_content`）、
  工具调用与 SSE；`max_tokens` 在 Anthropic 方言下必填，缺省 4096。
- **额度**：`GET /api/v1/adapter/user/balance`（Bearer）的 `data.balance`
  （钱包合计，实测 2551.4273 credits）→ `remaining`，单位 credits；上游不报总额，
  `total` 保持 `null`，未知不写 0。
- **不支持**：视觉（目录 `is_vl` 已展示，图片转发未实测）、原生会话、取消、签到。
- **状态**：`experimental` —— 授权探测、模型目录、两种方言的对话（流式/非流式）与工具调用
  均已用真实账号实测（2026-11-29）；额度与视觉未验证。

## 6.8 Baidu DuMate（百度 DuMate / qianfan-desktop，CN）

- **证据**：qianfan-desktop-app 1.0.100.585 逆向 + 云端真实 bearer 实测
  2026-12-05。桌面端把模型请求转发到公有云，网关直接访问同一端点，不依赖
  本机客户端。
- **端点是标准 OpenAI 兼容**：`POST /gateway/apis/v1/chat/completions`、
  `GET /gateway/apis/v1/models`（55 个模型），`https://dumate-svc.baidu.com`。
- **鉴权**：`Authorization: Bearer <uuid>`（personal gateway bearer，约 18 h），
  由控制台 Cookie 会话换取；随行头 `X-Dumate-Account-Id`、`X-Dumate-Device-Id`、
  `X-Dumate-Prd-Source: personal`（`prd-source` 恒发；`device-id` 有则发，`gpt-*`
  模型**必需**它，否则 400）。
- **可自动续（2026-12-06）**：真正短期的是 bearer，控制台 Cookie（BDUSS/STOKEN/
  PTOKEN）有效期很长（实测 2028），而 `GET /api/dumate/app/token/get` 可随时用它
  重换 bearer，且到期前返回同一 token（幂等）。所以只要种子带 `console_cookie`，
  网关在 bearer 临近过期（30 分钟 skew）时**自动重换并用 CAS 持久化**，不必每天重导；
  `tools/dumate-extract.js` 每次都导出 cookie。没有 cookie 时才在过期时报
  `AuthExpired`，需手工重导。**换令牌无轮换、无单链**，桌面端与网关可同时持有。
- **工具与视觉**：`tool_calls` 是真实下发（与已移除的 Comate autowork
  协议不同）；流式 SSE。视觉从目录 `modalities.input` 是否含 `image` 判定。
- **额度**：推理域名没有余额接口，积分在百度控制台：
  `GET https://console.bce.baidu.com/api/dumate/points/quota_overview`
  （控制台 Cookie；`result.totalPoints` 是未过期发放总量、`usedPoints` 是
  累计消耗），剩余 = `totalPoints - usedPoints`，单位 credits。没有
  `console_cookie` 时 `quota` 返回 unknown（数值 `null`），不写 0。
  `import-dumate` / 管理台导入会立即拉取一次并写入快照。
- **种子提取（实测）**：桌面客户端不把 bearer 落盘，但把换取它所需的一切都存了：
  `%APPDATA%\qianfan-desktop-app\auth.json`（`accountProfiles[]` 的
  `bceAccountId` + `encryptedCookies`，AES-256-GCM，密钥在同目录 `.cookie-key`）。
  `tools/dumate-extract.js` 解密该 Cookie，拿去 `GET
  https://console.bce.baidu.com/api/dumate/app/token/get` 换回 live bearer
  （`result.token` + `expired_at`），每个已登录档案输出一份 `key=value` 种子
  （`access_token` / `account_id` / `console_cookie` / `expires_at`）。
  `--profile` 单选、`--no-token` 只导 Cookie。种子含明文，`.gitignore` 已排除，
  导入后应删除。
- **每日签到（+500 分）**：
  `GET /api/dumate/points/loginBonusInfo` 查询 `hasIssued`，
  `POST /api/dumate/points/loginBonus`（body `{}`）领取。鉴权是控制台 Cookie，
  要求含 `bce-user-info`；写请求的 `csrftoken` 头等于该 Cookie 的值（去引号，
  自造 token 会被拒）。同日重复 POST 返回 `result:true` 但不重复发分。
  该领取是写操作，默认关闭，需设 `checkin.claim_enabled = "true"`。
  抽奖不做：`/draw` 与 `/task/complete` 依赖客户端风控令牌 `riskContext.jt`。
- **限流（2026-12-06 复测修订）**：上游限流按**模型**计，不止 deepseek；同一账号在
  glm-53 被 429 期间，deepseek/kimi/glm-5/qwen4-max 仍 200。响应头
  `Guard-Retry-After-Ms` 的 429 是`user_rate_limit_exceeded`（「用户级限流」），
  实测可从单次调用即返回（如 `retry-after: 24177` ≈ 6.7 h），与积分无关，换 bearer
  不解除；另有整号级 429 / 同 IP 多号一起被限的历史观测（约 8–9 h，最高 ~31.4M ms）。
  适配器把该头（或标准 `Retry-After`）写入 `GatewayError.retry_after`；调度器对
  **DuMate** 目标以 upstream model 为键冷却（`scheduler.model_cooldown`），
  不冷却整号（0.2.90/0.2.91，见 §143）。其他 provider 只有通用 `Retry-After`、
  语义未证，仍按账号级冷却。
- **不是「连续打 N 次才冷却」**：glm-5 秒级连发 20 次全 200（本地无次数阈值）；
  冷却由上游按模型累计用量判定，本地只负责把被标记的模型挂起并跳过选号。
- **端点与 Comate 不同**：DuMate 走公有云标准 OpenAI
  （`https://dumate-svc.baidu.com/gateway/apis/v1/chat/completions`，标准
  `tool_calls`）；Comate 走自家 agent 协议（`*.baidu-int.com` 内网 oneapi 与
  autowork SSE，工具为服务端 `TOOL` 事件）。二者只共用百度积分账。
- **状态**：`verified` —— 模型目录、流式/非流式对话、真实工具调用、积分额度
  均已用真实 bearer/Cookie 端到端实测（2026-12-05）；签到沿用 2026-12-04 的
  同一积分账接口实测记录，随后由 DuMate 凭据驱动（mock 端到端测试覆盖）。
- **已移除 Comate（2026-12-05）**：Comate autowork 协议没有 `tools` 字段，
  客户端声明的工具上游会忽略，只能答文本或 502；官方扩展源码
  `extensions/baiducomate.comate/dist/comate-engine/server.js` 可证。
  DuMate 共用同一本积分账且工具调用为真，故删除 Comate provider / 导入入口，
  DuMate 接管积分、签到与模型路由。

## 6.9 China Mobile Lingxi（中国移动灵犀AI助手，CN）

- **证据**：协议面 2026-12-05 由桌面客户端 1.12.0 登录态实测整理（云端直连，
  不依赖桌面进程运行，也不需要本地 18100 网关）；适配器已按此实现并通过
  mock 端到端测试。
- **端点**（同一主机 `https://ai.soho.komect.com`）：
  - 推理 `POST /ai/llm/gw/v1/chat/completions`（OpenAI 兼容）；
  - 目录 `POST /ai/llm/gw/v1/models/getAvailableModels`；
  - 刷新 `POST /ai/llm/agent/user/agentRefreshToken`；
  - 余额 `POST /ai/llm/agent/user/getTokenBalance`；
  - 用户 `POST /ai/llm/agent/user/getUserInfo`。
  请求头只需 `Authorization: Bearer <access>` 与 `Content-Type`；**不需要**
  X-SOHO 签名、X-Client-Id、x-instance-uid（那组头只用于升级/终端检查）。
- **凭据**：桌面 SSO 登录产出的 `v2_agent_<uuid>` access/refresh 对。
  **单链**：每次刷新同时轮换 access 与 refresh，旧对立即作废。access TTL≈2 h，
  refresh TTL≈48 h（epoch 秒）。短信登录（`agentSmsLogin`）产出的 token 没有
  模型通道，对话一律 `model_not_supported`，不能当种子。
- **刷新语义**：`POST agentRefreshToken {"refresh_token": …}` → 新的
  `access_token`/`access_token_expires_at`/`refresh_token`/`refresh_token_expires_at`。
  失败以 **HTTP 200 + body code** 返回：`1018`（refresh 过期）、`1014`
  （短信码过期）视为整链死亡（`AuthExpired`）。适配器在过期前 600 s 刷新，
  加进程内锁 + 跨进程 lease + revision CAS 原子持久化；拿到 lease 失败时轮询
  其他进程写入的结果，绝不对同一 refresh token 二次刷新。桌面端与网关只能
  一方持有链：桌面重新登录会顶掉网关的对，需重新导入。
- **模型**：`ydy-glm-5.4/5.3/5.3-flash/5.2/5.1`、`ydy-deepseek-v4-pro`/
  `ydy-deepseek-v4.1-flash`、`ydy-kimi-K3/k27-code/k2.6`、`ydy-minimax-m3/m2.5`、
  `ydy-qwen3.7-max/3.7-plus/3.6-plus`、`auto-cost`/`auto-balanced`/`auto-quality`、
  `ydy-hy3`。每个模型带 `compute_credit_ratio`、上下文窗口、`supports_images`
  与 thinking 配置，从目录接口读取，不硬编码。`auto-balanced` 实测路由到
  `deepseek-v4.1-flash-1017`。
- **请求/响应**：OpenAI 兼容；`model` 用 `ydy-*` 原名。流式是标准 SSE
  （`delta.reasoning_content` + `delta.content`，`data: [DONE]` 结束），响应带
  `usage`（含 `reasoning_tokens`）。`max_tokens` 要给足——实测 128 会被推理
  吃光导致 content 为空，2048 正常。错误：`401` → `AuthExpired`；
  `400 model_not_supported` → `ModelUnavailable`（不判死账号）；`500`/
  code `5006`/`5007` → `UpstreamServer`（瞬时）。
- **额度**：`getTokenBalance` 的 `compute_credit`（算力豆）就是可消费余额
  （与 Suanlidou 订单中心同一本账）；`token` 是记账计数，不映射。平台不报
  购买总量，`total` 为 `None`，缺失时 remaining 保持 `unknown`（`null`）。
  账单客户端名固定显示「灵犀AI助手」，服务端归属，请求字段改不了。
- **quirk**：DeepSeek 偶发把 `<ds_safety>…</ds_safety>` 文本混进 content；
  当前适配器原样透传，不做过滤。
- **每日签到（算力豆）**：活动「AI每日畅想计划」（`campaign_id=8`，
  2026-11-01 ~ 12-31）每手机号每日一次 +200 算力豆（约 200 万 token），31 天有效。
  `POST /ai/llm/order-center/public/client/v1/marketing-campaigns/claim`
  body `{"campaign_id":8}`，纯云端、Bearer、不需要客户端/18100。
  `code:0` 且 `data.message` 含「领取成功」/带 `claim_no` → 本轮领取成功；
  含「该手机号已领取」→ 当日已领（幂等）；`code:1011` → 参数错；
  `3xxx` → token 类（按 AuthInvalid 处理）。**没有 per-user 状态接口**，
  执行器 `check_status` 返回 `Unknown`，由 claim 自身的幂等响应结算。写操作，
  默认关闭，需 `checkin.claim_enabled = "true"`。多账号天然支持：每个账号是一行
  独立凭据、独立刷新链，签到引擎在一次 claim 前先经 `AuthRefreshHook` 刷新并
  持久化该账号的链，再逐个 claim，互不影响。
- **状态**：`experimental` —— 协议面来自真实登录态，适配器已实现刷新链、目录、
  对话（流式/非流式）、工具调用帧、额度、错误分类与每日签到（mock 端到端 +
  真实账号签到接口已人工实测）；尚未用真实链在网关内跑完整套网关侧端到端
  （真实刷新轮换、工具、超长上下文、连续刷新 >48 h 的稳定性待实测）。
  达到 §13.4 条件后才可升 `verified`。

## 6.10 SenseTime Raccoon（商汤小浣熊，CN）

- **证据**：协议面 2026-12-05 取自 MIT 参考实现 `RobbsLuo/Coding2API`
  （`src/provider/raccoon/`），并与本机官方 Electron 客户端
  `C:\Program Files\@raccoonoffice-desktop`（`resources/app.asar`）grep 出的
  真实接口逐条对齐（`/api/web/llm/v2/chat/completions`、`.../model_catalog`、
  `/api/web/auth/v1/{refresh,user_info,devices_current_heartbeat}`、
  `/api/web/desktop/v1/login/points/grant`）。只吸收协议事实，未复制参考代码。
- **端点是标准 OpenAI 兼容**（网页同源 `https://xiaohuanxiong.com`）：
  `POST /api/web/llm/v2/chat/completions`、`GET /api/web/llm/v2/model_catalog`
  （`data.categories[].models[]`，条目 `name` 即上游模型 id）。流式 SSE、
  `tool_calls`、`role=tool` 回传、`include_usage` 均可用。
- **鉴权（0.2.118 起支持自动续期）**：`Authorization: Bearer`，两种来源：
  1) 桌面端授权（浏览器授权页换回）返回 **access/refresh 配对**，网关保存配对，
     在临期前 6h 单飞续期（每账号一把内存锁 + 存储层 CAS + 跨进程 lease），
     续期结果原子写回；若续期返回的有效期不足 5 分钟，判定 IAM 会话到达约
     30 天上限，记 `session_capped` 标记并要求重新登录（避免续期风暴）；
     续期返回 uid 与账号不一致则拒写并报错。
  2) 只贴 `xhx_token`（浏览器会话 JWT，约 30 天，无刷新令牌）则按只读令牌
     使用，过期返回 `AuthExpired`，需网页重新登录后重贴。
  `/api/web/auth/v1/iam/confirm`（`200901`）在 `user_info` 探测链里自动补做一次。
  导入宽容：裸 JWT / `{"access_token":…}` / `{"token":…}` / 整段 Cookie /
  `{"access_token","refresh_token","expires_at"}` 均可，`uid`（JWT `sub`）与
  `exp` 从未验签的 claims 解析，仅用于账号标签与到期提示。
  身份 `raccoon:cn:<uid>`，同 uid 重导入就地更新，不产生重复行（避免被当作两号
  并发、绕过账号节流）。
- **客户端身份（0.2.118 关键修正）**：所有请求（目录/额度/聊天/心跳）统一携带
  桌面客户端身份：`x-client-name: @raccoon/office-desktop`、
  `x-client-platform: desktop-windows-x64`、`x-client-version: v1.1.0`、
  `x-client-channel: official`，UA 为
  `RaccoonDesktop/1.1.0 Chrome/130.0.6723.118 Electron/33.2.0` 的 Chromium 串。
  原因：上游风控把「UA/头族不像官方客户端」的会话在产生流量后判 `200109`——
  此前用 `AsyncOpenAI/Python` UA 的账号正是这样被临时限制。UA/版本可用 provider
  选项 `raccoon.user_agent` / `raccoon.client_version` 覆盖，客户端升级无需重编译。
- **设备头（关键，2026-12-06 修正）**：聊天请求必须带 `x-client-device-id` 等
  浏览器头族。上游把会话绑定到一台设备；**绑定了设备却拿陌生设备/会话调模型
  正是风控 `200109`（非官方客户端访问）要抓的形态**。所以设备 id 必须用该账号
  在**上游真实绑定的那台**：导入时只读探一次
  `GET /api/web/auth/v1/user_info`，取 `data.trusted_device.device_id`
  （形如 `dev<hex16>-<uuid>`）存进凭据，之后聊天就用它。只有探测失败、账号
  尚未绑定任何设备时，才回退到按 uid 稳定派生（`dev<hex16>-<uuid>`，≤64 字节，
  超长会让 `devices_current_bind` 报列溢出 500）。不随机、不每次换（换设备本身
  就是风控信号）。
  - 实测教训（0.2.84/0.2.85）：网关只发派生设备 `dev94a164…`，而上游记的是
    `dev661e0f47fa0c97…`，触发 `200109`「检测到异常调用或非官方客户端访问，
    账号已临时限制使用，几小时后自动解除」。修复后导入会带上真实绑定设备；
    封禁窗口内任何请求（含真实设备 + 浏览器 UA）都仍返回 `200109`，需等其到期。
- **未知模型静默回落**：上游对未知模型名会静默回落到默认模型并 200。适配器在
  发请求前按目录校验，并在回包**首帧**比对 `model` 回显，不一致直接
  `ModelUnavailable`，绝不「问 A 答 B」。
- **额度＝积分**：`GET /api/web/points/v1/balance` 的 `data.available_points`，
  每笔请求扣 1 分（与 token 无关），单位 credits。上游只给「当前可用」一个数，
  `total = remaining = available`；缺字段时 `quota` 返回 unknown（数值 `null`），
  不写 0 也不写无限。`import` / 管理台导入会立即拉取一次并写入快照。
- **每日积分（约 +300 分，7 天有效）**：每日积分在当天第一次登录时补发一笔
  `daily_grant`；官方桌面端启动时另有显式领取接口
  `POST /api/web/desktop/v1/login/points/grant`（返回 `granted`，每日幂等）。
  适配器两种模式：
  - 默认只读：`GET /api/web/auth/v1/user_info`（信任态 / `needs_relogin`）+
    `GET /api/web/points/v2/bills?type=income`（`biz_type`+`created_at` 判今日
    是否已发）；没有就报「需首次登录一次，或开启 claim」的可操作失败。
  - `checkin.claim_enabled = true`：账本无今日记录时先调桌面领取接口，成功记
    `Succeeded`；返回 `granted:false` 则重读账本再定性。这是写操作，默认关闭。
  均**不代登录、不伪造发放**。`type=income` 是服务端过滤（`all` 里消费流水会把
  发放挤出条数窗口）。
- **风控码改为长冷却（0.2.118）**：`200108`/`200109` 是**临时**限制（上游原文
  「限制将在几小时后自动解除」），不再是 `AccountDisabled/restricted` 永久状态：
  分类为 `RateLimited` 并附 `retry_after = 4h`，调度器按账号整体 park；到期后
  周期复查（每 10 分钟一次健康扫描，restricted 账号 6h 后重探）自动恢复。
  同理每轮扫描对可调度会话发一次设备心跳（`devices_current_heartbeat`），
  与桌面端行为一致。
- **请求整形（0.2.118）**：调用方 `max_tokens` 小于 2048 时抬到 2048（思考型
  模型被小上限截断是已知问题，大值原样保留）；带思考提示时剥离 `temperature`
  （思考路径上游忽略它）；目录 `params.context_window` / `params.max_tokens`
  现在被解析为别名窗口校验与输出上限的依据（此前恒为 unknown）。
- **风控/限流分类**：业务码 `200108`/`200109`（HTTP 429 + `type:rate_limit_error`
  但**不是**限流）→ 整号 4h 冷却（`RateLimited` + `retry_after`），必须先于 429
  判定，否则会落成模型级短冷却，换模型又能打同一个已被定性的账号。裸数字只在
  `{"code": N}` 键值形态识别，避免用户回显/请求 id 误触发整号 park。
  `user_model_rate_limited` / `limiter_request_error` → `RateLimited`；
  `serviceAvailable:false`（排队满）→ `RateLimited`；余额不足
  （`14018`/`credits exhausted`/「积分不足」）→ `QuotaExhausted`。
- **令牌取得（实测）**：官方 Electron 客户端把 SSO 会话明文写在
  `%USERPROFILE%\.office-raccoon\agent\config\auth.json`
  （`access_token`，JWT `iss=xiaohuanxiong.com/iam`、`sub=pu-…`、约 30 天）。
  `tools/raccoon-extract.js` 优先读它；不存在时回退到
  `<user-data>\Network\Cookies` 里名字以 `xhx_token` 结尾的 Cookie（v10/DPAPI，
  客户端运行时文件被独占，先关客户端或加 `--kill`）。导出后
  `polygate import-raccoon --seed-file tools/raccoon-account.json`（也接受裸 token
  / `key=value` / 整段 Cookie）或管理台「Raccoon → 导入 token」。
- **实测（2026-12-05，真实桌面登录态，§13.4 七项全测）**：`uid=pu-01a18b1b-…`；
  1) 授权：目录 `GET` 200；2) 模型发现：`/v1/models` 出现 7 个 `sn-*`；
  3) 普通请求：非流式 200（`sn-glm-5-3`，带 `reasoning_content`）；
  4) 流式：SSE 逐帧 `delta.content`；5) 工具：`tools` 调用返回
  `finish_reason=tool_calls`（`arguments={"city": "北京"}`）；
  6) 额度：`available_points=6299`；7) 错误与取消：客户端 `--max-time 2` 截断
  后同一账号立刻 200（连接断开即取消上游，配套集成测试
  `dropping_the_stream_cancels_the_upstream_connection` 断言服务端观测到关闭）；
  空 `messages` 返回 400 `invalid_request_error`。设备 id 用网关派生值
  （`dev<hex16>-…`）即可，与客户端自身 `clientDeviceId` 两者都 200，不需要伪造
  客户端设备身份。据此升 **verified**（`verification` 缺省即 verified，可覆盖）。
  **不实现登录轨道**。

## 7. 明确排除

- **ZCode（Z.AI / BigModel）**：见 §6；不实现任何能力，不因 Coding2API 支持而重新加入。

- **OpenCode Zen**：不作为任何形式的上游 Provider（无账号、模型、额度、路由、认证）。
- **OpenCode 客户端**：作为下游，必须保持 OpenAI 兼容（`/v1/chat/completions`、`/v1/models`、SSE、工具调用）。

## 8. 配额组规则（规划）

| 场景 | 聚合方式 | UI |
| --- | --- | --- |
| 独立额度 | 各成员 `remaining` 求和（仅 Known） | 显示总和，未知成员标 Unknown |
| 共享额度（确认同一池） | 取最新 Known 快照，不求和 | 标注 Shared |
| 全部未知 | `remaining = null` | 显示 “Unknown”，禁止 0/∞ |
| 部分未知 | 已知部分求和 | `partial` + 成员明细 |

跨 Provider（WorkBuddy ↔ CodeBuddy）默认独立，除非运维显式配置 `shared=true` 并承担真实性责任。

> M13-B（2026-10-29）：CodeArts CN 的 chat/SSE/tools/额度已实现并通过 mock HTTP 测试；
> 尚未用真实账号验证，`verification` 保持 `experimental`。详见 `PROGRESS.md` §23。

## 9. Provider 能力声明表

| Provider | 模型推理 | SSE | Tools | 原生会话恢复 | 额度 | Agent Task | 当前状态 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| CodeArts CN | 已实现（M13-B；Live Verified） | 已实现 | 已实现 | Unsupported（`chat_id` 仅缓存亲和） | 已实现（积分 / token 套餐按需识别；未知保留） | Unsupported | experimental（Chat/额度/签到已实测；签到按 `USER_LOGIN` 活动动态取 id） |
| Qoder CN | 已实现（COSY 签名；Live Verified） | 已实现（信封 SSE；Live Verified） | 已实现（tool_calls；Live Verified） | Unsupported（无 upstream session / 取消接口） | 已实现（积分；Live Verified） | 已实现（campaign；管理员手工触发，Live Verified） | experimental（授权/模型/额度/Chat/SSE/工具/签到均已 Live Verified；签到开启后每日自动执行，亦可管理台手动触发） |
| Qoder Intl | 计划 | 计划 | 计划 | 计划 | 已实现（未实测） | 已实现（campaign；需运维提供 runtime-info 设备身份） | experimental（签到已在真实账号上确认出现 100 credits 活动） |
| TRAE CN | 已实现（M14-D；MockVerified） | 已实现（MockVerified） | 已实现（MockVerified） | Unsupported（无 upstream session） | 已实现（credits；M14-E，MockVerified） | Unsupported | experimental（授权/刷新/额度/签到均 MockVerified；无真实账号） |
| TRAE Intl | 已实现（M14-D；MockVerified） | 已实现（MockVerified） | 已实现（MockVerified） | Unsupported | 已实现（订阅计划，数值 Unknown；M14-E） | Unsupported | unavailable（无真实账号；OAuth 主机未验证，登录/签到 Unsupported） |
| WorkBuddy CN | 已实现（M14-B；模型发现 + Chat/SSE Live Verified 2026-10-30） | 已实现（真实账号发现 15 个模型） | 已实现（Chat 非流式与 SSE 均已实测；工具调用 MockVerified） | Unsupported（无 upstream session） | 已实现（credits；M14-C，MockVerified，未点刷新实测） | Unsupported（growth/checkin 不是 Agent Task API） | experimental（授权/模型/Chat 已 Live Verified；签到开启后每日自动执行，+100 credits） |
| WorkBuddy Intl | 已实现（MockVerified） | 已实现（MockVerified） | 已实现（MockVerified） | Unsupported | 已实现（credits；M14-C，MockVerified） | Unsupported | unavailable（首条 system/会话头未适配；签到 Unsupported） |
| Loomy CN | 已实现（会话导入；模型发现/Chat/SSE/额度 Live Verified 2026-10-30） | 已实现（真实账号 10 个 chat 模型） | 已实现（Live Verified；工具调用未实测） | Unsupported（无原生会话） | 已实现（credits；Live Verified） | Unsupported（不做签到/领奖） | experimental（Chat/SSE/额度已实测；无 refresh，14 天需重导） |
| OfficeAce CN | 已实现（M17；华为云 PKCE + DPoP 轮询） | 已实现（MockVerified） | 已实现（OpenAI 协议；MockVerified） | Unsupported（无原生会话） | 已实现（officeace_points 主账；MockVerified） | 已实现（每日 bonus claim；默认关闭，MockVerified） | experimental（无真实账号；V11/V4 签名已按参考向量逐字节比对；refresh token 约 30 天到期需重授权） |
| Doubao CN | 已实现（补丁流解析；Live Verified 2026-11-13） | 已实现（Live Verified；**豆包工作 5 个第三方模型为实验性**） | Unsupported（无 tool surface） | Unsupported（无原生会话） | 已实现（订阅汇总；免费账号 unknown，不写 0） | Unsupported | experimental（Chat/三档/思维链/额度已用真实登录态实测；豆包工作模型为实验性，依赖账号菜单下发 key；图片与工具不支持；设备身份必须导入） |
| TeleAgent CN | 已实现（真实上游 Live Verified 2026-11-19） | 已实现（Live Verified） | 已实现（OpenAI 透传；工具调用未实测） | Unsupported（无原生会话） | 已实现（credits；Live Verified，无总额字段） | 已实现（福利社每日签到；Live Verified） | experimental（令牌导入 + 两段 HMAC 签名；Chat/SSE/模型/额度/签到均已用真实账号实测；JWT 7 天需重导） |
| QwenWork CN | 已实现（Anthropic + OpenAI 双方言；Live Verified 2026-11-29） | 已实现（Live Verified） | 已实现（两种方言均 Live Verified） | Unsupported（无原生会话） | 已实现（credits；Live Verified） | Unsupported（未实现签到） | experimental（OAuth 导入 + MaaS 换票；Chat/SSE/模型/工具/额度已用真实账号实测；refresh 约 25 天需重导） |
| Lingxi CN | 已实现（网页扫码/短信登录 + access/refresh 单链 + 轮换 CAS + 跨进程 lease；0.2.117） | 已实现（`ydy-*` + `auto-*`；MockVerified） | 已实现（OpenAI SSE；MockVerified；工具帧已实现未实测） | Unsupported（无原生会话） | 已实现（compute_credit；MockVerified） | 已实现（每日 campaign 8 领 200 算力豆；默认关闭，MockVerified + 真实接口人工实测） | experimental（云端直连，不依赖桌面进程；刷新链/对话/目录/额度/签到有 mock 端到端；真实链网关端到端待验；短信种子无模型通道） |
| DuMate CN | 已实现（bearer 导入；MockVerified 2026-12-05） | 已实现（云端 `/gateway/apis/v1/models` 55 个；MockVerified + 真实云端实测） | 已实现（OpenAI SSE + 真 tool_calls；MockVerified + 真实云端实测） | Unsupported（无原生会话） | 已实现（Baidu points 账：`totalPoints-usedPoints`；需控制台 Cookie，否则 unknown） | 已实现（每日登录奖励 +500 分；默认关闭，MockVerified + 共用接口实测） | experimental（云端直连标准 OpenAI，工具为真；bearer 约 18h 需重导；真实云端对话/工具/流式/额度已实测；账号级风控限流会 429 数小时） |
| Raccoon CN | 已实现（xhx_token / 整段 Cookie 导入 + 桌面授权 access/refresh 配对 + 单飞续期 CAS + 30 天 IAM 到顶检测；0.2.118） | 已实现（`/api/web/llm/v2/chat/completions`；真实账号 7 模型；目录 `params` 携带窗口/输出上限） | 已实现（OpenAI SSE + tool_calls；真实账号实测；`max_tokens` 2048 下限兜底） | Unsupported（无原生会话） | 已实现（`available_points`；每请求 1 分，`total=remaining`；实测 6299） | 已实现（桌面 `desktop/v1/login/points/grant` 领取；默认关闭 `checkin.claim_enabled`；只读模式仍对账 `daily_grant`） | **verified**（真实账号 §13.4 七项全测 + 0.2.118 身份头对齐桌面客户端 / 风险码改长冷却 / 续期 / 心跳；Chrome/UA 变化可用 `raccoon.user_agent` 覆盖） |
| CodeBuddy CN | 已移除 | 已移除 | 已移除 | 已移除 | 已移除 | 已移除 | excluded |
| CodeBuddy Intl | 已移除 | 已移除 | 已移除 | 已移除 | 已移除 | 已移除 | excluded |

> ZCode 已明确排除（2026-10-29），不再列入能力矩阵。

> M13-D2-D（2026-10-29）：Qoder 错误语义收尾——`[EXCEED_QUOTA]` 归一为额度耗尽、
> 空闲 120 s 断流、模型级错误（节点故障/模型不存在/429/402）分别映射到
> `UpstreamServer`/`ModelUnavailable`/`RateLimited`/`QuotaExhausted`，详见
> `PROGRESS.md` §32。

> M13-D2-E（2026-10-29）：会话生命周期与租约测试——客户端断连、空闲超时、同会话并发、
> 流内额度耗尽、会话失效恢复、网关重启。租约在 SSE body 丢弃时立即释放；同会话请求串行化；
> 失效会话只在同一账号重置 upstream id，认证失败不静默换号。全部以本地 Mock 网关 +
> 真实 Router/Provider 验证，真实账号仅冒烟；双账号负载均衡未实现，详见 `PROGRESS.md` §33。

> M15-G（2026-10-30）：Qoder 目录解析补齐——响应按 scene 分组（桌面端读 `app`，抓包协议是
> `chat`），现在先取 `chat`、缺失时回退 `app`；每条记录读取 `display_name`、`max_input_tokens`
> （缺失时回退 `default_context_window`）与 `max_output_tokens`。上游 `is_vl` **不作为视觉能力
> 依据**：同日实测 `kmodel` 附图答 "Blue"、无图答 "Missing"，而 `dmodel`/`gmodel` 在 `is_vl=true`
> 下仍答 "Unknown" 并在推理中承认没有收到图像。视觉仍以 `verified_vision` 的实测名单为准
> （本次新增 `kmodel`），详见 `PROGRESS.md` §69。

> “计划”表示已设计接入但尚未用真实凭据验证；发布前必须以实测结果替换此表。
> 以源码事实为依据的最新能力矩阵见 §13；两表冲突时以 §13 为准。

---

# 10. 【CodeBuddy】接入细则（历史研究，已移除）

> **2026-10-29：CodeBuddy 已从范围移除。** 本节仅作历史审计记录，不构成实现计划。
> `ProviderKind::Codebuddy` 与 UI 入口均已删除；后续不得重新引入。

> 审计对象：`.refs/RobbsLuo_Coding2API/src/provider/codebuddy/`（MIT，只读研究，未复制代码）。
> 这些是 Coding2API 已实现的协议事实；**本项目尚未用真实凭据验证**。

## 10.1 区域与端点

| 用途 | CN | International |
| --- | --- | --- |
| API 基址 | `https://copilot.tencent.com` | `https://www.codebuddy.ai` |
| 聊天 | `POST /v2/chat/completions` | 同路径 |
| 模型 | `GET /v3/config`（另有 CN 企业模型 `/v2/enterprises/{eid}/models`） | `GET /v3/config` |
| 个人额度 | `POST /v2/billing/meter/get-user-resource` | 同路径 |
| 企业额度 | `GET /v2/billing/meter/get-enterprise-user-usage` | 同路径（未逐一验证） |
| Token 刷新 | `POST /v2/plugin/auth/token/refresh` | 同路径 |
| OAuth 设备码 | `/v2/plugin/auth/state` → `/v2/plugin/auth/token` → `/v2/plugin/login/account` | 同路径 |

关键差异（Coding2API 观测）：

- CN 与 Intl 是**两套账号体系**，Token 不互通。
- Intl 网关硬性要求 `messages[0]` 为 system；缺失会 400 / 11128。CN 无此要求。
- 两者共用同一套路由与 `/v2/chat/completions` 形状。

## 10.2 凭据字段

| 字段 | 说明 |
| --- | --- |
| `bearer_token`（或 `access_token`/`token`） | 必填 |
| `user_id` | 上游用户 ID |
| `account_uid` | OAuth 账号 ID，优先于 user_id |
| `domain` | 进入 `Host` / `X-Domain`，必须为合法主机名 |
| `enterprise_id` | 企业 ID；写入 `X-Enterprise-Id` 与 `X-Tenant-Id` |
| `department_full_name` | 可选，UTF-8 百分号编码后放 `X-Department-Info` |
| `refresh_token` | 仅 OAuth |
| `expires_at` | 缺失时回落 JWT `exp`；CN OAuth 响应常不带上限字段 |
| `auth_source` | `manual` / `oauth`；手动凭据永不刷新 |
| `quota_probe_mode` | `personal` / `enterprise` |

## 10.3 请求头（合规边界）

Coding2API 会发送：

- `Authorization: Bearer <token>`
- `X-User-Id`、`X-Enterprise-Id`、`X-Tenant-Id`、`X-Domain`、`Host`（同一 endpoint 派生）
- `X-Requested-With: XMLHttpRequest`
- 会话头族：`X-Conversation-ID`、`X-Conversation-Request-ID`、`X-Conversation-Message-ID`、`X-Request-ID`
- `X-Agent-Intent: craft`、`X-Agent-Purpose: conversation`、`X-IDE-*`、`X-Product: SaaS`、`X-CodeBuddy-Request: 1`
- `User-Agent: CLI/<ver> CodeBuddy/<ver>`
- 额度探测时**不发送**企业上下文头（quota_only 模式）

**M15 起改为开关**：上述头族全部内置在 `src/providers/profile.rs`，由 provider 选项
`client.identity` 控制。

- `honest`（默认）：只发协议必需头 + `polygate/<version>` UA。
- `impersonate`：按请求类别发送官方客户端身份——chat 带会话 id 族与 chat UA，额度/签到
  带桌面 UA 与闸门头，refresh 只带 `X-Refresh-Token` + `X-Auth-Refresh-Source`。
  Intl 缺会话族会被 11128 拒绝，所以 Intl 必须开这一档。

**仍然不做**：

- Turing 设备令牌 `X-Device-Token`、`X-Machine-ID`/`X-Session-ID`（原生 SDK 生成）。
- 验证码流程、批量注册。
- 为规避 11128 而“中和正文中的客户端指纹”等风控逃避逻辑（主体改写）。

身份头是公开常量与按 uid 派生的值，不是设备指纹伪造。**Qoder CN 已做真实对照**：honest 与
`impersonate` 两种模式对 `/v1/chat/completions` 均返回 200，签名链路未被新增头破坏。
WorkBuddy、TRAE 的伪装模式仍未真实联调，因此状态不因开关改变。

## 10.4 请求改写（需独立实现并测试）

Coding2API 的适配行为：

1. 强制 `stream=true`；非流式由网关聚合。
2. `stream_options.include_usage=true`。
3. `developer` 角色 → `system`（上游不认 developer，会触发 11128）。
4. Intl：若首条不是 system，注入中性最小 system（不覆盖客户端已有 system）。
5. 缺省补 `enable_thinking=true`、`reasoning_effort=medium`；不覆盖客户端显式值。
6. 清理孤儿 `tool_calls` 与 `role:"tool"`（按 assistant 消息整体清理）。
7. 工具调用参数按增量转发。

这些是协议兼容行为，不是设备/身份伪造，**可以迁移**；但每一条都需要真实请求验证。

本项目当前只做客户端显式值的透传：#5 不补默认值，只在客户端设置
`enable_thinking` / `reasoning_effort` 时原样放进上游 body。CodeArts 之外的 Provider
没有对应上游字段证据，网关接受这些字段但不下发（模型自身是否输出 reasoning 由上游决定）。

## 10.5 模型发现

- `/v3/config` 返回 `data.models[]`，字段：`id`、`name`、`credits`（倍率，如 “x0.29 credits”）、`maxInputTokens`、`maxOutputTokens`、`supportsImages`、`supportsToolCall`、`supportsReasoning`、`reasoning`（默认 effort）。
- Coding2API 缓存 10 分钟；失败回退静态 `glm-5.2`、`deepseek-v4-pro`。
- Intl 会额外探测账号对每个模型的真实访问权限，过滤掉套餐不允许的模型；探测失败不误删。
- **本项目**：模型列表必须标注来源（config/discovered）与“是否本账号可用”；静态兜底不得冒充完整目录。

## 10.6 额度语义

- 个人额度：逐套餐累加 `CycleCapacitySize` 与 `CycleCapacityRemain`（Precise 优先）；**不使用**顶层 `TotalDosage`（它按上周期口径，实时性错误）。
- 企业额度：`limitNum` 与 `credit`，remaining = limit - used。
- 单位：**积分（credits）**，不是 token。
- 到期阶梯：逐包 `CycleEndTime` + 剩余积分；已过期或剩余 0 的包不进入调度。
- **本项目**：`QuotaSnapshot.unit = credits`；Quota Group 默认独立，只有确认同一余额池时才 `shared=true` 去重。

## 10.7 错误分类（必须保留的区分）

| 信号 | 语义 | 本项目映射 | 冷却/动作 |
| --- | --- | --- | --- |
| 402 / 14018 | 积分耗尽 | `QuotaExhausted` | 到下一刷新周期（Coding2API 用次日 04:00） |
| 112 + `pricingUrl` | 账号积分/套餐不足（CN 实测 0 积分账号） | `QuotaExhausted` | 账号冷却、换号重试；不得归类为 `BadRequest` |
| 1005 | 套餐/权益耗尽 | `ChannelRestricted` 或 `QuotaExhausted` | 长冷却，不换号绕过 |
| 400/404 + 11102 | 该后端无此模型 | `ModelNotFound` | (账号, 模型) 负缓存 |
| 11140 | 账号被风控限制 | `AccountDisabled` / `ChannelRestricted` | 账号级冷却；**当前请求不再换号** |
| 401/403 | 凭据失效 | `AuthInvalid` | 标记凭据不可用，等待重新授权 |
| 404 | 路径/模型不存在 | `ModelNotFound`/`Soft` | 不累计账号错误 |
| 429 + 6004 / 14003 | 模型级限流/饱和 | `RateLimited`（模型作用域） | 只冷却该模型 |
| 429 其他 | 账号级限流 | `RateLimited` | 短冷却 |
| 400 + 11101/11115/11128/11135 | 请求体/上下文/渠道/图片问题 | `BadRequest` / `ChannelRestricted`（请求级） | 不惩罚账号；可换号重试 |
| 400 其他 | 无效请求 | `BadRequest` | 直接 400，不冷却 |

> 特别注意：11128 是**窗口型瞬时渠道拦截**，不是 429、不是账号失效；把它当 429 会误冷却整个账号，把它当 401 会误禁用账号。本项目应将其标为请求级 `ChannelRestricted`（不罚账号），并在日志中单独统计。

## 10.8 会话行为

- CodeBuddy 上游没有稳定会话头；Coding2API 每次请求生成新的 `X-Conversation-*`。
- 会话粘性由网关 `ConversationAffinity` 负责（显式键 > 请求头 > 消息前缀哈希，TTL + LRU），纯内存，重启丢失。
- **本项目**：会话绑定持久化到 SQLite；CodeBuddy 的能力声明中 `native_session = false`，只声称“网关侧粘性”。

## 10.9 CodeBuddy 迁移结论

| 模块 | 迁移 | 难度 | 说明 |
| --- | --- | --- | --- |
| 聊天/SSE 适配 | 是 | 中 | OpenAI 形状，重点是工具与错误 |
| 模型发现 | 是 | 低-中 | `/v3/config` + 套餐过滤 |
| 额度 | 是 | 中 | 逐包口径，别用 TotalDosage |
| 凭据/刷新 | 是 | 中 | OAuth 刷新旋转需原子持久化 |
| 错误分类 | 是 | 中 | 11140/11128/6004 必须分开 |
| OAuth 登录 UI/设备码 | 可推迟 | 中 | 首版可只支持手动导入 bearer |
| 签到/成长/抽奖 | 否 | - | 非网关核心、含不可逆权益操作 |
| SDK 伪装/身份头 | **可选**（`client.identity`） | - | M15 移植，见 `providers/profile.rs` |
| 设备令牌/验证码 | **否** | - | 违反项目安全限制 |

**状态**：CN/Intl 均保持 `experimental`（协议有源码依据，但本项目未实测）；未获得真实凭据时不得标记 `verified`。

---

# 11. Coding2API 对其他 Provider 的实现对照

> 仅记录实现方式，不复制代码；细节见 `docs/RESEARCH.md` §9。

| Provider | Coding2API 实现方式 | 对本项目的影响 |
| --- | --- | --- |
| Qoder | 独立 COSY 客户端：RSA 包装 AES 密钥、自定义 base64/字符置换、`/algo/...` 聊天、OpenAPI 额度 | 认证复杂，Rust 需分步实现并用测试向量验证；不能只换 Base URL 声称支持 Intl |
| TRAE | 独立客户端：`Cloud-IDE-JWT` + 设备/版本头族、命名 SSE 事件 | 无稳定上游会话；`native_session=false`；区域额度接口不同 |
| CodeArts | STS 临时 AK/SK + DPoP、HMAC 签名、`x-ot-session-id`、`/snap-manager` 额度 | 与本地 Go 实现事实一致；额度单位需保持 unknown |
| OfficeAce | `V11-HMAC-SHA256`、Basic 模型密钥、伪 200 错误帧 | 不在本项目 Provider 范围；仅作为错误处理参考 |
| Zen | OpenCode Zen（免费档、工具门控） | **本项目明确排除**，不实现任何 Zen 逻辑 |
| Kilo | 标准 OpenAI 网关、免费模型标记 | 不在本项目 Provider 范围 |
| CodeBuddy (CN/Intl) | 见 §10 | **已移除**（2026-10-29），不实现 |
| 其他（Growth/Checkin） | CodeBuddy 专用签到、成长、抽奖 | 不迁移 |

---

# 12. dsh-wtq-pool 源码审计（2026-10-28）

> 审计对象：`.refs/chengzhi-c_dsh-wtq-pool`，包版本 `1.2.0`，提交 `f7888dc5759bb1e5a4360ac0c18ccabf28a88ca8`，MIT License。仅做静态源码研究：未安装依赖、未运行测试、未启动服务、未读取真实登录态、未调用真实上游。以下事实不能将本项目中的任何 Provider 状态提升为 `verified`。

## 12.1 注册、凭据与共同网关边界

- 源码不是静态 pi-ai 凭据 Provider 列表；`src/index.ts` 运行时注册六个本地 OpenAI-compatible Provider，pi-ai 的 `authKind` 为 `none`，真实厂商凭据由 gateway 每次请求从账号池读取。
- 六个区域注册项位于 `src/host.ts`：WorkBuddy CN/Global、TRAE CN/AI、Qoder CN/Global。每个区域使用独立 loopback gateway 和账号池；CN 与 International 不假定 token、额度或账号互通。
- WorkBuddy 账号发现位于 `src/accounts.ts`：读取桌面 `.info` 登录文件、插件自管 `signins/` 与归档；支持 OAuth/device authorization 的面板流程（`src/login.ts`）。
- TRAE 凭据来自 `src/trae-discovery.ts` 的桌面 `storage.json` / `iCubeAuthInfo`，并支持 CN CLI token；国际 CLI token 分支明确未实现。设备/机器身份来自持久化本机数据，缺失时不伪造。
- Qoder 凭据来自 `Local State` / `auth.v1.dat`（`src/qoder-discovery.ts`），由 Windows DPAPI 解密后只保存在内存；旧 `state.vscdb` 布局未实现。
- 共同 gateway 仅绑定 loopback，并检查来源、Host、Origin 和本地 Bearer 形状；厂商 token 不暴露给 renderer 或下游。renderer 通过 panel bridge 调用 host，不直接访问上游。

## 12.2 Provider 实际协议矩阵

| Provider | 区域与上游 | 模型发现 | 聊天/流式 | 额度与状态 | 源码边界 |
| --- | --- | --- | --- | --- | --- |
| WorkBuddy | CN chat `https://copilot.tencent.com`，billing `https://www.codebuddy.cn`；Global 默认 `https://www.workbuddy.ai`，并识别 `codebuddy.ai` | CN `/v2/enterprises/personal/models`；Global `/v3/config` | `/v2/chat/completions`，上游强制流式并转为 OpenAI-shaped SSE | credits、套餐、过期包；账号/模型 cooldown、session-dead、restricted hold；支持 preferred、round-robin、expiry、sticky | CodeBuddy 没有独立 adapter/provider；由同一 WorkBuddy upstream 的 domain/region 分支处理 |
| TRAE | CN chat `https://trae-api-cn.mchost.guru`、remote `https://solo.trae.cn/api/remote/v1`、pay `https://api.trae.cn`；AI chat/remote `https://coresg-normal.trae.ai`、pay `https://growsg-normal.trae.ai` | 两区 `/api/ide/v1/get_detail_param`，按多个 function 合并 directory | `/api/agent/v3/llm_utils_chat`；命名 SSE 事件，转换 text/reasoning/tool/usage | CN usage `/trae/api/v2/pay/web_user_ent_usage` 与 daily check-in；AI 读取 subscription/trial，不读取 CN work-credit 或 check-in | `TraeRegion` 是 `cn` / `ai`，不是 `global`；未证明原生 session resume |
| Qoder | CN `https://gateway.qoder.com.cn/` + `https://openapi.qoder.com.cn`；Global `https://api3.qoder.sh/` + `https://openapi.qoder.sh` | `/algo/api/v2/model/list?Encode=1` | `/algo/api/v2/service/pro/sse/agent_chat_generation?...`；普通 `data:` JSON 行，不是命名事件 | `/sash/api/v2/me/usage`，回退 `/api/v2/quota/usage`；user/add-on/dedicated packages 与 campaigns | COSY AES/RSA/custom encoding；目录没有可靠 output limit，host 使用默认 max tokens |
| CodeBuddy | 没有独立区域 Provider；CN/Global host 由 WorkBuddy upstream 识别 | 复用 WorkBuddy CN/Global 目录 | 复用 WorkBuddy `/v2/chat/completions` | 复用 WorkBuddy 额度与账号状态语义 | 不应在 Rust 侧把它误写成与 WorkBuddy 完全独立的已实现 adapter |

## 12.3 调度、会话与错误恢复事实

- WorkBuddy gateway 单请求最多尝试八个账号；软限流、额度、session-dead、WAF、模型层级和账号受限等错误按不同作用域处理。首个输出前可以 failover；已有输出后保持 200，在 SSE 中发送错误并结束，不能回滚已发送内容。
- TRAE/Qoder gateway 都有模型目录缓存、账号级候选排序、首 token 前的响应探测与失败分类。response abort 会取消上游；无 finish 的 EOF 会补齐 finish 与 `[DONE]`。
- 三家都实现了“网关侧账号亲和/轮换”，但源码没有证明 TRAE/Qoder 的稳定原生会话恢复；这不能写成 provider-native session resume。
- `source-pool.ts` 共享 TRAE/Qoder 的 preferred、expiry、round-robin、failure hold 和 rotation，但状态 key 包含 source + region + label，避免同名账号跨区污染。模型发现/健康读取不推进 chat rotation。
- 额度查询失败保留 previous cache 或显示 unknown，不能在本项目改写为 0；账号池的 reserve/cooldown 可能影响候选资格，而不是纯 UI 数字。

## 12.4 可迁移事实与明确禁止迁移项

可独立重写的事实包括：端点、协议字段、SSE 事件/帧语义、错误作用域、模型目录缓存、额度包到期处理、loopback bridge 的访问边界和“首 token 前可切换、首 token 后不重放”的流式生命周期。

不复制 dsh 的 TypeScript、CSS、图标、静态资源或表达性文案；不迁移设备指纹伪造、客户端身份冒充、验证码/风控绕过、封禁后换号继续调用等逻辑。dsh 的 MIT 许可证只说明参考仓库可阅读和独立重写，不等于本项目已有真实 Provider 验证。

**本项目状态：** Qoder CN/TRAE CN/WorkBuddy CN 以及对应 International/AI 变体继续保持 `experimental` 或 `unavailable`，直到真实账号完成授权、模型发现、普通请求、流式、会话、额度和错误处理验证。

> M13-D2-B（2026-10-29）：Qoder 设备码授权、流程秘密加密、账号落库、单写者刷新
> 与管理台流程已实现；一个 CN 账号已完成真实设备码授权并落库（授权/userinfo/凭据加密
> 为 Live Verified）。仍未注册 Provider，未调用模型/Chat/额度；刷新与 Intl 未验证。
> 详见 `PROGRESS.md` §29。

---

# 13. Provider 能力矩阵（2026-10-28 汇总）

> 本表整合 §1–§12 的研究结果，不新增未列举的源码证据。**已验证能力数为 0**：没有任何 Provider 使用真实账号完成过授权、推理、流式、额度与错误处理的端到端验证。

## 13.1 读表说明

| 标记 | 含义 |
| --- | --- |
| `源码` | 参考仓库（Coding2API / dsh-wtq-pool / codearts2api / zcode2api）中存在实现证据，本项目**未实测** |
| `部分` | 参考实现只覆盖端点透传、固定列表或有限语义，不能当完整能力 |
| `需转换` | 上游协议不是该形状，必须在网关层转换（dsh 已有部分转换实现） |
| `原生` | 上游本身即该协议形状 |
| `—` | 参考源码中未发现该能力；本项目不得声称支持 |

`OpenAI API` / `Anthropic API` 两列描述**上游原生形状**，不是本项目向下游暴露的能力；本项目向下游同时提供 OpenAI Chat、OpenAI Responses、Anthropic Messages 三套兼容层，与上游形状无关。

## 13.2 能力矩阵

| Provider / 区域 | 认证 | 模型发现 | 额度查询 | 会话管理 | SSE | Tool Calling | OpenAI API | Anthropic API | Agent Tasks | 状态 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| CodeArts CN | 源码（STS AK/SK + security_token + DPoP P-256，`SDK-HMAC-SHA256`） | 源码（`/v1/model/builtin`，`Agent-Type: PromptCenter`） | 源码（`/snap-manager/v1/statistics/plugin`，积分或 token，按套餐识别） | 部分（`x-ot-session-id`/`user-session-id`；本地 Go 用共享槽，非每会话独占） | 源码（OpenAI SSE，重组） | 源码（增量合并） | 原生 | 需转换 | — | experimental |
| CodeArts Intl | 未验证（仅预留 `ap-southeast-1` 配置） | 未验证 | 未验证 | 未验证 | 未验证 | 未验证 | — | — | — | unavailable |
| Qoder CN | 已实现并实测（COSY：AES-128-CBC 身份密文 + RSA 包装 + 自定义 base64；仅 4 个签名头） | 已实现并实测（`/algo/api/v2/model/list?Encode=1`） | 已实现并实测（`/api/v2/quota/usage`） | 无原生会话（`native_session=false`） | 已实现并实测（`{statusCodeValue, body}` 信封） | 已实现并实测（聚合流式 `tool_calls`；多轮工具结果） | 需转换 | 需转换 | — | experimental（CN 已 Live Verified） |
| Qoder Intl | 源码（独立 `global` 凭据，不与 CN 互通） | 源码（同路径，独立主机） | 源码（`openapi.qoder.sh`） | 部分（同上） | 源码 | 源码 | 需转换 | 需转换 | — | unavailable |
| TRAE CN | 已实现（回调授权 + `ExchangeToken` 刷新/CAS/租约；`Cloud-IDE-JWT` + `X-Ide-Token`/`X-Cloudide-Token`；IDE 头族与生成设备号**不迁移**；MockVerified） | 已实现（`/api/ide/v1/get_detail_param`；`max>dev` 取 max；MockVerified） | 已实现（`ide_user_ent_usage` 逐包 credits + 到期阶梯；MockVerified） | —（无稳定会话头，仅客户端消息历史） | 已实现（命名事件 `output`/`token_usage`/`done`/`error`；MockVerified） | 已实现（`function_call` 分片合并；MockVerified） | 需转换（**已实现**） | 需转换（**已实现**） | — | experimental（M14-D/M14-E；MockVerified） |
| TRAE Intl | 已实现（独立域 `trae.ai`；登录 Unsupported，可用导入 `apiHost` 刷新；MockVerified） | 已实现（同路径，独立主机；MockVerified） | 已实现（`ide_user_pay_status` 订阅计划，数值 Unknown；MockVerified） | —（同上） | 已实现（**MockVerified**） | 已实现（**MockVerified**） | 需转换（**已实现**） | 需转换（**已实现**） | — | unavailable（无真实账号） |
| WorkBuddy CN | 源码（Bearer + `X-User-Id`/`X-Enterprise-Id`/`X-Domain`；会话头族**未迁移**） | 源码（`/v2/enterprises/{id|personal}/models`；**已实现**，MockVerified） | 源码（credits + 套餐/资源包，逐包到期；**已实现**，MockVerified） | 部分（无原生会话；网关 sticky） | 源码（OpenAI-shaped；**已实现**，MockVerified） | 源码（**已实现**，MockVerified） | 原生（`/v2/chat/completions`；**已实现**） | 需转换（**已实现**） | —（growth/checkin 不是 Agent Task API） | experimental（M14-B/M14-C；MockVerified） |
| WorkBuddy Intl | 源码（独立桌面登录快照；Token 不与 CN 互换） | 源码（`/v3/config`，需桌面 UA；**已实现解析**） | 源码（独立 credits；**已实现**，MockVerified） | 部分（同上） | 源码（**已实现**） | 源码（**已实现**） | 原生（**已实现**） | 需转换（**已实现**） | — | unavailable（首条 system/会话头未适配，未实测） |
| CodeBuddy CN | 已移除 | — | — | — | — | — | — | — | — | excluded |
| CodeBuddy Intl | 已移除 | — | — | — | — | — | — | — | — | excluded |

> ZCode 已明确排除（2026-10-29），不再评估、不实现。
>
> M14-B/M14-C（2026-10-29）：WorkBuddy 适配器核心、刷新、设备码、额度与 CN 签到已实现并通过 Mock 测试（MockVerified）；Intl 签到 Unsupported。
>
> 2026-10-30 实测（WorkBuddy CN，真实账号经管理台授权）：provider 需在配置里显式启用
> `kind = "workbuddy" region = "cn"`，否则管理台会创建出“未注册 Provider”的账号，
> 额度/签到按钮返回 `provider is not registered`。启用后启动时发现 15 个模型，
> `POST /v1/chat/completions`（`workbuddy-cn::<model>`）非流式与 SSE 均返回 200 并带正确 content。
> 额度刷新未由自动化触发，仍按 MockVerified 记录；CN 签到开启 `checkin.claim_enabled` 后由后台每日自动领取
> （上游回执 +100 credits），管理台仍可手动触发。
> 表格中“源码”表示参考实现的协议依据，“已实现”表示 PolyGate 的 Rust 适配器；
> 两者都不等于真实上游可用。诚实头能否通过上游校验仍未验证，见
> `docs/WORKBUDDY_MIGRATION.md` §14 与 `PROGRESS.md` §36.5。
>
> M14-D（2026-10-29）：TRAE 核心（凭据、区域隔离、模型发现、聊天/SSE、工具、错误、超时）
> 已实现并通过 Mock 测试。M14-E（2026-10-29）补齐回调授权、`ExchangeToken` 刷新、
> 额度与 CN 签到，并接入管理台；全部 MockVerified，未发真实请求。TRAE 的 IDE 头族与
> 生成设备号按合规边界 **不迁移**，设备 ID 由运维提供；诚实头是否被上游接受仍未验证，
> 见 `docs/TRAE_MIGRATION.md` §13/§18 与 `PROGRESS.md` §38/§39。

## 13.3 已验证 / 未验证清单

**已验证（真实账号端到端）**：无。任何 Provider 的任何一项能力都不得标 `verified`。

**有源码依据但未实测**：上表所有标 `源码` 的单元格。它们的共同前提是“参考实现在其作者的环境里可能工作过”，不等于本项目的 Rust 实现可用，也不等于上游当前仍然接受同样的头与协议。

**明确未实现/未发现**：CodeArts 与 Qoder/TRAE/WorkBuddy 的 Agent Task API、TRAE 的原生会话头、Qoder 的原生会话恢复证明。ZCode 已整体排除，不属于“未实现”范畴。

**跨 Provider 不得混用**：CN 与 International 的 token、额度、账号池、区域代码（WorkBuddy `cn/global`、TRAE `cn/ai`、Qoder `cn/global`）均独立；CodeBuddy 不是第三个独立上游。

## 13.4 状态变更规则

1. 只有完成“授权 → 模型发现 → 普通请求 → 流式 → 工具调用 → 额度 → 错误与取消”的实测，才允许从 `experimental` 升为 `verified`。
2. 缺凭据或区域不可访问时保持 `unavailable`，不得用 Mock 结果替代。
3. 上游拒绝设备/客户端头时，记录为限制，不通过伪造头解决。
4. 状态变更必须同时更新本节、§9 能力表与 `PROGRESS.md`，并附审计日期与证据来源。

### 6.8.1 DuMate 的 `gpt-*` 模型：不是本地模型，转发到内网（2026-12-06 实测）

> **2026-12-08 更新**：当时「服务端无可用通道」的结论已失效，`dumate-cn` 现在能正常返回
> `gpt-5-6-*` / `gpt-6-*`（实测 200）。见 §6.8.9，本节保留为「为何当初不可用」的历史记录。

- 目录里 `gpt-5-6-sol` / `gpt-6-sol` / `gpt-6-astra` 等 6 个条目是正常目录项
  （`limit.input 1050000`、`output 128000`、`modalities` 含 image）。
- 直接调 `dumate-svc` 会得到 `400 invalid_request "required headers invalid"`。A/B 实测：
  缺的不是账号头，也不是 UA，而是**客户端身份头**——
  `x-dumate-device-id` 必须是桌面端真实派生的设备号
  （`%APPDATA%\qianfan-desktop-app\qianfan_desk_xdg\data\sts\device_id.json`，
  形如 `1|windows.c04375…`），并且带 `x-dumate-prd-source: personal`。
  两者齐备后 400 消失。
- 通过头校验后，服务端把请求再转发到
  `http://tp.sdns.baidu.com/v1/chat/completions`（**内网、明文 HTTP**）：
  `502 {"code":"upstream_error","message":"Post \"http://tp.sdns.baidu.com/v1/...\":
  Backend response status code[503]: ... {\"code\":\"model_not_found\",\"message\":
  \"No available channel for model gpt-6-sol under group OpenAI (distributor)\"}"}`。
- **适配器已接线（2026-12-06）**：`DumateHttp::headers()` 恒发
  `x-dumate-prd-source: personal`，凭据带 `device_id` 时发 `x-dumate-device-id`；
  `tools/dumate-extract.js` 现在从 `qianfan_desk_xdg/data/sts/device_id.json`
  读出设备号并写进种子的 `device_id=` 行，`import-dumate` / 管理台导入即可带入。
  两个线上账号已按此重导（凭据 revision 5 / 2）。单测
  `the_device_and_source_headers_are_always_sent` / `an_absent_device_id_sends_no_device_header`
  锁住「不伪造、带则发」。
- 结论：`gpt-*` 与 deepseek 不同——deepseek 在 `dumate-svc` 本侧有通道；`gpt-*` 依赖
  内网 `tp.sdns.baidu.com` 的 New API 分发器，且**当前服务端就没有该模型可用通道**
  （`No available channel ... group OpenAI (distributor)`）。即使进了内网也未必能用。
  `tp.sdns.baidu.com` 在本机解析失败（EAI_AGAIN）。
- 客户端二进制（`native/desktop_native.node`、`device_info.node`、`base-proxy`）里没有
  内置 IP/hosts；设备号由 `device_info.node` 的 `deriveDeviceID` 本机派生，`prd-source`
  是固定值。可解的是「头」，不可解的是「服务端通道」。
### 6.8.2 设备头是否改变限流桶（2026-12-06 压测，结论：不改变）

| 组 | 请求 | 结果 |
| --- | --- | --- |
| B | 裸请求（无 `x-dumate-device-id` / `x-dumate-account-id` / `x-dumate-prd-source`） | 第 1 发即 `400 required headers invalid`。**当前服务端对所有模型都要求这三个头**，不再是 gpt 专属 |
| A | 带三个头，`doubao-seed-2-1-lite` ×40 | 40/40 = 200 |
| A2 | 带三个头，`glm-5` ×80 | 80/80 = 200，一次未限 |
| C | 带三个头但设备号是**随机伪造**（`1|windows.<32hex>`），cheap 模型 | 200 —— 设备号只做格式/存在性校验，不绑定硬件指纹 |
| D | 同伪造设备号，`deepseek-v4-pro` | 429，与真设备号完全一样 |

- **结论**：这两个头是**准入校验**（证明请求来自桌面客户端形态），不是限流维度的键。
  限流桶仍按「账号 + 模型 + 上游用量」计；换设备号、换 prd-source 都不解除冷却。
- **对网关的意义**：DuMate 适配器必须恒发三头，否则新号/新请求会全 400；
  `device_id` 只要有合法格式即可，不必是本机真号（提取工具导真号只是最省事）。
- **风险边界**：伪造设备号属于绕过客户端准入的最小手段，与「不伪造指纹」的项目红线相邻；
  本项目只使用桌面端本机派生的真设备号，不为批量注册/多号绕过扩建设备号生成。
### 6.8.3 三头与限流的关系（2026-12-06 flash 实测）

用户问「带上三头会不会更不容易被限」。结论：**不会**。

- **准入 vs 限流是两层**：三头（`x-dumate-device-id` / `x-dumate-account-id` /
  `x-dumate-prd-source`）只过「准入校验」；缺任一头直接 400 `required headers invalid`，
  带齐才进入限流判定。带上三头≠更宽松的限流配额，只是获得「有资格被限流」。
- **flash 的限流窗口实测**：`deepseek-v41-flash` 429 时 `Guard-Retry-After-Ms`
  ≈ 1,378,654 ms ≈ **23 分钟**；deepseek-v4-pro 是同账号 **5.4 小时** 的窗口。
  两者独立——不同模型的冷却时长/窗口互不影响，pro 冷却期间 flash 仍可跑（反之亦然）。
- **两号共享同一桶**：94e2… 与 5c85… 在 10 秒内对 flash 的 429 头只差 3.7 s
  （1,378,654 vs 1,374,877 ms），即这层限流按「用户/IP + 模型」计，两个账号不是独立配额；
  换号**不能**躲 flash 的冷却，只能换模型或换 provider。
- **对操作的直接含义**：主用 flash 时，同时挂两个号并不能提高 flash 的吞吐；要扩量只能
  走别名池里其它 provider（trae / lingxi / officeace 等同族），或等 23 分钟窗口。

### 6.8.4 三头的按模型差异与「全部必填」（2026-12-06 矩阵实测）

同账号（EduFx）、同刻、`max_tokens=2`，对 8 个模型分别发「裸请求」与「三头齐全」：

| 模型 | 裸请求 | 三头齐全 |
| --- | --- | --- |
| glm-5 | 200 | 200 |
| qwen4-max | 200 | 200 |
| doubao-seed-2-1-lite | **400 required headers** | 200 |
| minimax-m4 | **400 required headers** | 200 |
| glm-53 / glm-53-flash / deepseek-v41-flash / kimi-k3 | 429（当时冷却） | 429 |

结论：**「需不需要三头」是按模型分的**（doubao/minimax 等要，glm-5/qwen4-max 不要），
不是全站统一。由于别名会把不同模型混在一起，网关无法预知某条请求会落到「要头」的模型上，
所以适配器与导入端按最严处理：
- `DumateHttp::headers()` 恒发 `x-dumate-prd-source: personal`，有值即发
  `x-dumate-device-id` / `x-dumate-account-id`；
- `DumateCredential::from_credential` / `from_seed` 把 `device_id` 与 `account_id` 都设为
  **必填**（0.2.93），缺任一即 `AuthInvalid`，避免存进一个「某些模型必 400」的账号。

### 6.7.1 掉登录的实际形态（2026-12-06 实测）

- **症状**：`/v1/models` 里 QwenWork 整个 provider 消失；日志 `model discovery skipped:
  no dispatchable account provider=qwenwork-cn`；账号 `auth_status: expired`。
- **根因**：refresh token（`ory_rt_…`）寿命 ~25 天，**不续命**。本次实测：access 过期
  2026-12-06 16:10、refresh 过期 2026-11-29 17:10；拿 refresh 去 `POST /oauth2/token`
  回 `400 invalid_grant`（"refresh token ... expired, revoked"）。
- **网关行为**：只在 access 过期且 refresh 仍有效时于内存续期（不落盘）；refresh 一死，
  只有重新登录桌面端、用 `tools/qwenwork-extract.js` 重导种子。
- 这个「掉登录」不是网关把凭据弄坏，是 OAuth 链自然到期。

### 6.10.4 风控 200109 的工程对策：账号节流 + 重试预算（0.2.94）

实测（2026-12-06，`/admin/api/logs`）：一次客户端调用在 18:48–18:52 被网关向 Raccoon
发了 **20+ 次请求，每次 36–41 万 input tokens**（同一 alias/session、流式、数十秒），
18:52:25–45 的 20 秒内就 5 次；18:55:24 → `200109` 整号临时限制。
同 token 四种头（混搭/纯浏览器/纯 SDK/无设备）直连全部 200109 —— 说明判的是
**账号 + 调用节奏**，不是请求头形态。

两条治本（不改请求身份、不绕过封禁，只让网关不把一次调用放大成洪峰）：

1. **账号最小间隔**（`scheduler.min_account_interval_ms` + `scheduler.account_interval_ms`，
   新配置）：`LimitPolicy.min_interval` 由 `AccountLimiter` 在同账号的两次 start 之间
   强制执行（跨 session 也生效，占位等待受 `queue_timeout` 约束）。
   按 provider id 覆盖，典型 `raccoon-cn = 1500`（毫秒）。其它 provider 默认 0。
2. **重试预算按 token 计**（`RETRY_INPUT_BUDGET_MULTIPLIER = 2`）：派发前用
   `providers::estimated_input_tokens()` 估算一次（按 4 字节/token，含 tool 参数/结果），
   预算 = 2×。已花费超过预算后不再换源重试，直接返回首个真实错误——避免一条 40 万
   token 的会话被重放成 5 次全额上游调用。

### 6.8.8 签到漏签修复与 DuMate 内部模型（0.2.107，2026-12-08）

- **漏签根因**：`loginBonusInfo` 是只读预读，失败时旧实现抛 `Err` → 服务记
  `Unknown` → 自动循环永不重试，00:05 一次连接抖动即漏一整天。现在预读失败记
  `Failed`（可自动重试），auth 错误仍抛 `Err` 触发账号标记。
- **重试策略**：`Failed` 行的可重试类别扩为 `RateLimit|Transport|Upstream|Timeout`；
  `Unknown`（写后失联）仍永不盲目重试。
- **DuMate 内部/中间模型（2026-12-08 云端实测 200，`X-Dumate-Gw-Realmodel` 回报真名）**：
  - `model-gui-use`（Computer Use 的操作模型）、`model-text`、`model-mm`、`model-wiki`、
    `model-aiassist`、`tmp1-model-text`、`dm-auto-model/mm.L0`、`dm-auto-model/text.L0`
    **全部落到同一个真模型** `deepseek-v4.1-flash-low-latency-1017`（DuMate 内部把这条
    低延迟 DeepSeek V4.1 Flash 同时当 text.L0 档和 GUI 操作模型用）；
  - `model-followup`/`model-reason-summary` → `n2p5sdmw_qwen35-35b-a3b`；
  - `model-coding-routing` → `djteamoq_qwen35_4b_sft_coding`、`model-coding-routing2` →
    `grxewaje_qwen35_4b_sft_coding2`（输出是训练目标 JSON，非通用对话）；
  - `model-routing` → `r21zknu0_qwen4b_sft`、`model-routing2` → `x95u7erf_qwen4b_base`；
  - `dm-auto-model/text.L1` → `kimi-k3.1-pro`、`text.L2` → `qwen4-max`。
  - 命名歧义提醒：DuMate 目录里的 `deepseek-v4-flash-0731` 是**老的 0731 版**；
    QwenWork 目录里另有一个 key 字面就叫 `deepseek-flash`（显示名 DeepSeek-V4.1-Flash），
    与 DuMate 的低延迟 1017 构建不是同一条。
  - `model-routing3` 拒绝 OpenAI 格式（400）；`llm-mock` 是内网占位（502）；
    embedding/reranker/image 端点不是 chat（400/无 choices）。这些是客户端内部编排
    模型，**不建议**直接做通用对话别名。
  - **`glm-5` 与 `dm-auto-model/text.L0` 也是同一条 DeepSeek，不是真 GLM（2026-12-08 实测）**：
    `glm-5` 非流式 31 次带 `X-Dumate-Gw-Realmodel` 的响应全部是
    `deepseek-v4.1-flash-low-latency-1017`；换 5 种 prompt（算术/创作/协议解释/翻译/闲聊）
    连打 10 次仍是同一条，说明不是按 prompt 路由。`dm-auto-model/text.L0`（桌面端
    standard 档）同样全部落这条。所以 DuMate 的 `glm-5` 是免费/标准档的旧 id，
    质量按 DeepSeek V4.1 Flash 计；真正的 GLM 是 `glm-53`(→glm-5.3)、`glm-53-flash`、
    `glm-54`。**不要**把 DuMate `glm-5` 当作 GLM 挂进 glm 系别名。
  - **`real_model` 只在非流式请求里可观测**：流式分支（`open_stream_with`，
    `src/providers/dumate/provider.rs:275`）不读响应头，日志里 `real_model` 为空，
    因此「无头」记录多是流式请求，不能据此推断换了后端。
  - **限流桶按「请求的 model id」计，不按后端真实模型（2026-12-08 实测）**：
    `deepseek-v41-flash`、`glm-53`、`glm-53-flash`、`glm-54` 被上游 429
    （`Retry-After` ≈ 42,000 s ≈ 11.8 h）期间，同一账号同一后端
    `deepseek-v4.1-flash-low-latency-1017` 的另外几个 id 全 200：
    `glm-5`（real_model 也是这条）、`dm-auto-model/text.L0` 8/8、`model-gui-use` 6/6、
    `model-text`、`kimi-k31`、`qwen4-max`、`minimax-m4`。所以桌面端 standard 档或
    Computer Use 被限流时，不代表 `deepseek-v41-flash` 这个 id 可用，反之亦然；
    重启只清本地镜像冷却，上游桶要等 `Retry-After` 自然过期。
  - **GUI 操作模型实测（0.2.107，64×64 纯绿图）**：`model-gui-use` 带图能答
    "Green"（200）；带 `click(x,y)` 工具 + 看不出按钮的截图时**拒绝瞎猜坐标**，
    回文本要求重传截图，不伪造 tool_calls——说明它能看图、有工具语义，但工具是真
    下发不是硬编码。`model-gui-use`、`model-text`、`model-mm`、`model-wiki`、
    `model-aiassist`、`dm-auto-model/text.L0`、`dm-auto-model/mm.L0` 的
    `X-Dumate-Gw-Realmodel` 全部是同一条 `deepseek-v4.1-flash-low-latency-1017`。

### 6.10.6 别名窗口与派发守卫（0.2.106，2026-12-08）

- 实测：桌面端对别名 `deepseek-v4.1.new-mix` 显示 400k 窗口，单请求实际
  `in=828787`，被 18 万窗口的 `qoder-intl::dfmodel` 中途截断。根因是别名条目
  不输出 `context_window`、派发不做窗口校验。
- 现在：别名条目输出 `context_window`（最大窗）与 `max_output`（最小上限），
  每个 target 也带自己的窗口；派发跳过超窗目标（全超窗则照发）。详见
  `docs/ARCHITECTURE.md §5.3`。

### 6.10.5 思考档位透传（0.2.105，2026-12-07）

Raccoon 目录里这些模型标 `can_disable: false`（会话 `deep_think=true`，界面档位
`Minimal/Low/Medium/High/Max` = `level_1..level_5`），此前适配器 `build_body` 一个
思考字段都不发（旧注释：「不发 `/no_think`、`enable_thinking` 是客户端行为」），
结果调用方在网关侧选「高」也被上游按默认档跑。

实测（2026-12-07，真 token 直连 `xiaohuanxiong.com`，同一 prompt）：

| `reasoning_effort` | HTTP | reasoning_tokens | 备注 |
| --- | --- | --- | --- |
| 全字段不发 | 200 | 402/340 | 上游默认档（不低） |
| `off` | 200 | 0 | 真关闭，零 reasoning 字符 |
| `minimal` / `low` / `medium` | 200 | 263–758 | 逐档递增 |
| `high` | 200 | 264–704 | |
| `max` | 200 | 355–297 | |
| `xhigh` | 200 | 395–653 | 客户端最高档 |

结论：上游**认每一个档位**，且这些模型关不掉思考（`off` 也只是让它少想，
`can_disable:false`）。所以 0.2.105 起 `src/providers/raccoon/convert.rs` 新增
`apply_thinking`：`reasoning_effort` **原样透传**（不 pin 成单一值，避免把 `max`
静默降级）；`off/none/disabled/false/0` 归一成 `off`；`enable_thinking:false`→`off`、
`true`→`high`；调用方未表态则**不发字段**，保留上游默认。4 条单测锁定。

请求形态与小浣熊客户端一致性见 §6.10（端点、鉴权、`x-client-*` 设备头完全同形；
唯一行为差就是这个思考档，现已补齐）。

### 6.8.5 思考档位与 realmodel（0.2.96，2026-12-06）

逐 provider 现状（代码实证）：

| Provider | reasoning_effort | enable_thinking | 说明 |
| --- | --- | --- | --- |
| WorkBuddy cn/intl | 透传（off 类→`thinking.disabled`） | true→`high` | 最完整 |
| CodeArts cn/intl | 原样透传 | 原样透传 | 直传 |
| DuMate | **不认**（实测 max/none 的 reasoning_tokens 不变） | false→`thinking.disabled`+`enable_thinking:false` 生效 | 0.2.96 起 off 类→disabled 对；开→`enable_thinking:true`+`high` |
| Qoder / TRAE / OfficeAce | 丢弃 | 丢弃 | `build_body` 无字段（Qoder 桌面端确有思考设置，字段名待探） |
| QwenWork / Lingxi / JoyCode | 有意不发 | 有意不发 | 代码注释：思考开关是客户端行为 |
| Raccoon | **原样透传**（off 类→`off`） | false→`off`、true→`high` | 0.2.105 起；实测每档 200，见 §6.10.5 |

**DuMate realmodel**：云端回 `X-Dumate-Gw-Realmodel`（实测 `glm-5` →
`deepseek-v4.1-flash-low-latency-1017`），0.2.96 起解析进 `ChatResponse.real_model`、
`request_logs.real_model`（迁移 `0011`）并出现在 `GET /admin/api/logs`。

### 6.8.6 思考档位补齐：Lingxi / QwenWork / JoyCode（0.2.97，2026-12-06）

原先三家「有意不发」的真实原因不同（代码注释为证）：
- **QwenWork**：`anthropic.rs:10` 实测「上游不带任何请求侧开关就返回 thinking 块」→ 固定开；
- **Lingxi**：目录 `extInfo` 带 thinking 配置，但适配器只解析窗口/视觉，请求体一个思考字段都没写；
- **JoyCode**：连 `stream_options` 都不发，只有基础字段。

0.2.97 统一处理：调用方**显式**表态时透传（`off/none/disabled/false/0` →
`thinking:{type:"disabled"}` + `enable_thinking:false`；档位 → `reasoning_effort` +
`enable_thinking:true`；`enable_thinking:false` → disabled 对；未表态 **什么都不发**，
不覆盖上游默认）。三处 `convert.rs` 各加 3 条单测（off / tier / silence）。

### 6.8.7 三家思考透传的线上实测修正（0.2.98，2026-12-06）

| Provider | 实测 | 结论 |
| --- | --- | --- |
| Lingxi | `reasoning_effort:"high"` → 200（reasoning 359 字符）；`"none"` → **400**「该模型始终思考，不支持关闭思考；请使用 low、high 或 max」 | **档位透传有效；off 必须"不发字段"**，发 disabled 会把合法请求打成 400。0.2.98 已改为 omit |
| QwenWork | `none` → reasoning 0；`high` → 92 字符 | 透传有效，off/档位都认 |
| JoyCode | 503 `known quota exhausted`（额度耗尽，字段未验证） | 字段代码已加，待额度恢复再验 |

注意：Lingxi 合法档位是 `low/high/max`；客户端若传 `medium` 等未知档，上游会 400——
这属于上游约束，网关原样透传（不猜映射）。

## 6.12 Baidu Comate（文心快码，CN）— Ask 模式 + 伪 tool_calls

- **证据**：`docs/COMATE_CLI_REVERSED.md` §10（2026-12-07 实测，真 license，3 连测）。
  公网 `comate.baidu.com`，三步握手 `v2/conversation` → `v2/task` → `v2/execute`（SSE）。
- **鉴权**：license（`login-name` / `Uuap-login-name`），无刷新链；目录
  `POST /api/v2/api/models/available`（body 带 username/type/rootRepo…；`modelId` 即 `modelKey`）。
- **模式选择**：只用 **Ask（agentId=8）**。Agent（1）的服务端内置工具不可关，
  模型必然优先内置工具。Ask 在注入 manifest 后按文本约定回答（实测），
  未注入时会自调内置 `web_search`。
- **关键请求字段**：`isUserQuery: true` + `contexts: []` + `needCompression: false`
  + `toolUseResults: []`——缺 `isUserQuery` 会被当成「工具结果续跑」而报
  `参数toolUseResults不能为空` 或答「消息为空」。
- **tools 投影**（`src/providers/comate/tools.rs`）：manifest 拼进 query →
  模型回 ` ```json {"tool_calls":[…]}` ``` → 括号配对解析成标准 `tool_calls`；
  流式经 `ToolCallStreamFilter` 遮盖原文。`FUNCTION_CALL_*` 帧 = 内置工具被选中 →
  整轮失败（`UpstreamServer`，可触发换源），绝不透传。
- **多轮**：每轮新建 conversation+task，历史折叠进 query（含 tool 结果按 call id 标注）。
- **能力**：auth / discovery / chat / streaming / **tools=true（投影）**；
  quota unknown、视觉不支持（目录 `supportImage` 仅展示）、无原生会话/取消。
- **导入**：CLI `import-comate --seed-file`（`license=` / `username=`）或
  `POST /admin/api/auth/comate/session`；导入前先探目录，坏 license 不入库。
- **边界**：Ask 的文字工具协议是「提示词约定」而非上游契约，模型可能不遵守；
  网关把「意外内置工具帧」和「解析不到调用」都当普通文本/失败处理，不伪造调用。

### 6.12.1 toolcall 压测（2026-12-07，只测 deepseek）

经网关、真 license，`tools[]` 声明 + 单轮调用，统计 `finish_reason=tool_calls`
且参数可解析的成功率：

| 批次 | 并发 | pro | flash | 备注 |
| --- | --- | --- | --- | --- |
| 16 请求（4 用例 ×2 轮） | 1 | 8/8 | 6/8 | flash 两单选了内置 `write_file`/`list_dir` |
| 24 请求 | 4 | 11/12 | 12/12 | pro 一单答文本（模型波动，按 stop 处理） |
| 40 请求 | 6 | 20/20 | 18/20 | flash 两单 `write_file` 重名 |
| 8 请求（不与内置重名的工具名） | 1 | 4/4 | 4/4 | 100% |

- 无任何 429/5xx 限流；p50 1.3–2.5 s，max ≈5 s（并发 6）。
- **唯一失败源：工具名与 Comate 内置工具重名**（`run_command`/`read_file`/`write_file`/
  `list_dir`/`web_search` 等）。模型会直接触发内置工具（帧 `input: {}` 为空），
  在 manifest 里加「禁止内置工具」硬约束也压不住（实测 1/4 遵守）。
  该帧网关按失败处理并触发别名换源——不伪造、不透传。
- 建议：需要高成功率 toolcall 时优先 `deepseek-v4-pro`；客户端工具名避免与上述内置重名。

### 6.12.2 toolcall 重名修复：网关侧双向别名（0.2.101，2026-12-07）

实测（真 license、v4.1-flash、直连上游）：

| 方案 | 结果 |
| --- | --- |
| 原名 `write_file` | 4/6 文本调用（2 次被内置工具劫持） |
| `workspace_doc_save` | **8/8 文本调用** |
| opaque `op_1` | 4/4 |
| 含子串 `ext_write_file` | 3/4（子串仍偶发触发） |

结论与落地：

1. **双向别名（已实现）**：只对撞内置工具族的名字改名，其余保持原名（安全名实测 100%）。
   语义别名表：`write_file→workspace_doc_save`、`read_file→workspace_doc_fetch`、
   `list_dir→workspace_tree_scan`、`run_command→ext_shell_exec`、
   `web_search→ext_realtime_query`；其它含触发词的名字退化为 `op_<n>`。
   manifest 与渲染后的对话文本统一使用别名；解析出的 `tool_calls` 再映射回原名
   （`src/providers/comate/tools.rs::ToolAliases`，含 5 条单测 + 1 条集成测试）。
2. **删负向禁词（已符合）**：现行 manifest 无「禁止内置工具」字样；此前实测该约束反而
   降低遵约率（1/4）。
3. **Prefill 不可行**：Comate 线上是单 `query` 字符串，没有 `messages[]` 可预填 assistant
   前缀；不存在这个操作面。
4. **隐藏 tools 字段不存在**：execute body 本来就没有 `tools`/`enable_search` 等字段，
   内置工具由服务端 Ask 模板自带，无法从网关侧剥离。
5. 失败兜底不变：别名后仍出现 `FUNCTION_CALL`（概率显著降低）→ 该轮失败、别名换源。

**0.2.102 线上复测（flash + `write_file`，经网关）**：10 发 8/10、12 发 11/12（合计
19/22 ≈86%）；成功样本有 4 个耗时 4–4.6 s（= 首轮内置、重试成功），唯一失败耗时 6.2 s
（两轮都撞）。结论：**改名后仍会偶发内置工具（约 20–35%/次，取决于模型随机性），
一次重试可把非流式有效失败率压到 ~10%**；pro 在同工况下 0 次触发。流式无重试，靠别名换源。

**0.2.103：流式也自动重试**。提交流之前先预读首个 payload 帧（8 s 预算）：若首个有效帧是
`FUNCTION_CALL`（内置工具），丢弃该轮、新开 conversation+task 重试一次；预读到的字节
会回放进流解码器，客户端无感。已见真实内容后才出现的工具帧仍按失败处理（无法撤回已发文本）。
新增单测（首轮内置帧 → 第二轮文本调用，断言两次会话）。

**0.2.104：流式重试修正——预读期间压住 reasoning**。实测发现 v4.1-flash 的工具轮常先
吐 `reasoningDelta` 再撞内置工具；旧预读把 reasoning 当「已见内容」立即提交，重试从不触发
（流式失败 3/10、5/10）。现在：`tools` 非空时预读忽略 reasoning（字节缓存、开流后原样回放，
只是首字节延迟，最长 8 s 或直到正文/结束），只有 `ANSWER`/`TOKEN_USAGE`/EOF 才提交；
`FUNCTION_CALL` 在预读窗口内 → 重试一次。无工具请求不受影响。

### 6.8.9 DuMate `gpt-*` 通道已恢复：实测确为 GPT-6 级（2026-12-08）

§6.8.1 的「`No available channel for model gpt-6-sol under group OpenAI (distributor)`」
是当时的服务端状态；2026-12-08 复测，两个 `dumate-cn` 账号（`auth_status=valid`）全部 200。

**`X-Dumate-Gw-Realmodel` 实测映射**（`request_logs.real_model`，非流式路径）：

| 请求 id | real_model | 状态 |
| --- | --- | --- |
| `gpt-6-astra` | `gpt-6-astra` | 200 |
| `gpt-6-1-sol` | `gpt-6.1-sol` | 200 |
| `gpt-6-2-astra` | `gpt-6.2-astra` | 200 |
| `gpt-6-sol` | `gpt-6-sol` | 200 |
| `gpt-5-6-sol` | `gpt-5.6-sol` | 200 |
| `gpt-5-6-terra` | `gpt-5.6-terra` | 200 |

声明：`context_window=1050000`、`max_output=128000`、`vision=true`（目录项，未改动）。

**能力实测**：

| 项 | 结果 |
| --- | --- |
| 非流式 | 200，回显请求的 id（`gpt-6-astra` 而非 real_model） |
| 流式 SSE | 200，正常分块 |
| `tools` | 200，`finish_reason=tool_calls`，参数 `{"city":"Beijing"}` 可解析 |
| 视觉 | 200。256×256 四象限图（红/绿/蓝/白）答「Red, green, blue, white」，四格全对 |
| 自我认同 | 四个 gpt id 均答 `ChatGPT`（弱证据，仅作旁证） |
| 稳定性 | 6 连测 5×200 + 1×502（`backend error`），同轮重试即 200。约 1/6 失败率，单 provider 无兜底 |

**第三方指纹**：lm.ikale.io 判定 100% GPT，并注明「无法区分 `gpt-6-astra` 与
`gpt-6.1-sol`，两者共享底模」。这与 `real_model` 头、视觉实测三方一致。

**不可用的 gpt 条目**：`workbuddy-intl` 目录里的 `gpt-5.6-*` / `gpt-6-*` / `gpt-6.1-*` /
`gpt-6.2-*` 共 10 条，实测一律
`404 WorkBuddy code 11158: model [...] is not allowed for user type [personal_free_user]`。
它们是付费档目录项，当前账号用不了，不要挂进别名。

**运维注意**：

- `/v1/models` 处于 `model_list = "aliases"` 模式时这 6 个 id 不广告，必须显式写
  `dumate-cn::gpt-6-astra`。
- DuMate 限流按**请求的 model-id 字符串**分桶（§6.8.8），约 11.8 h。`gpt-6-astra`
  与 `glm-54` 互不影响，但 gpt 只有 dumate 一家，429 时无处可切，**不要建 gpt 别名**。
- 视觉走的是同一套 `image_url` 转发；无效 PNG 会得到上游
  `Format error decoding Png: CRC error`（400），属正常报错而非网关问题。
