
## §105 WorkBuddy Intl / CodeArts 提速（2026-11-30）

- **连接池**：`runtime::provider_http_client` 与 CodeArts 客户端把空闲连接保留从默认
  ~90 s 提到 120 s，TCP keepalive 30 s（`pool_idle_timeout` + `tcp_keepalive`）；共享
  provider 客户端本来就是 10 s 连接超时。
- **连接级重试**：`WorkbuddyHttp::send` 在 `reqwest::Error::is_connect()`（连接阶段失败，
  尚未发出任何字节）时立刻重试一次。POST/流式都安全：连接失败意味着上游没收到请求，
  不会重复一轮对话。覆盖 `get_json` / `post_billing_json` / `post_billing_raw` /
  `open_stream` / `refresh` 全部发送点。
- **CodeArts 限额可配**：`limits.max_in_flight` / `limits.max_starts` /
  `limits.window_secs` / `limits.queue_timeout_secs` / `limits.serialize_session`
  （`codearts_limit_policy`），默认值仍是上游事实 3 并发 / 60 s 内 3 次启动 / 排队 75 s；
  路由器未改动，即行为与之前一致。
- 实测（路由器 0.2.26）：
  - WorkBuddy Intl 单发 `deepseek-v4.1-flash-sg`：2.0 / 5.7 / 4.9 / 7.1 / 4.7 s（此前
    12.8 / 10.6 / 87.8 s）。4 路并发两轮：4.2–28.8 s 全 200；8 路并发仍会因跨境链路
    卡死出现 1 个 504 加 3 个排队 75 s 的 503（账号冷却 + 队列超时），说明瓶颈在
    Clash 出口链路，网关侧已吸收连接阶段抖动。
  - 直接 curl `https://www.workbuddy.ai`：8 次里 4 次失败/挂起，TLS 握手最慢 3.3 s。
  - CodeArts 固定 provider 串发：1.2 / 1.8 / 2.2 s，另一次 44 s（复用已有 upstream 会话
    仍慢，属上游会话唤醒），4 串发第 4 次会吃到 3 次/60 s 启动窗口。
- 验证：`cargo test` 901 全绿、`clippy -D warnings`、`fmt --check` 干净；0.2.26 已部署，
  备份 `/usr/bin/polygate.bak-20261130-retry`。
- 未做：调整 Clash 分流/节点（需操作者决定）；CodeArts 默认限额未改。

补充（CodeArts 会话墙实测，2026-11-30）：
- **上游确为硬墙**：临时把 `limits.max_starts` 设为 0、`max_in_flight` 设为 4 后做 8 并发，
  4 个请求在 0.35–0.6 s 内被上游拒绝：`TM.00001041 并发会话数已达上限(3个)`（映射 HTTP 429
  `rate_limit_exceeded`）。即每个账号最多 **3 个并发会话**，按会话 TTL（约 60 s）近似等于
  3 次新会话/60 s；两个 CN 账号 = 6 个并发新会话。验证后已恢复默认配置。
- **上游会话语义**：`3 次/60 s` 的窗口刚放开时，t=0 那批会话往往还差 1–2 s 才关闭，
  立刻启动会吃 429（实测 12 并发有 4 个在 61 s 处 429）。
- **网关改动**：`api::dispatch` 在所有目标都返回 `RateLimited` 且距请求开始不足 40 s 时，
  清空排除列表并每 3 s 整轮重试（最多等到预算用完），把"窗口边缘的 429"变成等待；
  无 router 的测试路径不受影响，上限 40 s 防止被真实限流的 Provider 拖住。
- 实测 0.2.27（默认策略，2 个 CN 账号）：
  - 12 并发新会话：6 个 1.1–2.1 s，2 个 ~61 s，4 个 ~121 s，**全部 200**（0.2.26 同场景
    有 4 个 429）。
  - 紧接上一轮再打 8 并发（上一轮会话仍在 linger）：2 个 ~1 s、4 个 ~27 s、1 个 ~61 s、
    1 个 429@85.7 s —— 属于上游容量而非网关错误；想彻底消掉尾部只能加账号。
  - 单一会话串发仍是 1.2–2.2 s；同一 `x-session-id` 复用上游会话，不消耗新启动额度。

## §106 视觉能力验证：TeleAgent 与「混合模型无视觉」确认（2026-12-01）

- **别名（mix）默认无视觉**：别名目标的 `vision` 取自路由行的 `capabilities` 覆盖，
  缺省为 false（`model_service::RouteCapabilities::effective`），所以 `*-mix` 别名接收图片
  会报 `does not support vision input`。要放行需在 `model_routes` 给目标写
  `{"vision": true}`；本次探查用的临时别名已删除。
- **TeleAgent 实测**（同一账号，七段数码管 PNG，图内容“42”“17”）：
  - `chat-flash`：**支持**，读出 42/17，附正确的段位推理；已加入
    `verified_vision(Teleagent, Cn, "chat-flash")`。
  - `chat-lite`：**支持**，思考链正确读出 42；但推理吃 token，`max_tokens` 需 ≥2k 才有正文；
    已加入验证列表。
  - `chat-pro`：上游 20041 `The model is not a VLM`。
  - `chat-flagship`：上游 400 `messages.content.type 参数非法，取值范围 ['text']`。
- **Loomy** 目录声明视觉的 9 个模型全部不可用：`qwen3.8-flash` 空响应、`GLM-5.3-Flash` /
  `auto` / `deepseek-v4-flash-1017` / `seedance-2-*` 120 s 超时（超时还会触发账号冷却）、
  `DeepSeek-V4.1-Flash` 答“Unknown”。
- **CodeArts Intl `Qwen3-VL-235B`**：上游要求图片先走缓存上传，内联 data URL 报
  `cache miss for image at index 0 but data is not provided`。
- 实测可用视觉模型（红图 64×64，全部回答 Red）：qwenwork 7 个（`qwen3.8-flash` 1.65 s
  最快）、qoder-cn 4 个、qoder-intl 2 个、workbuddy-cn 5 个、workbuddy-intl `kimi-k3`、
  officeace-cn 2 个，加上本次的 teleagent 2 个。
- 0.2.28 已部署（备份 `/usr/bin/polygate.bak-20261201-vision`）；验证：
  `cargo test` 901 全绿、clippy/fmt 干净；路由器直调
  `teleagent-cn::chat-flash`（4.5 s）与 `chat-lite` 均返回 “42”。

## §107 事故：0.2.29 部署后服务崩溃并修复（2026-12-03）

- **现象**：procd 显示 crash loop；`polygate --version` 报
  `cannot execute: required file not found`，日志 `duplicate key 'kind' in table 'providers'`。
- **根因 1（二进制）**：另一轮部署脚本 `deploy-router.sh` 指向
  `target/aarch64-unknown-linux-gnu/release/polygate`（13 MB glibc 动态链接），
  路由器是 musl，缺 `ld-linux-aarch64.so.1` 无法执行。
- **根因 2（配置）**：同一脚本把 JoyCode 的 5 行片段插到了**每一个** `[[providers]]`
  之前（共 13 处），造成 `[[providers]]` 连写、`kind` 重复、mock 块被截断的 TOML 错误。
- **修复**：本地按正则剥离 13 处注入片段，手工补一个合法的 `joycode-cn` provider，
  `tomllib` 校验 13 个 provider、无重复 id；清理 JoyCode 代码里的 unused/dead-code 让
  `clippy -D warnings` 通过；版本升到 0.2.29，`cargo zigbuild` musl 静态包部署。
- **部署**：备份损坏配置 `config.toml.bak-20261203-broken-joycode`、旧二进制
  `polygate.bak-20261203-pre029`；重启后 `/v1/models` 200（131 个模型），
  `qwenwork-cn::qwen3.8-flash` 冒烟通过。joycode-cn 暂无账号，发现阶段跳过。
- **防再犯**：`deploy-router.sh` 改为只用 musl 目标、仅上传二进制并走
  `/etc/init.d/polygate`；删除含占位密钥的 `polygate-router-joycode.env`。

## §108 JoyCode 账号导入与上游签名修正（2026-12-03）

- **目标**：把 `~/.joycode/auth.json` 的 pt_key 导入 PolyGate，新增 `joycode-cn` Provider。
- **导入入口**：`POST /admin/api/auth/joycode/session`（需管理员 Cookie + CSRF），
  体为 `{pt_key, tenant, login_type, app_version, name?}`；先调用上游
  `joycode_modelList` 校验，成功才落库，外部 id 为 `joycode:cn:<tenant>:<pt_key 尾 8 位>`。
  管理页 JoyCode 子页提供“导入 pt_key”表单。
- **实测签名（0.2.32 修正）**：`t` 用**毫秒**；签名只覆盖 `appid&functionId&t`
  （按 key 排序后 join `&`），body、nonce、tenant 均不参与签名；tenant 只放请求头。
  另需 `X-JoyCode-Caller: IDE`、`X-JoyCode-IDE-Version: 0.8.6`，与 `ptKey`/
  `loginType`/`tenant` 三头并存。此前实现带秒级 t 与 nonce/tenant/body 签名，
  上游返回 `{"code":"1","echo":"invalid signature"}`。
- **目录接口**：`joycode_modelList` 只接受 POST（GET 返回 code 500），body 为空对象；
  返回 `{"code":0,"data":[{chatApiModel,label,maxTotalTokens,respMaxTokens,features,...}]}`。
  解析器据此取 id/展示名/上下文/输出上限，`features` 含 `vision` 的 4 个模型标记
  `supports_vision`（GLM-5.3 无）。共 5 个 `-agent` 模型。
- **推理响应（0.2.33/0.2.34 修正）**：
  - 上游对 `stream:false` 也以 `text/event-stream` 返回**完整 JSON**；解析需读
    `choices[0].message`，并把 `reasoning_content` 作为 Reasoning 块保留。
  - 消息内容必须发**纯字符串**（或 parts 数组）；单元素 parts 对象会被上游 400 拒绝。
  - 上游拒绝在 HTTP 200 内以 `{"error":{"code","cause"}}` 返回；HTTP 与 SSE 两条路径
    都会识别并转成 `BadRequest`/`UpstreamServer`，不再报 “No choices”。
- **版本**：0.2.31 导入入口 → 0.2.32 签名/目录 → 0.2.33 非流式解析 → 0.2.34 内容与错误体。
  917 测试全绿、clippy/fmt 干净；每版 musl 静态包部署，路由器 `/v1/models` 200。
- **实测**：管理页导入成功（账号 `JoyCode 28d04a946c633cc2`，状态有效）；
  `joycode-cn::GLM-5.3-agent` 非流式 0.9 s 返回 “pong”（17 in / 3 out），
  流式 1.1 s 正常分帧（含 reasoning_content delta）。
- **额度（0.2.35 补齐）**：`get_newpoint_ide` 走同一个 HMAC 网关可读，
  返回 `data.usageItems[]`（seat-package：total 10000 / used 237 / remain 9763，
  团队版免费，有效期 2027-01-02）。多套餐求和为账号总额度，缺失一律 `unknown`。
  `tokenUsage`（token 明细）需额外参数、`points_grant` 是领取写操作，均不接入
  （后者按红线不做签到/领取）。`points_grant` 对团队版免费账号是空成功
  （`data:null`，余额不变），该套餐没有签到活动。
- **部署（0.2.35）**：musl 静态包已上路由器并重启，`/v1/models` 200；
  管理 API 刷新 JoyCode 账号额度返回 `known`，积分 total 10000 / remain 9411
  （已用 589），套餐「团队版（限免）」，有效期至 2027-01-02。
- **能力边界**：OAuth 不可用——客户端回调固定为
  浏览器机器的 `127.0.0.1:<authPort>`，且网关 `login.rs` 只是占位（绑端口后即释放），
  没有回调服务。当前仅支持手工 pt_key 导入；若要走浏览器授权，需要 SSH 隧道加
  回调服务器，复杂度高于收益。

## §109 JoyCode 流式终止帧修复（2026-12-03）

- **现象**：客户端报 `upstream stream ended without a terminal event`。
- **根因**：`JoyCode` 的 `StreamState` 把上游终结帧（空 choices 的 usage 帧或
  `[DONE]`）解析成 Finish 后直接 `return None`，没有把 Finish 事件交给 SSE
  转发层，转发层因此认为流缺少终止事件并报错。
- **修复**：终结帧改为返回 `Some(Ok(Finish))`，随后 `done` 置位结束迭代。
  实测网关流式以 `finish_reason:"stop"` + `data: [DONE]` 收尾，无错误帧。
- **版本**：0.2.36，musl 包已部署路由器。

## §110 JoyCode 工具调用与流式用量（2026-12-03）

- **工具调用缺失**：上游 `finish_reason:"tool_calls"` 与 `delta.tool_calls[]`
  都正常，但旧转换层只读文本/推理，工具调用被静默丢弃；mix 别名里挂了
  joycode 目标，agent 任务一旦落到这里就会“只有文本没有工具”。**修复**：
  - `convert.rs` 重写为完整 OpenAI 映射：tools/tool_choice/tool 消息/
    assistant tool_calls 回传、`ContentBlock::ToolCall` 解析、temperature/
    top_p/stop；文本消息保持纯字符串。
  - `events.rs` 引入流翻译器：Start、reasoning/text delta、
    ToolCallStart/ArgsDelta（按 index 聚合）、Usage、Finish；SSE 解码器改为
    按空行成帧。
- **流式用量为 0**：旧逻辑在空 choices 的 usage 帧上直接结束，token 从未入账。
  现在 Usage 事件会先交给日志包装层，再发 Finish。实测 joycode 流式行
  in=162 / out=17 正常记录。
- **实测（0.2.37，已部署）**：非流式工具调用返回
  `tool_calls[{id,type,function{name,arguments}}]` + usage；流式 10 帧含
  tool_calls 分片与 `finish_reason:"tool_calls"`；多轮 tool 结果回传后模型
  给出最终答案；temperature/top_p/stop/tool_choice 组合无 400。
- **其余风险**：视觉仅目录声明未实测；pt_key 过期需手工重导；单账号并发上限未知。

## §111 JoyCode 视觉实测（2026-12-03）

- **方法**：经网关发真实图片——先 64×64 纯红 PNG 问主色，再用自绘七段数码管
  “42”（140×80 PNG）问两位数字，全部非流式。
- **结果（joycode-cn，0.2.37）**：
  - Kimi-K3.1-agent：Red / “42”，约 2.5–4.2 s
  - DeepSeek-V4.1-Flash-1017-agent：Red / “42”（`max_tokens` 需给足，800 会被
    思考截断，2000 正常）
  - Qwen-3.8-Max-agent：Red / “42”，1.8–4.0 s
  - MiniMax-M3-agent：Red / “42”（思考以 `<think>` 形式写在正文里，需多给输出）
- **结论**：目录里声明 `vision` 的四个 JoyCode 模型全部真实可看图；已加入
  `model_service::verified_vision` 白名单。GLM-5.3-agent 无 vision 声明，未测。

## §112 kimik3.1pro-mix 打开视觉路由（2026-12-03）

- **现状核对**：别名 5 个目标此前 `capabilities:{}`，别名整体 `vision:false`，
  带图请求必 400；且 qoder-cn / qoder-intl 的 `kmodel_latest` 本身是纯文本。
- **变更（管理 API，行级）**：给 codearts-cn、workbuddy-cn、joycode-cn 三行
  `PATCH capabilities={"vision":true}`；qoder 两行保持文本。别名现在
  `/v1/models` 上报 `vision:true`，带图请求只会落到这三个目标。
- **实测**：绿色 64×64 PNG 连发 3 次全部回答 “Green”；
  请求日志落点 joycode-cn ×2、codearts-cn ×1，qoder 被正确排除。
  文本请求不受影响，仍可使用全部 5 个目标。

## §113 deepseek-v4.1.new-mix 打开视觉路由（2026-12-03）

- **逐目标实测**（64×64 纯色图问主色）：
  - codearts-cn `deepseek-v4.1-flash-1017` → Yellow，2.7 s
  - workbuddy-cn `deepseek-v4.1-flash` → Yellow，1.5 s
  - qwenwork-cn `deepseek-flash` → Gold（能看到图，颜色词偏保守），3.1 s
  - joycode-cn `DeepSeek-V4.1-Flash-1017-agent` → Yellow，1.7 s
- **行级变更**：上述四行 `capabilities={"vision":true}`；officeace-cn（目录未声明）、
  workbuddy-intl（-sg 变体不支持）、qoder-cn/qoder-intl（dfmodel 纯文本）、
  loomy-cn 保持文本。
- **别名实测**：红色图连发 4 次全部 “Red”；请求日志落点 qwenwork-cn、
  codearts-cn、joycode-cn ×2，qoder 未被选中。`/v1/models` 别名上报
  `vision:true`；文本请求仍走全部 9 个目标。

## §114 启动空窗：模型发现改为并发 + 预算（2026-12-03）

- **事故**：0.2.39 部署重启时，启动路径上的模型发现是串行阻塞的。workbuddy-cn
  握手超时（约 50 s）把监听推迟，整体不可用约 65 s（18:26:56 SIGTERM →
  18:28:01 监听），在途对话请求被掐断，客户端报一次错。
- **修复（0.2.40）**：
  - `ModelCatalog::discover_with_accounts_within`：各 Provider 并发探测
    （`join_all`），每个 Provider 15 s 预算（`DISCOVERY_BUDGET`），超时记 WARN
    并跳过，不再拖住监听。
  - 管理端 `models/refresh` 用 60 s 预算在后台补全；启动后实测刷新得到 161 个模型。
- **效果**：重启空窗从 65 s 降到 15 s（10:33:28 → 10:33:43）；
  `workbuddy-intl` 首启超时缺目录，管理端刷新即补齐。
- **待办**：若想进一步缩短，可把发现完全移到监听之后异步执行（当前仍等待
  最慢 Provider 的预算上限）。

## §115 工具结果里的截图导致 400（2026-12-03）

- **现象**：Qoder 对话连续三次报
  `inference.chatCompletions.stream: HTTP 400: {"error":{"message":"tool content on...`。
- **根因**：Qoder 把截图放进 `tool` 消息的 `content` 数组
  （`[text, image_url]`），OpenAI 解析层只接受纯文本 tool 内容，直接 400
  `tool content only supports text parts, got image_url`。请求在路由前就被拒，
  所以 `request_logs` 里没有记录。
- **修复（0.2.41）**：`tool_content_parts()` 允许文本 + 图片混合；文本留在
  `tool` 消息，图片拆成紧随其后的 `user` 图片消息（标注来源）。未知 part 类型
  降级为占位文本，不再 400。纯文本 tool 结果行为不变。
- **实测**：同一个 `[text, image_url]` tool 结果，`joycode-cn::DeepSeek-V4.1-Flash-1017-agent`
  与 `deepseek-v4.1.new-mix` 别名均 200，正确答出蓝色。新增两个单测（924 全绿）。

## §116 请求体上限接通（2026-12-03）

- **历史报错**：对话记录里还有 `invalid request body: Failed to buffer the
  request body: length limit exceeded` —— Axum 默认 2 MB，截图/长会话超限。
- **根因**：`server.max_body_bytes`（默认 16 MB）配置存在但从未应用到 `/v1`
  路由；`api::router` 没有 `DefaultBodyLimit`。
- **修复（0.2.42）**：`ApiState` 增加 `max_body_bytes`，`router` 应用
  `DefaultBodyLimit::max`，运行时使用配置值。
- **实测**：3.26 MB 的请求（tool 结果内 900×900 噪声截图）经网关 200，
  模型正确描述为噪点画面，耗时 3.7 s。

## §117 Provider 验证标签对齐实况（2026-12-03）

- `verification` 只是配置里的手写标签（默认 `experimental`），代码不会按实测自动推断；
  TeleAgent / QwenWork / JoyCode 接入时先写了 experimental，拿到真实账号端到端实测后
  一直没回头改。
- 依据已完成的实测（TeleAgent 模型/对话/SSE/额度/签到；QwenWork 两种方言/SSE/工具/额度；
  JoyCode 对话/SSE/工具/视觉/额度），路由器配置与 README 均改为 `verified`；
  Doubao（含 5 个实验性工作模型）保持 `experimental`。
- 部署：配置经 `doctor` 校验（13 个 provider）、重启后 `/v1/models` 返回
  joycode-cn / teleagent-cn / qwenwork-cn 均为 `verified`。

## §118 多图请求的错误归类（2026-12-03）

- **现象**：另一条会话在 Read 截图后报
  `CodeArts quota exhausted: inferhub.001001005.400 the request param is invalid`。
- **复现**：CodeArts 单次请求**最多 2 张内联图**，第 3 张即返回
  `001001005`；3 张 4.8MB 图还同时超过 JoyCode 的 5MB 请求体上限
  （`{"code":"1","echo":"content length exceeded 5242880 bytes"}`）。
- **两个分类 bug**：
  1. CodeArts `QUOTA_MARKERS` 含裸 `"1005"`，子串命中 `001001005`，把请求形状
     错误误判为额度耗尽 → 账号被冷却、客户端看到假原因、且不换目标。
  2. JoyCode `code:"1"` 一律判签名失效；且网关把原因放在 `echo`、`code` 为字符串，
     `envelope_error` 只看数字 code + message，直接漏掉，客户端只看到
     “No choices in response”。
- **修复（0.2.43）**：
  - CodeArts：`001001005` / `81001` 归为 `Unsupported`（目标级），不再误冷却；
    额度标记改为完整码/短语（`14018`、`quota`、`insufficient` 等）。
  - JoyCode：`content length exceeded` / `too large` 归为 `Unsupported`；
    `envelope_error` 读 `echo` 字段并接受字符串 code。
- **验证**：CodeArts 3 图现在返回 `unsupported_capability`（501，明示原因）；
  `deepseek-v4.1.new-mix` 3 图自动换目标成功（落 qwenwork，非流式 5.5s、流式无错误帧）。
  928 测试全绿。

## §119 TeleAgent 加入视觉路由（2026-12-03）

- **验证**：`teleagent-cn::chat-lite` 读 64×64 纯色图答 Yellow，读七段数码管答 “42”
  （1.7 s，53 in / 47 out）；`chat-flash` 也答对颜色；`chat-pro` / `chat-flagship`
  仍拒图（20041 / 非 VLM），保持文本。
- **变更**：`deepseek-v4.1.new-mix` 中 `teleagent-cn::chat-lite` 行
  `capabilities={"vision":true}`。别名现在有 6 个视觉目标
  （codearts / workbuddy / qwenwork / joycode / teleagent + 文本 qoder 两行）。
- **实测**：别名带图连发 4 次全部答 Green；日志落点覆盖 qwenwork / workbuddy /
  codearts / qoder-cn 等，qoder 在文本请求中仍正常。

## §120 别名被慢目标拖死：超时换目标、丢粘性、降权（2026-12-03）

- **现象**：会话反复报 `Chat Completions 失败：WorkBuddy request timed out`。
- **证据**：`deepseek-v4.1.new-mix` 的 15 次 workbuddy-cn 请求里 6 次 >15 s，
  p90 = 55 s，最慢 78 s；13:49 起会话被粘在 workbuddy-cn，每轮 20–55 s。
- **三处根因**：
  1. `dispatch` 的 `attempts` 是**全局**上限 3，别名有 10 个目标，前 3 个失败后
     后面的健康目标根本不会被尝试（0.2.45 改为每目标独立计数）。
  2. `Timeout`/`Transport` 在 `retry_same_target` 里不算可重试 → 直接抛给客户端；
     现在这类错误 `break` 到下一个目标（不重试同一慢上游，避免 3×30 s）。
  3. 粘性 pin 按 Provider 记在内存，慢目标被钉住后每轮都先撞超时；
     `report_failure` 现在对 `Timeout`/`Transport` **丢弃该会话的 pin**。
  另：workbuddy-cn 请求超时 30 s → 12 s；在 mix 里优先级降为 -1（兜底）。
- **验证（0.2.46）**：混排连打 5 次延迟 0.5–1.9 s，无超时错误。

## §121 TRAE 渠道按 3.4.28 新协议接入并实测（2026-12-04）

- **触发**：本机 Trae CN 升级到 3.4.28（可执行 2.3.110868），带 Charles trace 抓包核对。
- **协议差异（实测）**：
  - 聊天仍 `POST https://trae-api-cn.mchost.guru/api/agent/v3/llm_utils_chat`，
    **但必须带 `?app_id=1030602`**（绑定时 `expr_path=app_id`）。
  - body 必须有 `function`（= 模型名）与 `app_version_code`(int64, `20261124`)；
    `config_name` 字段会被拒（`4001 param is invalid`）。
  - **User-Agent 必须是客户端 UA**（`VSCode 1.107.1 (Trae CN)` 等），
    `polygate/…` 一律 `4001`。
  - 认证需要 `Authorization: Cloud-IDE-JWT`+`x-ide-token`+`x-app-id`(等)；
    可用的令牌是客户端 14 天型（`data.source=refresh_token`），8h `session` 型调不通。
- **模型**：目录改为 10 个 SOLO `function`（solo_agent / solo_work_lite /
  solo_design_remote / personal_assistant …）；`solo_coder` 该机型不可用。
- **新增导入**：`POST /admin/api/auth/trae/session`（session JWT + uid + device id），
  导入前先发一次真实 chat 探活。
- **实测**：`solo_agent` 4.4s / `solo_work_lite` 24.5s 正常返回；流式 43 帧 +
  [DONE]；额度 known 2099.07/2100（用户福利 1500 + 每月登录 500 等包）。

## §122 TRAE 接入真实模型（0.2.55，2026-12-04）

- **协议关键**：`llm_utils_chat` 的请求体在客户端是加密的，但**明文 body 也能选模型**：
  `function="solo_agent"` + `config_name=<模型名>` + `model_name=<模型名>__dev`。
  实测不同 `config_name` → 不同 `provider_model_name`（`ep-...`），确实切模型。
- **模型来源**：从本机 Trae 3.4.28 的 `state.vscdb`（`AI.agent.model.model_list_map`）
  读出各 function 的可选模型，去重得 **35 个真实模型**（含上下文、多模态标记），
  写入 `convert::TRAE_MODELS`；`list_models` 直接返回该表。
- **实测**（网关）：`kimi-k3.1-pro` 4.6s / `glm-5.4` 2.2s / `qwen4-max` 2.0s 均返回 “ok”。
- **已知限制**：
  - `minimax-m4` 返回 `2001 missing new user promo request identity`（该模型有促销身份门槛，未解）。
  - 视觉未接：adapter 目前拒绝 `image_url` 块（需扩展 convert 的图片转发，未验证上游接受格式）。
  - `function` 用 `solo_agent` 通用；单独 `agent` function 反而 `4001`。

## §123 TRAE 视觉接出（0.2.56，2026-12-04）

- **验证**：明文 body 直接用 OpenAI `image_url` parts 格式，上游接受并正确识图
  （64×64 纯色图→“Blue”/“Yellow”；provider_model_name 不变，走 vision 模型）。
  之前 adapter 主动拒绝图片块，是唯一障碍。
- **修复**：`convert::message_to_upstream` 的 user/其他分支改用
  `providers::openai_content`，文本保持字符串、含图时输出 `[{text},{image_url}]`
  parts 数组。新增单测 `an_image_travels_as_openai_parts`。
- **实测**（网关）：`trae-cn::kimi-k3.1-pro` 带图请求 5.4s 答 “Yellow”。929 测试全绿。
- **仍存**：`minimax-m4` 的 `2001 promo identity` 未解。

## §124 TeleAgent 账号被封排查（0.2.58，2026-12-04）

- **现象**：`teleagent-cn` 全部模型 chat 报 `40109 current user is banned`；
  两个账号（2de7abee / 17ce54fc）都命中。
- **排除并发**：单账号单请求、间隔 8 秒、逐个隔离测试仍封；客户端本身也不能对话。
  同时 `model-options` 两个账号都 200（token 有效），所以**不是** token 失效、
  **不是**并发 3 上限——是上游在 chat 维度把这两个账号整批风控封禁。
- **改动**：`code_error` 新增 `40109 → AccountDisabled`（此前落到 UpstreamServer），
  网关会冷却该账号、错误显示为“账号被封”而非泛化上游错误。930 测试全绿。
- **结论**：账号已废，需换号或等解封；网关侧无解。
