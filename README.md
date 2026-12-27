# lumen-openai

把「会话式校园 AI 网页对话」封装成 **OpenAI 兼容网关**（Rust）。

实现方式：以 `polymas-openai` 的 Rust 代码为基底整体复制，保留它的
OpenAI 协议层、工具调用标签协议、历史裁剪、思考链闸门、日志和 400+ 条判据；
只替换上游适配层（`src/firefly/`）与入口、登录方式。

## 能做什么

- `GET /v1/models`、`GET /v1/health`、`POST /v1/chat/completions`
- 流式 / 非流式 OpenAI 响应
- 标准 `tools` / `tool_calls`（底层仍走参考实现的 `<tool name="...">` 标签协议）
- 思考内容 `reasoning_content`、思考链闸门、markdown/JSON 草稿清理
- 历史裁剪（头 40% + 尾 60%）、token 估算、按请求日志
- 上游登录（AES 表单）、Cookie 缓存（0600）、401 自动重登
- 模型列表自动探测；模型名 slug 化，同时接受显示名/上游 id

## 构建 / 运行

```bash
export LUMEN_UPSTREAM_BASE=https://your-upstream-host
export LUMEN_PASSPORT_BASE=https://your-login-host   # 可省略，默认同上
export LUMEN_PHONE=...                               # 仅首次登录需要
export LUMEN_PASSWORD=...

cargo build --release
./target/release/lumen
```

默认监听 `127.0.0.1:8404`（可用 `LUMEN_ADDR` 改）。首次启动会登录并把 Cookie
写到 `~/.cache/lumen-openai/cookies.json`（0600），之后优先复用缓存。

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

OpenAI 客户端把 `baseURL` 指到 `http://127.0.0.1:8404/v1`。若设置了
`LUMEN_API_KEY`，客户端必须带 `Authorization: Bearer <key>`。

## 模型

`/v1/models` 会列出：

- 默认项 `polymas`（参考实现沿用的常量，实际映射到上游列表第一项；
  `model` 省略 / `auto` / `polymas` 都等价）
- 上游模型：`id` 是显示名 slug（如 `vendor-model-4-1-flash`），
  同时接受原始显示名和上游 id

未知模型直接报错，不会静默回退。

## 请求扩展

标准字段之外还接受：

| 字段 | 作用 |
|---|---|
| `thinking: bool` | 强制打开/关闭思考档位 |
| `reasoning_effort` | `none`/`minimal` 关闭思考，其它值打开 |
| `mode: "chat" \| "task"` | `task` 走上游技能/工具链 |
| `skill_ids: [string]` | 上游技能 id（自动切 `task`） |

`tools` 是标准 OpenAI 格式：网关会把工具清单渲染进提示词，解析模型返回的
`<tool ...>` 标签，再翻成标准 `tool_calls`；客户端回灌 `role: "tool"` 后继续下一轮。

## 配置

| 环境变量 | 默认 | 说明 |
|---|---|---|
| `LUMEN_UPSTREAM_BASE` | 必填 | 目标站点根 URL |
| `LUMEN_PASSPORT_BASE` | 同上 | 登录服务根 URL |
| `LUMEN_PHONE` / `LUMEN_PASSWORD` | 空 | 登录凭证；有有效 Cookie 时可不填 |
| `LUMEN_COOKIE_FILE` | `~/.cache/lumen-openai/cookies.json` | Cookie 缓存（0600） |
| `LUMEN_ADDR` | `127.0.0.1:8404` | 监听地址 |
| `LUMEN_API_KEY` | 空 | 设置后要求 Bearer key |
| `LUMEN_DEFAULT_MODEL` | 列表第一项 | 默认模型 |
| `LUMEN_TIMEOUT_SECS` | `180` | 上游请求超时 |
| `LUMEN_MODEL_CACHE_SECS` | `60` | 模型列表缓存 |
| `LUMEN_WORKERS` | `1` | worker 数（1–16） |

参考实现遗留的 `POLYMAS_*` 开关仍然生效（工具压缩、思考封顶、历史预算、
日志路径等）；不设置时按参考实现的默认值运行。

## 上游适配（`src/firefly/`）

- 每个 chat 请求：`POST /api/sessions` 新建会话 → `POST /api/chat/stream`
  → 读完 `done` 后 best-effort `DELETE /api/sessions/chat/{id}`。
  这样不依赖上游会话历史，客户端每轮自带完整 messages，也不会在账号里堆会话。
- SSE 事件：`delta` → 正文；`reasoning*` → 思考；`done` 收尾；`error` → 502/错误帧；
  `title/search_*/tool_*` 忽略（工具由网关侧协议处理）。
- 上游不返回 usage：参考实现按字符估算，并继续沿用其日志与统计口径。

## 测试

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

- 400+ 条从参考实现带来的判据（含 fixtures / 变异数据）继续运行。
- `tests/firefly_gateway_e2e.rs`：进程内 mock 上游，覆盖登录、Cookie、
  模型列表、非流式、流式、`thinking`/`task` 透传和工具协议往返。无需真实凭证。

## 脱敏

- 仓库内不写目标站点品牌名、域名、手机号、Cookie 或账号。
- 所有部署取值走环境变量；Cookie 缓存 0600。
- `tools/desense_scan.sh` 扫描已跟踪文件，CI 的 `Desensitization scan` 每次
  push / PR 都会跑。

## 许可

MIT，见 `LICENSE`。
