# 更新日志

[English](./CHANGELOG.md) | 中文

## 0.1.2

- **任务卡片显示 Agent 名称**：卡片第二行开头标出运行该任务的 Agent（`Claude Code · …`、`Codex · …`、`Antigravity · …`、`OpenCode · …`、`Shell · …`；自定义适配器显示其 id）。卡片较窄时标签会缩短或省略，保证标题和摘要的空间。
- **TUI 显示版本号**：左上角品牌标签显示 `agstew v0.1.2`，取自构建时的版本号；标签栏放不下时退回为 `agstew`，不会把工作组标签挤出屏幕。
- **未读更新红点**：工作组标签和卡片上的 `✉N` 计数换成了红点 `●`：后台工作组在你上次查看之后有新动态（report 或退出事件送达其 Main，或某个任务结束了一段忙碌），就在它的标签上显示红点；切换到该组后消失。已读状态保存在 Daemon 中，所有连接的 TUI 看到的一致，`agstew reload` 后依然保留。`!N`（阻塞）保持不变。
- **`agstew update` 应对 GitHub 限流**：GitHub API 被限流或不可达时，改从发布页读取最新版本。API 请求会使用 `GH_TOKEN` / `GITHUB_TOKEN`（只发送给 `api.github.com`）。所有查询都失败时，错误信息会区分限流（附重置时间）、token 无效与网络问题，并给出处理办法。

## 0.1.1

- 首次启动自动完成设置：用安装脚本安装后无需再执行 `agstew install`。
- 文本框光标编辑、report 兜底机制、`agstew update` / `agstew card`、布局尺寸修复。

## 0.1.0

- 首个版本。
