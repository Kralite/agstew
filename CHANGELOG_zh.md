# 更新日志

[English](./CHANGELOG.md) | 中文

## 0.1.3

- **任务卡片改为 4 行**：依次为标题；独占一行的任务目录（带 `⎇` Worktree 标记）；状态与 Agent（`▶ RUN · Claude Code`，普通 Shell 只显示状态）；最新动态，即启动命令、最近一次 `agstew card --summary`、report 或发给该任务的一行输入。终端较矮时先省去动态行。
- **状态栏不再与按键提示重叠**：工作组目录从左侧截短（`…/parent/dir`，保留最后一级目录），与 `Ctrl-b q Detach` 之间始终留出空格；剩余宽度连 12 列都不够时，改为让出提示。宽度按显示列计算，中文和 emoji 路径同样对齐。
- **新增 `agstew screenshot`**：无需终端即可把 TUI 截成 text、ANSI 或 SVG（`--size`、`--group`、`--format`、`-o`），使用与 `agstew tui` 相同的渲染代码连接正在运行的 Daemon。不带输入动作时严格只读（不会把工作组标记为已查看）；带动作（`key:`、`type:`、`click:`、`resize:`、`wait:` 等，或 `--script`）时先操作 TUI 再截屏。详见 `agstew screenshot --help`。
- **README 重写**：新增特性、概念（Daemon、工作组、任务、会话、会话页）与功能点章节，并入 CLI 参考和 Agent 支持表，截图放在其所展示的功能旁边。
- **发布包**现在统一附带英文 `CHANGELOG.md`（0.1.2 的部分发布包带的是 `CHANGELOG_zh.md`），Release 说明取自英文 changelog 段落。资产名、校验和与安装脚本不变，从 0.1.2 执行 `agstew update` 照常可用。
- 维护者向：CI 分为 Ubuntu 与 macOS 两个工作流；发版改为手动触发（`gh workflow run release.yml`），并可选择在维护者的 Mac 上构建 macOS 包（`scripts/release-macos.sh`，见 AGENTS.md 第 3 节）；修复 Linux 上偶发的 "Text file busy" 测试失败。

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
