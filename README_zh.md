# agstew — Agent Steward

[English](./README.md) | 简体中文

`agstew`（**Ag**ent **Stew**ard）是一个让多个 CLI 编程 Agent 并肩工作的终端工作台——支持 **Claude Code、Antigravity（`agy`）、Codex、OpenCode**（以及普通 Shell）——由一个 **Main** 主任务把工作分派给子任务，子任务汇报时再把它唤醒。

它像 `tmux` 一样是常驻的终端复用器（会话驻留在后台 Daemon，随时脱离、随时重连），再加上一套轻量的**纯文本协同协议**：子任务通过信箱汇报，Main 通过各 Agent 原生的机制被唤醒，绝不会背着你往终端里敲字。

![agstew 工作台：上方任务卡片，下方实时 Agent 会话](./docs/images/overview.svg)

---

## 亮点

- **每个标签页一个 Main + 多个子任务**——每个标签页是一个工作组，包含一个 🏠 **Main** 主任务和任意多个子任务（`t2`、`t3`……）。Agent 自己用 `agstew spawn` 派生子任务；你也可以在 `＋` 卡片上手动创建。
- **原生唤醒，不往 stdin 塞字**——子任务用 `agstew report` 把进展、阻塞或结果写进信箱。Claude 的 `Monitor` 流式读取 `agstew watch`，`agy` 用 Background Task 挂起 `agstew wait`，其他 Agent 用 `wait` / `inbox`。`agstew reply` 通过信箱答复阻塞中的子任务。
- **常驻 Daemon + 热重载**——PTY、屏幕、布局和信箱都在后台 Daemon 里。`agstew reload` 把它**原地**升级到新安装的二进制，**所有会话照常运行**。
- **卡片 + 分页会话**——工作组标签页用红点 `●` 提示你尚未查看的更新（汇报、任务完成或阻塞等）；任务卡片标明每个任务使用的 Agent（`Claude Code`、`Codex`、`Antigravity`、`OpenCode`、`Shell` 等），并按宽度自动换行；已 Pin 的会话按**页**显示，支持上下分屏、拖动边框调整大小，以及用**多页布局浮窗**跨页编排会话。
- **按需为任务开 Git Worktree**——勾选即可让子任务拥有独立分支和目录；任务关闭时自动清理干净的 Worktree，`.worktreeinclude` 可把 `.env` 等文件复制进去。
- **零配置上下文注入**——协同指令编译在二进制内，按窗格注入（PATH Shim / `SessionStart` 钩子），agstew 之外的终端不受影响。新 Agent 写一个 JSON 文件即可接入。
- **防误触**——改布局、关闭、新建等快捷键都在 tmux 式 `Ctrl-b` 前缀之后，误敲字符不会造成破坏。内置 6 套配色主题。

| 多页布局浮窗 | 右键菜单（Violet 主题） | 新建任务（含 Worktree） |
|---|---|---|
| ![多页布局浮窗](./docs/images/page-layout.svg) | ![右键菜单](./docs/images/context-menu.svg) | ![新建任务面板](./docs/images/new-task.svg) |

---

## 安装

提供 macOS（Apple Silicon / Intel）与 Linux（x86_64 / ARM64）的预编译二进制：

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Kralite/agstew/releases/latest/download/agstew-cli-installer.sh | sh
```

这样就装好了：安装脚本会把 `agstew` 放到 `~/.local/bin` 并加入 `PATH`，其余配置（窗格 Shim，以及使用 agy 时的钩子）在首次启动时自动完成。打开一个新终端，运行 `agstew agents` 即可查看检测到了哪些 Agent。你想使用的 Agent CLI（`claude`、`codex`、`agy`、`opencode`）也需要在 `PATH` 中。

## 快速开始

```bash
cd ~/code/my-project
agstew            # 启动 Daemon 并打开 TUI；Main 窗格是一个 Shell
claude            # 在 Main 窗格里运行你的 Agent，它会自动拿到协同指南
```

然后直接让 Main 并行干活，例如：*"把这次重构拆成 API 和测试两个任务并行做。"* Main 会派生子任务（`agstew spawn --agent claude --prompt …`）、挂上 `agstew watch`，在子任务汇报 `done` 时被唤醒——并会等子任务的输出完全停下来后再总结。

你也可以自己建任务：点 `＋` 卡片（或 `Ctrl-b c`），右键它可一键创建 Claude / Codex / Antigravity / OpenCode / Shell 任务，或在另一个终端执行 `agstew spawn`。

### 常用按键

| 按键 | 作用 |
|---|---|
| 点击卡片 / `Enter` | 预览或聚焦其会话；点击窗格内部即可直接输入（`Ctrl-\` 退出输入） |
| `Ctrl-b c` / `x` / `r` / `p` | 新建 / 关闭 / 重命名 / Pin 切换（前缀：先按 `Ctrl-b` 再按键） |
| `Ctrl-b s` / `u`，`Ctrl-b <` / `>` | 并入聚焦列分屏 / 拆出，左右移动会话列 |
| `[` `]`，`w` | 上一页 / 下一页会话，多页布局浮窗 |
| 拖动卡片 / 窗格标题 / 边框 | 排序、移动或分屏会话，调整列宽与窗格高度 |
| `Cmd+C` 或右键 → Copy | 复制选中文本（选中后也会自动复制） |
| `?` / `S` | 快捷键面板 / 设置（主题、空闲阈值、默认 Pin……） |
| `Ctrl-b q` 或 `⎋` | Detach——一切仍在 Daemon 中运行 |

完整说明见 [docs/tui-and-layout_zh.md](./docs/tui-and-layout_zh.md)。

### 升级 agstew

```bash
agstew update              # 下载最新发布版，校验 SHA-256，替换二进制并热重载 Daemon
agstew update --check      # 只显示“当前版本 → 最新版本”（或“已是最新”）
```

`agstew update` 会保留全部会话（把运行中的 Daemon 热重载到新二进制）；下载、校验或自检任一步失败时，现有安装都不会被改动。手动重新运行安装脚本再执行 `agstew reload` 效果相同。

查询最新版本时先请求 GitHub API，失败后再从 `https://github.com/Kralite/agstew/releases/latest` 的重定向中读取 tag。匿名 API 每个出口 IP 每小时只有 60 次额度（共享 NAT、公司网络很容易耗尽）；设置 `GH_TOKEN` 或 `GITHUB_TOKEN`（任意 GitHub token 即可）就会改用你自己的额度。token 只发送给 `api.github.com`，也不会出现在任何输出中。两种方式都失败时，报错会说明是被 GitHub 限流（以及额度何时重置）还是网络不可达，并给出处理办法（token、用 `HTTPS_PROXY` 走代理）。端点覆盖变量见 `agstew update --help`。

`agstew start` / `stop` / `restart` 是常规的生命周期三件套；`stop` 与 `restart`（= stop + start）会关闭全部会话。早于热重载功能的旧 Daemon 需要先执行一次 `agstew restart`。

---

## CLI 速查

任务 ID 按工作组划分（`g2.t3`）；在窗格内或配合 `-g` 时，短编号 `t3` 处处可用。执行 `agstew <命令> --help` 查看全部参数与示例。

| 命令 | 说明 |
|---|---|
| `agstew` / `agstew tui` | 打开或重连 TUI |
| `agstew start` / `stop` / `restart` | 启动 / 停止 / 先停再启 Daemon（stop 与 restart 会关闭全部会话） |
| `agstew reload` | 热重载到已安装的新二进制，保留全部会话 |
| `agstew group new --name <n> [--agent <id>]` | 新建工作组标签页；工作组跟随 Main 终端所在目录 |
| `agstew spawn -t "..." [--agent <id>] [--prompt "..."] [--worktree <名称>] [--pin\|--no-pin] [-- <cmd>]` | 派生子任务（在任务内部派生时默认不 Pin） |
| `agstew report [-s working\|blocked\|done] "<消息>"` | 向父任务信箱汇报 |
| `agstew card [--title …] [--status …] [--summary …]` | 修改任务卡片（原 `agstew update`，旧写法带卡片参数时仍会自动转发） |
| `agstew update [--check]` | 自升级到最新发布版并热重载 Daemon |
| `agstew watch` / `agstew wait --any` | 流式事件（Claude `Monitor`）/ 阻塞到下一个事件（`agy` Background Task）；`event=status status=idle` 表示子任务未汇报就安静下来了 |
| `agstew status` / `inbox` / `logs <id> --tail 30` | 纯文本状态、未读消息、剥离 ANSI 的输出尾部 |
| `agstew screenshot [-g <组>] [-f text\|ansi\|svg] [-o <文件>] [动作…]` | 不需要终端即可截取 TUI 画面：默认只读；动作（`key:C-b c`、`click:@文本`、`wait:<文本>` 等）会真实驱动 TUI，用来截取弹窗和菜单 |
| `agstew reply <id> "<消息>"` / `send <id> "<文本>"` | 答复阻塞中的子任务 / 向运行中的任务输入并提交 |
| `agstew pin` / `unpin` / `layout …` / `kill <id>` | 会话区与布局控制、关闭子任务 |
| `agstew logs --daemon` / `--crash` / `--tui` | `~/.agstew/logs/` 下的诊断日志 |

## 支持的 Agent

| Agent | 唤醒机制 | 上下文注入 |
|---|---|---|
| `claude` | `Monitor` 流式读取 `agstew watch` | 窗格 Shim 追加 `--append-system-prompt` |
| `agy` | Background Task 挂起 `agstew wait --any` | `SessionStart` 钩子 |
| `codex` | `agstew wait --any` / `inbox` | 窗格 Shim 追加 `-c developer_instructions=…` |
| `opencode` | `agstew wait --any` / `inbox` | `OPENCODE_CONFIG_CONTENT` 中的 instructions |
| 自定义 | — | `~/.agstew/agents/<id>.json` |

---

## 文档

- [docs/architecture_zh.md](./docs/architecture_zh.md) —— Daemon/客户端分离、Crate 划分、PTY 管线、热重载、Git Worktree
- [docs/coordination-and-agents_zh.md](./docs/coordination-and-agents_zh.md) —— 信箱协议、任务 ID、上下文注入、Agent 适配与扩展
- [docs/tui-and-layout_zh.md](./docs/tui-and-layout_zh.md) —— TUI 布局、分页、分屏、菜单、主题与完整键鼠速查
- [docs/testing_zh.md](./docs/testing_zh.md) —— 端到端测试体系：隔离环境、模拟 Agent、唤醒矩阵、无头 TUI
- [CHANGELOG_zh.md](./CHANGELOG_zh.md) —— 各版本的更新内容
- [参与开发：CI 与发版](./docs/testing_zh.md#7-持续集成githubworkflowsciymlci-macosyml) —— 默认一切在 GitHub 上运行；维护者可把 macOS 部分放到 Mac 上跑（`scripts/ci-local.sh`、`scripts/release-macos.sh`）
- [AGENTS.md](./AGENTS.md)（仅英文）—— 面向在本仓库工作的 AI 编程 Agent 的工程规范

截图由真实的 TUI 渲染代码配合演示数据生成：`cargo run -p agstew-tui --example screenshots -- docs/images`。
