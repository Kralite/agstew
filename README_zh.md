# agstew — Agent Steward

[English](./README.md) | 简体中文

`agstew`（**Ag**ent **Stew**ard）是一个让多个 CLI 编程 Agent 并肩工作的终端工作台——支持 **Claude Code、Antigravity（`agy`）、Codex、OpenCode**（以及普通 Shell）——由一个 **Main** 主任务把工作分派给子任务，子任务汇报时再把它唤醒。

它像 `tmux` 一样是常驻的终端复用器（会话驻留在后台 Daemon，随时脱离、随时重连），再加上一套轻量的**纯文本协同协议**：子任务通过信箱汇报，Main 通过各 Agent 原生的机制被唤醒，绝不会背着你往终端里敲字。

![agstew 工作台：顶部是 shop-api 与 web-ui 两个工作组标签页（都带红点，表示各有一条未处理的通知），右上角是通知铃铛；任务卡片（标题 / 目录 / 状态 · Agent / 最近活动）包括 Main（Claude Code）和分别运行 Claude Code、普通 Shell、Codex、Antigravity 的子任务，其中一个带 ⎇ api-refactor Worktree 标记；下方左侧是 Main 会话派生子任务并处理其汇报，右侧一列上下分屏显示两个子任务的会话](./docs/images/overview.svg)

*截图中是工作组 `shop-api`，旁边是第二个标签页 `web-ui`；两个标签页都带红点，因为各有一条未处理的通知（子任务完成），右上角的 `🔔` 统计其数量。Main（`t1`，Claude Code）在不同 Agent 上派生了子任务，其中一个使用独立 Worktree。子任务卡片位于实时会话上方；Main 的会话中，`agstew watch` 送达了一条 `done` 和一条 `blocked` 汇报，Main 用 `agstew reply` 作出答复。*

---

## 特性

- **后台常驻**——所有终端、屏幕内容、布局和信箱都保存在后台 Daemon 中，而不是 TUI 里。脱离 TUI（`Ctrl-b q`）或关闭终端窗口后 Agent 照常运行；之后再执行 `agstew` 即可回到同一状态，也可以同时挂载多个 TUI。
- **Main Agent + 多子 Agent**——每个工作组有一个 Main 主任务（steward），可以把工作分派给任意多个子任务（worker）。子任务向派生它的任务汇报，因此一个 Main Agent 可以同时调度多个并行工作的 Agent。
- **多种 Agent 支持**——内置 Claude Code、Antigravity（`agy`）、Codex、OpenCode 的适配器；任意命令或普通 Shell 都可以作为任务运行；其他 CLI Agent 只需在 `~/.agstew/agents/` 下写一个 JSON 文件即可接入，无需重新编译。
- **自动派生任务**——在 agstew 中启动的 Agent 会自动获得协同指南，因此能够自行拆分工作，用 `agstew spawn` 启动子任务（指定 Agent、提示词和可选的 Worktree），不需要你手动逐个创建。
- **任务间通信**——子任务用 `agstew report` 把进展、阻塞问题和最终结果写入父任务信箱；父任务通过 Agent 自身的机制（`agstew watch` / `agstew wait`）被唤醒，再用 `agstew reply` 或 `agstew send` 答复。agstew 不会背着你往终端里输入任何内容。
- **通知中心**——需要你处理的事集中在一处（`🔔`、`m`）：完成的工作和失败退出是 *info*（标签页和卡片上的红色 `●`），等你答复的问题和 Main 请你做的决定是 *decision*（`!N`）。终端里的输出不会产生通知，按 Enter 即可跳到对应任务。
- **多工作区**——每个工作组是一个独立的标签页，拥有各自的 Main 任务、子任务、布局和工作目录，不相关的项目或工作线可以在同一个 Daemon 中并行运行。
- **任务和会话的统一视图**——上半区为每个任务显示一张卡片（标题；工作目录；状态与 Agent；最近执行的命令或活动），下半区显示这些任务的实时终端。点击卡片即可预览或聚焦对应终端，任务状态与输出始终在同一处查看。
- **灵活布局**——会话按列排布，列内可上下分屏，可拖动边框调整大小，并可分布在多个会话页上；卡片和窗格可以拖放重排，也可以通过会话页布局浮窗或 `agstew layout` 调整。
- **Git Worktree**——可以为任务创建独立的 `agstew/<name>` 分支和 Worktree 目录（TUI 中勾选复选框，或命令行传 `--worktree`），使并行的 Agent 不会修改同一份检出。干净的 Worktree 在任务关闭时自动删除。
- **重启后恢复**——Daemon 持续保存工作组、任务、布局和屏幕内容的快照。电脑重启（或 Daemon 崩溃）后，`agstew` 会先询问是否恢复：ID、卡片和布局原样回来，Claude Code、Codex 和 `agy` 恢复到各自原来的会话，Shell 回放之前已上屏的历史，并重新打开 `vim` / `less` / `htop` 这类程序（其他命令只填到提示符上，绝不自动执行）。
- **热升级**——`agstew update` 下载新版本，并让运行中的 Daemon 在同一进程内切换到新二进制（对自行安装的二进制，`agstew reload` 完成同样的切换）；升级过程中所有终端、Agent 和布局都持续运行。
- **偏好留在你的机器上**——`agstew prefs append "..."` 记下你希望 Agent 遵循的做法（全局或按项目，保存在 `~/.agstew/` 下，从不写进仓库）；agstew 启动的每个任务都会在指南中收到它们，你说“以后都这样”时 Main 会帮你记下来。
- **一键安装直接使用**——一条 Shell 命令即可安装预编译二进制；Shim、上下文注入和 `agy` 钩子在首次启动时自动完成，不需要编写任何配置文件。

---

## 概念

```text
Daemon（Socket：~/.agstew/agstew.sock）
└── 工作组 g1 "my-project"                    ← TUI 中的一个标签页
    ├── 任务 g1.t1  Main（steward）           ← 一张卡片；运行一个会话（PTY）
    │   ├── 任务 g1.t2  worker                ← 向 g1.t1 汇报
    │   └── 任务 g1.t3  worker
    │       └── 任务 g1.t4  worker            ← 向 g1.t3 汇报
    └── 会话页                                ← 已 Pin 会话的排布方式
        ├── 会话页 1：列 [t1] | 列 [t2 / t3]
        └── 会话页 2：列 [t4]
```

在本文开头的截图中，每个标签页是一个工作组，每张卡片是一个任务，`Sessions` 区中的每个窗格是一个会话；[会话与布局](#会话与布局)一节的会话页布局浮窗展示了一个工作组的各个会话页。

- **服务（Daemon）**——后台进程（`agstew daemon run`），持有全部状态：每个任务的 PTY 与屏幕、纯文本输出日志、任务树、信箱、布局和设置。TUI 与所有 CLI 命令都是客户端，通过 Unix Socket（默认 `~/.agstew/agstew.sock`）与它通信。执行 `agstew` 或任何需要它的命令时自动启动：遗留的、无人监听的 socket 文件会被替换；但如果命令无权访问 socket（权限被拒，例如 Agent 外层的沙箱拦截），socket 保持不动，命令直接报错，不会另起第二个 daemon。它不会因为 TUI 脱离或终端关闭而退出，会一直运行到 `agstew stop`（或机器重启）。Daemon 停止后所有会话随之结束；下次启动时会询问是否恢复这些工作组（`agstew resume`，TUI 会弹出询问），除非用 `agstew stop --discard` 停止。`agstew reload` 可以在不停止它的情况下替换其二进制，并保留全部状态。
- **工作组（WorkGroup）**——一个工作单元，在 TUI 中显示为一个标签页。工作组包含一个 Main 任务、任意多个子任务，拥有自己的卡片顺序和会话布局；工作组有自己的 ID（`g1`、`g2`……），其中的任务从 `t1` 开始编号。它没有固定目录，而是跟随 Main 终端的实时工作目录，新建的子任务和 Worktree 都从该目录开始。关闭 Main 任务即关闭整个工作组。
- **任务（Task）**——工作组内的一个执行单元，显示为一张卡片。第一个任务 `t1` 是 **Main**（角色 `steward`）；其余任务都是子任务（角色 `worker`），各有一个接收其汇报的父任务。子任务可以继续派生子任务，因此任务构成一棵树；任务关闭时，它的子任务会挂到最近的仍存活的祖先任务下。任务 ID 按工作组划分（`g2.t3`，短格式 `t3`）。任务具有标题、状态（`running`、`idle`、`blocked`、`done`、`exited`）、摘要、Agent 标签、工作目录、可选的 Worktree 和一个信箱。
- **会话（Session）**——任务的实时终端：一个运行 Shell、Agent 或命令的原生 PTY，带有屏幕内容、5000 行回滚缓冲，以及供 `agstew logs` 读取的纯文本日志环。每个任务恰好有一个会话，无论是否显示在屏幕上都持续运行。任务被 **Pin**（固定为一列或一个分屏窗格）或被**预览**（点击未 Pin 的卡片时打开的唯一临时窗格 `🔍 Preview`）时，其会话以窗格形式显示在下半区。
- **会话页（Page）**——工作组下半区会话区的一屏。已 Pin 的会话按列排布，一列可以包含多个上下分屏的窗格，每一列属于某一页。同一时间只显示一页，该页的列铺满整个宽度（没有横向滚动）；用 `[` / `]` 或 `Sessions` 标题中的页码切换会话页，用会话页布局浮窗（`w`）或 `agstew layout move-session --page` 在会话页之间移动会话。界面中页码从 1 开始（命令行从 0 开始）。会话页只在其中有会话时存在：某页的最后一个会话被取消 Pin、关闭或移走后，Daemon 会删除该页，并把后面的会话页依次前移编号。如果你当时正在看这一页，TUI 会继续显示这个带页码的空白页，直到你切换到其他会话页。同样，会话页布局浮窗中点击虚线框打开的空白新会话页只存在于当前 TUI 视图中：在其中 Pin 任务或拖入会话后才真正创建，未放入任何会话就切走则会被丢弃。

---

## 安装

提供 macOS（Apple Silicon / Intel）与 Linux（x86_64 / ARM64）的预编译二进制：

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Kralite/agstew/releases/latest/download/agstew-cli-installer.sh | sh
```

这样就装好了：安装脚本会把 `agstew` 放到 `~/.local/bin` 并加入 `PATH`，其余配置（窗格 Shim，以及使用 agy 时的钩子）在首次启动时自动完成。如果使用 agy，再执行一次 `agstew install`：它让 agy 在其终端沙箱外运行 `agstew` 时不再每次询问（agy 的沙箱会拦截 Daemon socket）。打开一个新终端，运行 `agstew agents` 即可查看检测到了哪些 Agent。你想使用的 Agent CLI（`claude`、`codex`、`agy`、`opencode`）也需要在 `PATH` 中。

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
| `[` `]`，`w` | 上一个 / 下一个会话页，会话页布局浮窗 |
| 拖动卡片 / 窗格标题 / 边框 | 排序、移动或分屏会话，调整列宽与窗格高度 |
| `Cmd+C` 或右键 → Copy | 复制选中文本（选中后也会自动复制） |
| `m` 或单击 `🔔` | 通知中心：`Enter` 跳到任务，`Space` 标为已处理 |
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

`agstew start` / `stop` / `restart` 是常规的生命周期三件套；`stop` 与 `restart`（= stop + start）会关闭全部会话，下次启动时可以恢复（标明是你主动停止的；`--discard` 则不保留）。早于热重载功能的旧 Daemon 需要先执行一次 `agstew restart`。

---

## 功能点

### 任务与工作组

- 新建工作组：点击 `[+]` 标签、`Ctrl-b g`，或 `agstew group new --name <名称> [--agent <id>]`；通过标签页右键菜单、`Ctrl-b G` 或 `agstew group rename` / `close` 重命名和关闭。
- 新建任务：点击 `＋ New Task` 卡片或 `Ctrl-b c`（可设置标题、Agent、启动命令或提示词、Git Worktree、是否 Pin）；在该卡片的右键菜单中一键创建（Claude、Codex、Antigravity、OpenCode、Shell）；在窗格上使用 `Split Right` / `Split Down`；或执行 `agstew spawn`。
- 重命名（`Ctrl-b r`、`agstew card --title`）、关闭（`Ctrl-b x`、`✕`、`agstew kill`）和重排任务（拖动卡片、`Ctrl-b H/L/K/J`、`agstew layout move-card`）。
- 每张任务卡片有四行：标题及 Pin、关闭按钮；实时工作目录（使用独立 Worktree 的任务前面带 `⎇ <name>` 标记）；状态加正在运行的 Agent，如 `● IDLE · Claude Code`（在 Shell 中直接输入命令启动的 Agent 也能识别；普通 Shell 只显示状态）；最近执行的命令或活动，即任务的摘要：起初是启动命令，之后是最近一次 `agstew card --summary`、`report` 消息或 `agstew send` 发送的那行内容。状态根据终端活动在 `RUNNING` 与 `IDLE` 之间切换（空闲阈值可配置），并根据汇报和退出码变为 `BLOCKED` / `DONE` / `EXITED`。

### Agent 间协同

- **汇报**：`agstew report [-s working|blocked|done] "<消息>"` 写入父任务信箱；`agstew card --summary` 只更新卡片，不唤醒任何任务。
- **唤醒**：`agstew watch` 为每个事件输出一行（供 Claude Code 的 `Monitor` 使用；被监视的子任务全部结束后自动退出）；`agstew wait --any` 阻塞到下一个事件（供 `agy` 的 Background Task 使用）；Codex 主任务由 Daemon 通过 `codex queue` 向其会话推送的 `[agstew event]` 消息唤醒（需 codex-cli 0.177 或更新版本，否则使用 `agstew wait --any`）。`done` 汇报会等子任务的输出停止后才送达，避免 Main 在子任务回答尚未写完时就开始总结。
- **答复与追加指令**：`agstew reply <id> "<消息>"` 通过信箱答复阻塞中的子任务；`agstew send <id> "<文本>"` 向运行中的任务输入文本，并按该 Agent 配置的提交键提交（从其快捷键配置中读取，例如 `cmd+enter`）。当阻塞子任务需要用户做决定时，Main 的指南会要求它发出 decision 通知并调用自身原生的交互式多选工具（`ask_question`、`AskUserQuestion`、`request_user_input` 或 `question`，不可用时退回对话中的编号选项），拿到用户选择后再通过 `agstew reply <id>` 转达。
- **查看**：`agstew status`（每个任务的状态、`alive`、`waiting_mailbox`）、`agstew inbox`（未读消息）、`agstew logs <id> --tail N`（剥离 ANSI 的输出）。
- **兜底机制**：子任务持续输出 10 秒以上、未汇报就安静下来时会产生 `event=status status=idle` 事件（单个字节、一小段输出或周期性刷新不会）；对 Agent 子任务执行 `agstew send` 时会附加一行“完成后汇报”的提醒。

### 通知

- 通知是需要用户查看的事情，与 Agent 的信箱分开。子任务的 `done` 汇报送达 Main，或任务在汇报 done 之前以非 0 退出码退出时，产生一条 **info**；向 Main 提出的 `blocked` 问题 10 分钟仍未答复，或 Main 执行 `agstew notify raise --kind decision` 时，产生一条 **decision**。其他情况都不产生通知：进度汇报、终端输出、空闲 / 运行切换、正常退出、重绘和热重载都不会。
- 标签页上 `●` 表示有未处理的 info，`!N` 表示有 N 条未处理的 decision，任务卡片上显示同样的标记，`⎋` 左侧的 `🔔 N` 统计所有工作组。切换到该组不会清除它们。
- 通知中心（`m`、`F3` 或单击 `🔔`）按工作组分组列出未处理通知，decision 在前，并显示选中通知的全文。`Enter` 跳到任务，`Space` 标为已处理，`a` 将所有 info 标为已处理，`Tab` 切到 Handled 页（显示处理人和理由），`u` 重新打开。info 选中即算处理；decision 只有你明确处理才算。
- 答复 blocked 问题（`reply`、`send`）、关闭任务或关闭工作组时，相关通知会自动处理，并记录理由，可以重新打开。
- **嫌打扰？** 可以关闭通知：Settings → *Notifications*、通知中心内按 `o`，或 `agstew notify off`。关闭后不再产生新通知、不显示标记（保留一个弱化的 `🔕`）；已有的未处理通知保留，重新打开后再显示；Main 会改为只在对话里询问。开关保存在 `~/.agstew/settings.json`。
- `agstew notify list` / `raise` / `ack` / `reopen` 在命令行完成同样的操作（`--json` 供脚本使用）；注入给 Main 的指南会用到 `raise` 和 `ack`。详见 [docs/coordination-and-agents_zh.md](./docs/coordination-and-agents_zh.md#给用户的通知)。

![通知中心：Open 页列出 shop-api 的 decision“Ship the order API refactor behind a feature flag?”（选中，来自 t2）和 t4 的 info“README updated”，下面是 web-ui 的 info“Dark mode shipped”；下方显示该 decision 的全文及两个选项；标签栏显示 shop-api !1 与 web-ui ●](./docs/images/notifications.svg)

### 会话与布局

- Pin 与取消 Pin（卡片上的 `📌` / `○` 按钮、`Ctrl-b p`、`agstew pin` / `unpin`）；点击未 Pin 任务的卡片即可预览。
- 列内上下分屏（`Ctrl-b s`，或把窗格标题拖到另一窗格的上/下半部）、拆出分屏（`Ctrl-b u`）、移动列（`Ctrl-b <` / `>`、拖动）、拖动边框调整列宽和窗格高度（`agstew layout resize`）。
- 用 `[` / `]` 或页码切换会话页；在会话页布局浮窗（`w`）中把会话移到其他会话页或新会话页。
- 点击会话或按 `Enter` 后即可在其中输入（`Ctrl-\` 退出）；`Cmd+Enter` / `Ctrl+Enter` 等组合键会原样透传。用滚轮或 `PgUp` / `PgDn` 查看历史；用鼠标选中文本即可复制（SSH 下通过 OSC 52 同样可用）。
- 所有改布局、改生命周期的命令都在 `Ctrl-b` 前缀之后，误敲字符不会关闭或移动任何东西。标签页、卡片和窗格的右键菜单提供常用操作。

| 会话页布局浮窗 | 会话窗格的右键菜单（Violet 主题） |
|---|---|
| ![会话页布局浮窗：会话页 1 是 Main 会话；会话页 2 有一列上下分屏显示 t2 与 t3，另一列显示 t4；可把会话拖到其他会话页或新会话页](./docs/images/page-layout.svg) | ![Main 会话窗格的右键菜单：Copy、Split Right、Split Down、Unpin、Rename、Close Group](./docs/images/context-menu.svg) |

### Git Worktree

- 在新建任务面板中勾选 **Git Worktree**，或执行 `agstew spawn --worktree <名称>`，任务将在 `<repo>/.agstew/worktrees/<名称>` 中、`agstew/<名称>` 分支上运行（同名 Worktree 或分支已存在时直接复用）。
- `.agstew/` 会被加入 `.git/info/exclude`；仓库根目录下 `.worktreeinclude` 中列出的文件（如 `.env`）会被复制到新 Worktree。
- 关闭任务时，干净的 Worktree 及其分支会被删除；有改动的会保留，除非你选择一并删除（命令行为 `agstew kill <id> --cleanup-worktree`）。仍被其他打开任务使用的 Worktree 始终保留。

![新建子任务面板：标题 checkout flow，Agent 为 claude，填写了提示词，勾选 Git Worktree，名称为 checkout-flow，提示分支为 agstew/<name>，勾选 Pin Session](./docs/images/new-task.svg)

### Daemon、升级与诊断

- `agstew` / `agstew tui` 打开或重新挂载 TUI（必要时启动 Daemon）；`Ctrl-b q` 或 `⎋` 脱离。
- `agstew start` / `stop` / `restart` 管理 Daemon；`stop` 与 `restart` 会关闭全部会话。
- `agstew update [--check]` 下载最新发布版、校验校验和并热重载 Daemon；`agstew reload` 热重载到已安装的二进制。两者都保留全部会话。
- `agstew logs --daemon` / `--tui` / `--crash` 读取 `~/.agstew/logs/` 下的诊断日志。
- TUI 无论怎样结束（退出、出错、`SIGHUP` / `SIGTERM` / `SIGINT` / `SIGQUIT`、`SIGTSTP`）都会恢复终端。只有 `kill -9` 或 ssh 连接断开会让终端继续上报鼠标移动（提示符下出现 `35;22;2M…`），此时在该终端执行 `reset`（[详情](./docs/tui-and-layout_zh.md#终端模式与恢复)）。
- **重启后恢复**：Daemon 在每次变化后片刻把状态写入 `~/.agstew/state/current/`（工作组、任务、卡片、页、列、拆分与尺寸、Pin、未读信箱、通知、各 Agent 的会话 ID、各 Shell 的前台程序与目录，以及每个会话最多 2 MiB、合计最多 64 MiB 的屏幕历史）。Daemon 结束后（重启、崩溃、被杀，或 `agstew stop` / `restart`），下一次 `agstew` 会先询问，并说明何时、如何结束：用 `Space`、`a` 勾选或取消工作组和任务，`Enter` 恢复，`d` 不恢复（快照归档，不删除），`Esc` 稍后再说。命令行用 `agstew resume [--list] [--json] [--yes] [-g <组>] [--task <id>]` / `agstew resume --discard`；`agstew start --no-tui` 只给出提示。
  - 恢复的任务保持原 ID、标题、父任务、卡片和布局位置，在被使用前显示 `↻ RESTORED`。Agent 任务恢复到它自己的会话（`claude --resume`、`codex resume`、`agy --conversation`、自定义 Agent 的 `resume_args`），照常注入指南；无法恢复的 Agent（OpenCode，或没有拿到会话 ID）带着任务标题、摘要和最后输出重新启动。Shell 回放屏幕历史（仅显示），在原目录启动，并重新打开查看/监视类程序（`vim`、`nvim`、`less`、`man`、`htop`、`top`、`btop`、`tail -f`、`ssh 主机`、不带参数的 REPL，以及 `~/.agstew/settings.json` 中 `restore_programs` 列出的程序）；其他命令放到提示符上（zsh）或写入历史并打印（bash），绝不执行。
  - 随旧进程一起丢失、并在卡片和通知中心说明的：等待答复的 `blocked` 问题、正在运行的 `wait` / `watch`。已不存在的 Worktree 会被注明，任务改在工作组目录中启动。
  - `agstew stop` / `restart` 之后同样可以恢复，并标注为 "You stopped it with `agstew stop` at <时间>"，与崩溃区分；`agstew stop --discard` / `restart --discard` 则直接归档（不再询问）。新 Daemon 绝不覆盖上一份快照：仍待恢复的旧快照会归档为 `superseded`。`agstew reload` / `update` 本来就保留运行中的会话。文件权限为 `0600`、目录 `0700`；屏幕历史可能包含敏感信息：可在设置中关闭（*Save Screen History*）或写入 `"save_screen_history": false`，旧快照在 `~/.agstew/state/archive/` 下，可自行删除。
- `agstew screenshot` 无需终端即可把 TUI 当前显示的内容输出为文本、ANSI 或 SVG（`-f`、`-o`、`-g`、`--size`）。不带动作时严格只读（不发送输入，不改变布局、焦点或 PTY 尺寸，显示的通知也不会被标为已处理）。带输入动作（`key:C-b c`、`type:…`、`click:@文本`、`rclick:…`、`drag:…`、`wait:<文本>`，或 `--script` 文件）时会真实驱动 TUI，可用来截取弹窗和菜单；不希望真正生效的操作应指向隔离的 Daemon（`--socket`）。它不会启动 Daemon。

### Agent 与配置

| Agent | 唤醒机制 | 上下文注入 | 重启后恢复 |
|---|---|---|---|
| `claude` | `Monitor` 流式读取 `agstew watch` | 窗格 Shim 追加 `--append-system-prompt` | `--resume <会话 ID>` |
| `agy` | Background Task 挂起 `agstew wait --any` | `SessionStart` 钩子 | `--conversation <id>` |
| `codex` | Main：`codex queue` 推送（≥ 0.177），否则 `agstew wait --any` / `inbox` | 窗格 Shim 追加 `-c developer_instructions=…` | `codex resume <id>` |
| `opencode` | `agstew wait --any` / `inbox` | `OPENCODE_CONFIG_CONTENT` 中的 instructions | 带任务上下文重新启动 |
| 自定义 | — | `~/.agstew/agents/<id>.json` | `resume_args` + `session_id_env`，否则重新启动 |

- `agstew agents` 列出已注册的适配器及其二进制是否找到；`agstew context` 输出注入当前窗格的协同指南。
- **偏好**（`agstew prefs show | path | edit | set | append | clear | list`）：自由格式的 Markdown，保存在 `~/.agstew/preferences.md`（全局）和 `~/.agstew/projects/<name>-<hash>/preferences.md`（按项目：Git 仓库根目录，Worktree 归属其主仓库，否则为目录本身）。agstew 启动的每个任务（Main 与子任务）都会在指南中收到它们，标明是用户在本机的偏好：优先于仓库的默认做法，但不授予任何权限。每个文件最多注入 8 KiB；已在运行的任务可用 `agstew prefs show` 查看。不要在其中存放密钥。详见 [docs/coordination-and-agents_zh.md](./docs/coordination-and-agents_zh.md#2-单二进制动态上下文注入无需外置-skill)。
- 协同指南只注入到 agstew 的窗格中（PATH Shim / `SessionStart` 钩子），在其他终端中启动的同一 Agent 不受影响。
- **设置**（`S`）：配色主题（6 套）、空闲阈值、窗格内 TUI 程序的滚轮策略、选中即复制、新任务是否默认 Pin、通知开关、是否为重启后恢复保存屏幕历史、Main 的每轮派子任务提醒、**Main: Pick Subtask Model & Effort**（默认开启：引导 Main 按子任务复杂度选择 `--model` 与 `--effort`；关闭后显式传入这两个参数依然有效），以及新派生 Agent 任务的自动批准开关。除滚轮和复制策略外都保存在 Daemon（`~/.agstew/settings.json`）中，所有 TUI 共享。
- **文件与环境变量**：`~/.agstew/preferences.md` 与 `~/.agstew/projects/*/preferences.md`（你的偏好）、`~/.agstew/agents/<id>.json`（自定义 Agent）、`~/.agstew/submit_keys.json` 或 `AGSTEW_SUBMIT_KEY_<AGENT>`（提交键）、`.worktreeinclude`（复制到 Worktree 的文件）、`AGSTEW_NO_AUTO_SETUP=1`（不自动注册 `agy` 钩子；agy 的 `command(agstew)` 权限规则只由 `agstew install` 添加）、`AGSTEW_NO_REPORT_REMINDER=1`（`send` 不附加提醒）、`GH_TOKEN` / `GITHUB_TOKEN`（`agstew update` 使用的 GitHub 额度）。

### CLI 速查

任务 ID 按工作组划分（`g2.t3`）；在窗格内或配合 `-g` 时，短编号 `t3` 处处可用。执行 `agstew <命令> --help` 查看全部参数与示例。

| 命令 | 说明 |
|---|---|
| `agstew` / `agstew tui` | 打开或重连 TUI |
| `agstew start` / `stop` / `restart` | 启动 / 停止 / 先停再启 Daemon（stop 与 restart 会关闭全部会话） |
| `agstew reload` | 热重载到已安装的新二进制，保留全部会话 |
| `agstew resume [--list] [--json] [--yes] [-g <组>] [--task <id>]` / `--discard` | 重启后：列出、恢复（全部或部分）或归档旧 Daemon 留下的会话 |
| `agstew update [--check]` | 自升级到最新发布版并热重载 Daemon |
| `agstew group list` / `new --name <n> [--agent <id>]` / `rename` / `close` | 管理工作组标签页；新工作组跟随 Main 终端所在目录 |
| `agstew spawn -t "..." [--agent <id>] [--model <m>] [--effort <lvl>] [--prompt "..."] [--worktree <名称>] [--pin\|--no-pin] [-- <cmd>]` | 派生子任务（在任务内部派生时默认不 Pin）；只给 `--prompt` 不给 `--agent` 时运行父任务的 Agent，普通 Shell 或 `-- <cmd>` 会丢弃的 `--prompt`/`--model`/`--effort` 直接报错；`--model`/`--effort` 按各 Agent 映射（思考力度参数与档位从 `<agent> --help` 动态探测）；输出写明实际运行的 `agent=` |
| `agstew report [-s working\|blocked\|done] "<消息>"` | 向父任务信箱汇报 |
| `agstew card [--title …] [--status …] [--summary …]` | 修改任务卡片（原 `agstew update`，旧写法带卡片参数时仍会自动转发） |
| `agstew watch` / `agstew wait --any` | 流式事件（Claude `Monitor`）/ 阻塞到下一个事件（`agy` Background Task） |
| `agstew status` / `inbox` / `logs <id> --tail 30` | 纯文本状态、未读消息、剥离 ANSI 的输出尾部 |
| `agstew screenshot [-g <组>] [-f text\|ansi\|svg] [-o <文件>] [动作…]` | 不需要终端即可截取 TUI 画面：默认只读；动作（`key:C-b c`、`click:@文本`、`wait:<文本>` 等）会真实驱动 TUI，用来截取弹窗和菜单 |
| `agstew reply <id> "<消息>"` / `send <id> "<文本>"` | 答复阻塞中的子任务 / 向运行中的任务输入并提交 |
| `agstew notify list` / `raise [-k decision] "<标题>" ["<详情>"]` / `ack <id> [--reason …]` / `reopen <id>` / `on` / `off` / `status` | 列出、发起、处理和重新打开给用户的通知；打开或关闭通知 |
| `agstew pin` / `unpin` / `layout move-card\|move-session\|resize` / `kill <id>` | 会话与布局控制、关闭子任务 |
| `agstew prefs show` / `append [--global] "..."` / `set` / `edit` / `clear` / `path` / `list` | 你给 Agent 的偏好（全局 / 当前项目），注入每个新任务的指南 |
| `agstew plugin list` / `install <dir> [--enable]` / `enable` / `disable` / `remove` | `~/.agstew/plugins` 中的可选插件（例如 inline-image：在 agent 回复里显示图片）；见 [docs/plugins_zh.md](./docs/plugins_zh.md) |
| `agstew show <file>` | 在已连接 TUI 的预览层里显示图片（PNG / JPEG；SVG 等需插件） |
| `agstew agents` / `context` / `install` | 列出适配器、输出注入的指南、可选的手动安装 |
| `agstew logs --daemon` / `--crash` / `--tui` | `~/.agstew/logs/` 下的诊断日志 |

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
