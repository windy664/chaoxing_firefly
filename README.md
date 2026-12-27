# lumen-openai

把「基于会话的校园 AI 网页对话接口」封装成 **OpenAI 兼容 HTTP 网关**（Rust）。
客户端只需要说 OpenAI 协议，网关负责登录、Cookie 续期、会话复用、SSE 翻译。

- `GET /v1/models`
- `POST /v1/chat/completions`（流式 / 非流式）
- `GET /health`

仓库里**不包含**目标站点的品牌名、域名、账号、Cookie 或任何个人信息：
所有部署相关取值都来自环境变量，CI 会扫描已跟踪文件做脱敏检查。

## 快速开始

```bash
export LUMEN_UPSTREAM_BASE=https://your-upstream-host
export LUMEN_PASSPORT_BASE=https://your-login-host   # 可省略，默认同上
export LUMEN_PHONE=...                               # 仅首次登录需要
export LUMEN_PASSWORD=...

cargo build --release
./target/release/lumen
```

首次启动会登录并把 Cookie 写到 `~/.cache/lumen-openai/cookies.json`（0600）；
之后即使不提供账号密码，也会优先复用 Cookie，失效时才会重新登录。

```bash
curl -s http://127.0.0.1:8404/v1/models

curl -s http://127.0.0.1:8404/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"your-model-slug",
       "messages":[{"role":"user","content":"只回复OK"}]}'

curl -N http://127.0.0.1:8404/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{"model":"your-model-slug","stream":true,
       "messages":[{"role":"user","content":"用一句话介绍你自己"}]}'
```

OpenAI 客户端把 `baseURL` 指到 `http://127.0.0.1:8404/v1`，key 填任意非空值
（若设置了 `LUMEN_API_KEY`，则必须填这个值）。

## 模型命名

`/v1/models` 的 `id` 是上游模型显示名的 slug（小写、非字母数字换成 `-`），
同时返回 `upstream_id` / `upstream_name` 便于核对。

- 请求里可以写 slug：`your-model-slug`（以 `/v1/models` 实际返回为准）
- 也可以写原始显示名
- 也可以写上游 id
- 不传 `model` 时使用列表第一项；可用 `LUMEN_DEFAULT_MODEL` 固定

未知模型会返回 400 并列出可用值。上游本身对非法模型不报错（会静默回退），
网关选择在入口处严格校验，避免「以为换了模型其实没换」。

## 请求扩展

标准 OpenAI 字段之外，`/v1/chat/completions` 还接受：

| 字段 | 作用 |
|---|---|
| `thinking: bool` | 强制打开/关闭思考档位 |
| `reasoning_effort` | `none`/`minimal` 关闭思考，其它值打开 |
| `mode: "chat" \| "task"` | `task` 走上游技能/工具链 |
| `skill_ids: [string]` | 上游技能 id 列表（自动切到 `task`） |
| `session_id: string` | 显式复用一个上游会话 |

也可以用请求头 `X-Lumen-Session: <id>` 指定会话；显式会话优先于自动复用。

### 会话复用

OpenAI 客户端每轮都重发完整历史，而上游是会话式接口。网关用
「模型 + system 提示 + 第一条 user 消息」的指纹做内存映射：

- 首次见到该对话：创建上游会话，并把历史拍平成一段 prompt；
- 后续轮次：复用同一上游会话，只发最后一条 user 消息；
- 映射默认保留 1 小时、最多 512 个对话（`LUMEN_SESSION_TTL_SECS` /
  `LUMEN_SESSION_CACHE_MAX`），进程重启即丢失，下一轮会重新创建会话。

如果客户端自己管理会话，直接传 `session_id` 即可完全绕过缓存。

## 配置

| 环境变量 | 默认 | 说明 |
|---|---|---|
| `LUMEN_UPSTREAM_BASE` | 必填 | 目标站点根 URL |
| `LUMEN_PASSPORT_BASE` | 同上 | 登录服务根 URL |
| `LUMEN_PHONE` / `LUMEN_PASSWORD` | 空 | 登录凭证；有有效 Cookie 时可不填 |
| `LUMEN_COOKIE_FILE` | `~/.cache/lumen-openai/cookies.json` | Cookie 缓存（0600） |
| `LUMEN_ADDR` | `127.0.0.1:8404` | 监听地址 |
| `LUMEN_API_KEY` | 空 | 设置后要求 `Authorization: Bearer <key>` |
| `LUMEN_DEFAULT_MODEL` | 列表第一项 | 默认模型 |
| `LUMEN_TIMEOUT_SECS` | `180` | 上游非流式请求超时 |
| `LUMEN_MODEL_CACHE_SECS` | `60` | 模型列表缓存时间 |
| `LUMEN_SESSION_TTL_SECS` | `3600` | 会话映射空闲寿命 |
| `LUMEN_SESSION_CACHE_MAX` | `512` | 会话映射上限 |

生产环境建议把变量放进权限 600 的 EnvironmentFile，由 systemd 加载
（见 `deploy/lumen-openai.service`）。

## 上游行为与已知限制

- **上游不返回 usage**：网关按字符数估算 `usage`，并标记
  `"lumen_usage_estimated": true` / `"estimated": true`，不能当账单。
- **响应不回显模型名**：只能保证请求侧传了正确的模型 id，无法从上游响应反证路由。
- **意图路由可能截胡**：部分问题会被上游转到别的应用并返回错误。
  网关把这类事件翻成 `upstream_error`：非流式返回 502 JSON，流式先发一个
  `{"error":...}` 事件再发 `[DONE]`。
- **单账号**：所有请求共用一份登录态；并发能力取决于上游（实测短请求
  20 并发无 429，但不要在生产账号上无上限压测）。
- **不支持图片/文件**：消息里出现 `image_url` 会明确返回 400。
- **只读**：不要把加好友、提交作业、发消息等写操作交给模型自动执行。
- 短问答 TTFT 约 2–3 秒，思考档位额外约 5 秒；适合异步/后台调用。
- 上游会话会按对话累积历史，网关重启或映射过期后会新建会话；长期运行可
  定期在网页端清理历史。

## 安全与脱敏

- 凭证、域名、Cookie 只从环境变量/本地缓存读取，**不要提交**；
  `.gitignore` 已排除 `.env`、Cookie 文件。
- 日志只记录模型、字符数、耗时，不记录 prompt、回答或凭证。
- `tools/desense_scan.sh` 扫描已跟踪文件中的品牌名、手机号、JWT、邮箱等；
  CI 的 `Desensitization scan` 作业每次 push / PR 都会跑。
  本地可执行：

  ```bash
  bash tools/desense_scan.sh
  ```

## 开发

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

测试包含一个进程内 mock 上游，覆盖登录、Cookie 落盘、模型列表、
非流式/流式对话、会话复用、API key 与上游错误事件；不需要真实凭证。

## 许可

MIT，见 `LICENSE`。
