# 端到端测试体系 (`agstew`)

[English](./testing.md) | 简体中文

本文档说明 `agstew` 的端到端测试方式：每个用例独立的隔离环境、四家内置 CLI Agent 的脚本化替身、跨 Agent 唤醒矩阵，以及真实 TUI 的无头驱动器。

---

## 1. 测试分层

| 层级 | 位置 | 验证内容 |
|---|---|---|
| 单元测试 | `crates/*/src/**`（`#[cfg(test)]`） | 纯逻辑：布局计算、ANSI 剥离、按键编码、配置解析、固定状态的渲染 |
| 协议 e2e | `crates/agstew-server/tests/e2e_coordination.rs` | 进程内 Daemon + `UdsClient`：不经 CLI 的 RPC 语义 |
| **系统 e2e** | `crates/agstew-cli/tests/e2e/` | 真实 `agstew` 二进制、真实后台 Daemon、真实 PTY、模拟 Agent 与真实 TUI |

按 `AGENTS.md` 的标准验证命令运行全部测试，或仅运行系统套件：

```bash
cargo test -p agstew-cli --test e2e                     # 全部系统 e2e
cargo test -p agstew-cli --test e2e -- wakeup           # 子串过滤
cargo test -p agstew-cli --test e2e -- --exact tui::detach_and_reattach_restore_the_same_workspace
cargo test -p agstew-cli --test e2e -- --list
cargo test -p agstew-cli --test e2e -- --test-threads 1 # 串行（也支持 $RUST_TEST_THREADS）
```

完整套件约 15 秒。

---

## 2. 隔离环境（`support/env.rs`）

每个用例都会构建独立的 `E2e` 环境：

- **独立 `$HOME`**：位于 `/tmp/agstew-e2e-<pid>-<n>/home`。Daemon 因此使用*默认*运行时布局（`~/.agstew/agstew.sock`、`shims/`、`logs/`、`context/`、`agents/`），开发者本机真实的 `~/.claude`、`~/.codex`、`~/.gemini`、`~/.config/opencode` 不会产生任何影响。
- **清洗过的进程环境**（`env_clear`）：`SHELL=/bin/sh`、最小 `PATH`、`AGSTEW_NO_AUTO_SETUP=1`（需要时由用例显式打开），不继承其他 `AGSTEW_*`，因此即使在 agstew 窗格内运行套件，结果也完全一致。
- **`PATH` 上的模拟 Agent**：使用真实名称 `claude`、`agy`、`codex`、`opencode`，以及通过 `~/.agstew/agents/mybot.json` 注册的自定义 Agent `mybot`。
- **按 Agent 区分的发送键配置**：写入隔离 home，让每个 Agent 使用不同的非默认发送键，`agstew send` / `reply` 必须逐一识别：

  | Agent | 配置文件 | 发送键 | 期望的 PTY 字节 |
  |---|---|---|---|
  | `claude` | `~/.claude/keybindings.json` | `cmd+enter` | `ESC [13;9u` |
  | `codex` | `~/.codex/config.toml` | `ctrl-enter` | `ESC [13;5u` |
  | `agy` | `~/.gemini/antigravity-cli/keybindings.json` (`cli.enter`) | `alt+enter` | `ESC [13;3u` |
  | `opencode` | `~/.config/opencode/tui.json` | `ctrl+x ctrl+s`（组合弦） | `0x18 0x13` |
  | `mybot` | — | `enter` | `\r` |

  期望字节直接硬编码在测试框架中，而非调用 agstew 自身的编码器计算，从而独立验证"配置发现 + 按键编码"整条链路。
- 辅助方法：以窗格身份调用 CLI（`ok_as(as_task(g, t, parent), ...)`）、后台运行 `watch` / `wait`（`spawn_bg`）、JSON 状态查询（`state`、`task`、`peek`）、日志轮询（`wait_log`）以及 Agent 启动记录（`invocations`）。
- **失败诊断**：用例 panic 时，`Drop` 会打印 `agstew status`、每个任务的未读信箱与终端尾部输出以及 Daemon 日志，并保留临时目录供排查；成功时停止 Daemon 并删除目录。

---

## 3. 模拟 Agent（`support/fake_agent.rs`）

e2e 二进制使用 `harness = false`，并以 `<test-exe> --agstew-fake-agent <id> ...` 的方式重新执行自身充当模拟 Agent，因此不需要 Python、Node 或真实 Agent CLI。模拟 Agent 复现了各 Agent 与 agstew 之间可观察的契约：

- **启动记录**：每次启动都会把 argv 及相关环境变量（`OPENCODE_CONFIG_CONTENT`、`AGSTEW_SHIM_INJECTED_*`、`AGSTEW_*`）写成 JSON，用于断言上下文注入。
- **输入框（Composer）**：stdin 切换为逐字节模式，只有收到该 Agent 配置的发送键字节才会提交消息；非发送键的裸 Enter 只是输入框换行（`[fake:<id>] NEWLINE`）。
- **脚本化回合**：提交的消息（或初始 `--prompt`）即一个回合。每一行（或以 ` ;; ` 分隔的每一段）要么是 Shell 命令（工具调用，输出出现在 PTY 中），要么是指令：

  | 指令 | 模拟对象 |
  |---|---|
  | `@monitor <cmd>` | Claude Code `Monitor`：`<cmd>`（如 `agstew watch`）每输出一行即唤醒 Agent |
  | `@background <cmd>` | Antigravity Background Task：`<cmd>`（如 `agstew wait --any`）退出时唤醒一次 |
  | `@block <cmd>` | Codex / OpenCode 阻塞式工具调用：输出在当前回合内作为一次唤醒处理 |
  | `@on-wake <cmd>` | Agent 的"思考"：携带 `$AGSTEW_E2E_EVENT` 运行 `<cmd>`，其输出中以 `@` 开头的行作为指令执行（如重新挂载等待） |
  | `@altscreen <t>` / `@mainscreen` | 全屏 TUI 应用（备用屏幕 + 鼠标上报） |
  | `@spam <n>`、`@print <t>`、`@sleep <ms>`、`@exit <code>` | 输出量、标记、时序、退出 |

- **会话 ID**：与真实 Agent 一样，模拟 Agent 把会话 ID 导出给它执行的命令（`CLAUDE_CODE_SESSION_ID` 取自 `--session-id` / `--resume`，`CODEX_THREAD_ID` 取自 `resume <id>`，`ANTIGRAVITY_CONVERSATION_ID` 取自 `--conversation`，自定义 Agent 的 `MYBOT_SESSION` 取自 `--resume-session`，否则生成 `fake-<agent>-<pid>`），并打印 `SESSION <id>`；OpenCode 不导出。
- **`codex queue`**：模拟 codex 也提供 `queue` 子命令。每次调用（argv、Shim 标记）追加到 `records/codex-queue.jsonl`；被接受的消息放入 `records/codex-queue/<thread>/`，持有该线程 ID 的模拟 codex 把它当作新回合（`WAKE via=queue: <message>`，再运行其 `@on-wake` 处理器）。`$AGSTEW_E2E_CODEX_QUEUE` 决定安装的是哪种 codex：未设置时是没有该子命令的旧版（`queue --help` 打印主帮助，Daemon 的探测因此失败）；`ok` 表示排队可用；`fail` 表示 `queue --help` 可用但每次调用都以 1 退出。
- 每一步都会打印 `[fake:<id>] ...` 标记（`READY`、`SUBMIT:`、`TURN n BEGIN/END`、`WAKE via=...`、`MONITOR_CLOSED`、`EXIT`），测试通过 `agstew logs` 读取。

---

## 4. 套件与覆盖范围

| 套件 | 覆盖内容 |
|---|---|
| `lifecycle` | Daemon 自动拉起、`start`、遗留 socket 被替换而无权访问的 socket（权限被拒）绝不删除或另起 daemon、`daemon status`、`stop`、`restart`（清空状态）；**热重载 `reload`** 后任务进程不变、PTY 输出继续、按各 Agent 发送键输入仍可用、信箱与布局保留、重载前启动的 `watch` 继续推送、退出码照常送达；Detach 后状态保持；工作组新建/列表/重命名/关闭；错误路径（未知 Agent、非法状态、关闭主任务、向已退出任务写入）；每个子命令的 `--help` 契约（AGENTS.md 第 6 条）；在隔离 home 中执行 `install`（二进制、`.zshrc`、无损且幂等的 `hooks.json` 合并、把 agy 的沙箱允许规则 `command(agstew)` 合并进其 `settings.json`、Shim、zdotdir）；窗格环境（`AGSTEW_*`、Shim 位于 `PATH` 首位）、窗格内外的 `hook session-start` 与 `context`；诊断日志。`tests/update_cmd.rs` 覆盖 `agstew update`（基于 `file://` 假发布的自升级：已是最新、`--check`、安装、校验和错误时现有安装不受影响；基于本地模拟 HTTP 服务、绝不访问 GitHub：API 被限流时回退到发布页重定向且不泄露 `GH_TOKEN`，限流与网络故障的报错提示，覆盖 `AGSTEW_UPDATE_API` 后除非设置 `AGSTEW_UPDATE_LATEST_URL` 否则不回退）以及旧用法 `agstew update --summary …` 转发给 `agstew card` |
| `mailbox` | `report` 路由到父任务或 `--to`、未读计数、`inbox` 预览与已读；`wait --any / --from / --all / --timeout`；`watch` 流式输出、启动时冲刷未读、随最后一个子任务自动退出、`--from`、`--persistent`、`--json`；`waiting_mailbox=true` 时 `reply` 走信箱，否则自动转发进 PTY；`send` 的 `--no-enter` / `--submit-key`；退出事件（done 与 exited、用户主动关闭不产生事件）；ANSI 剥离日志；RUN → IDLE 活跃度检测与 `blocked` / `done` 粘滞 |
| `notify` | 通知中心端到端。**来源**：送达 Main 的 `done` 汇报，以及汇报 `done` 之前的非 0 退出，产生 info（标题、正文、任务、计数、卡片标记）；普通输出与周期性输出、running → idle、进度与 `working` 汇报、`card`、`send`、`reply`、发给非 Main 父任务的汇报、退出码 0 和 kill 都不产生通知（逐步检查，`agstew screenshot` 的标签页上也没有标记）；及时答复的 `blocked` 问题不产生通知，超过阈值未答复的变成 decision，迟到的答复会处理它，且可重新打开；尺寸变化或 `reload` 后的重绘不产生通知。**命令行**：`notify raise / list / ack / reopen` 的环境变量默认值、`-g`、`--all-groups`、`--handled`、`--json` 字段、`--by` / `--reason`（steward 不带理由会被拒绝），以及各种错误（id 不存在、已处理、重新打开未处理的、混合批次）均以退出码 1 失败且不做改动。**生命周期**：kill 会附理由处理该任务的通知，关闭工作组会删除其通知。**空闲兜底**：单个字节、3 秒的一小段输出和周期性刷新不产生 `event=status`，10 秒的输出会产生。**开关**：`notify status` / `on` / `off`（文本与 JSON），关闭后保留已有通知（仍列出，`list` 第一行为 `notifications: off`，截图显示 `🔕` 且无标记），`raise` 以退出码 1 和明确错误被拒，关闭期间不产生通知（done 汇报、失败退出、关闭前或关闭期间提出的 blocked 问题），重新打开后不补发、新事件照常通知，写入 `~/.agstew/settings.json`，`reload` 和重启 Daemon 后保持。**旧版本**（`AGSTEW_E2E_OLD_BINS=<bin>[:<bin>]`，未设置时跳过）：旧 → 新 → 旧 → 新热重载保留会话、列表从空开始且不崩溃；设为关闭的开关经过旧版本后仍为关闭 |
| `agents` | 针对 `claude`、`agy`、`codex`、`opencode` 与自定义 Agent：直接启动（`--agent --prompt`）与窗格内 Shim 启动均**恰好注入一次**上下文且角色与父任务正确；主任务获得主任务指南；Shim 登记前台 Agent，后续 `send` 自动切换为其发送键；管理子命令原样透传且不登记；从各配置文件、`$AGSTEW_SUBMIT_KEY_<AGENT>`、`~/.agstew/submit_keys.json` 识别发送键；安装 SessionStart 钩子后 `agy` 的 prompt 不再内嵌指南；首次启动时若存在 `~/.gemini` 会自动登记该钩子（保留用户已有钩子、幂等），但绝不写入或创建 agy 的 `~/.gemini/antigravity-cli/settings.json`（其 `command(agstew)` 允许规则只由 `agstew install` 添加），没有 `~/.gemini` 或设置了 `AGSTEW_NO_AUTO_SETUP=1` 时不登记钩子；**`spawn` 运行什么**：`-- <cmd>` 原样运行，什么都不给或 `--agent shell`（及其别名）启动交互式 Shell，显式 `--agent` 优先于父任务的 Agent，只给 `--prompt` 时继承父任务正在运行的 Agent（steward、嵌套子任务、`--parent`、窗格外），Shell 会丢弃的非空 `--prompt`（`--agent shell`、`-- <cmd>`、父任务为普通 Shell）带说明性错误被拒绝，不留下任务、不占用任务编号；空白 prompt 视为没有；纯文本输出写明 `agent=` |
| `wakeup` | **跨 Agent 委派环**：claude → agy（Monitor + `watch`）、agy → codex（Background Task `wait --any`，循环重挂）、codex → opencode 与 opencode → claude（阻塞式 `wait` 循环）。每个主任务派生另一种 Agent 的子任务，在其 `blocked` 汇报时被唤醒，检查 `waiting_mailbox` 后经信箱 `reply`；在 `done` 时再次被唤醒，用**子任务的**发送键 `send` 追派任务；最后在退出事件时被唤醒，Claude 的 Monitor 会自行关闭。另含**全网状直送**（每个 Agent 并发向其他所有 Agent `send`）以及使用目标发送键的 `reply` 自动转发 |
| `codex_queue` | 通过 `codex queue` 唤醒 Codex 主任务：一次汇报向主任务线程推送一行 `[agstew event]`（模拟 codex 开启回合），使用真实二进制且参数恰为 `queue --thread <id> --message <text>`（无 `-c`、不经过 Shim、无 `--resume`）；连续三条汇报在主任务读信箱前只推送一次，读过之后退出事件再次推送；`queue` 失败时记录日志、事件留在信箱、下一个事件会重试；没有该子命令或设置 `AGSTEW_CODEX_QUEUE_WAKE=0` 时，指南（直接启动与 `agstew context`）保留 `agstew wait --any --timeout 300`，也不排队；在窗格中输入的 `codex queue` 经 Shim 透传且不加覆盖参数 |
| `nested` | 三级链（claude → codex → opencode）：孙任务的问题由子任务回答，所有事件只发往直接父任务，孙任务的任何消息都不会到达主任务；兄弟任务互相唤醒（`--to` 信箱消息唤醒已挂载的 Background Task，对方再通过直接 `send` 回复）；`wait --all` 仅作用于调用者自己的子任务；工作组隔离；父任务被关闭或已退出时，孤儿子任务的汇报与退出事件回落到最近的存活祖先，最终由主任务托底 |
| `layout` | `spawn` 的默认 Pin 规则（任务内派生默认不 Pin，外部终端遵循「默认 Pin 新任务」设置，`--pin` / `--no-pin`）、工作组目录跟随主任务的实时 cwd、卡片顺序（追加、`--index`、`--last`）、Pin / Unpin、纵向 Split 与拆分、会话分页（新建、移动、页码连续）、列宽与窗格高度权重、拖入框的默认尺寸（取同排/同列最窄/最矮者，其余按原比例缩小，绝不小于最小尺寸）、关闭任务后的清理、按需 Git Worktree（分支、cwd、`.git/info/exclude`、`--cleanup-worktree` 同时删除目录与分支、其他任务仍在使用时绝不删除、仓库外报错） |
| `prefs` | 不需要 Daemon 的 `agstew prefs`：`show`（两层、单层、`--json` 字段）、`path`（默认项目、`--global`、不创建文件）、`append`（列表项、文件建在 `~/.agstew/` 下、项目目录中不写任何文件）、`set`（参数与 stdin、`.bak`）、`edit`（`$EDITOR`，编辑器失败即报错）、`clear`（`.bak`、可重复执行）、`list`、`-C`、用法错误。子目录与关联 Worktree 共享其仓库的项目，普通目录各自为一个项目。注入：每个适配器的 Worker 指南（直接启动）先全局后项目附上偏好，带优先级 / 不越权说明且不含其他项目的文件；Worktree 中的任务拿到主仓库的偏好；经 Shim 在 `cd` 后启动的 Agent 拿到该目录的偏好；所有 Agent 的 Main（以及 agy 的 `context`）还会被要求用 `agstew prefs append` 记录；没有偏好时只有一行说明；热重载后文件仍在。超长文件：`set` 时警告、`show` 的提示，以及指南在约 8 KiB 处按行截断并附提示 |
| `guides` | Agent 逐字照做的注入指南：Claude 的 Monitor 调用写全（先 ToolSearch `select:Monitor`，带 `description`、`timeout_ms`）、各 Agent 的子任务指南把“完成后 report done”放在第一条并强调、使用 `agstew card`（不再出现旧的 `agstew update`）、委派规则只出现在主任务指南中；子任务未汇报就安静下来时 `watch` 推送 `event=status status=idle`；`send` 仅对 Agent 子任务追加汇报提醒（`--no-reminder`、`/斜杠命令`、普通 Shell 不追加）；Claude `--resume` / `--continue` 通过 `--settings` 中的 SessionStart 钩子拿到指南，以及 `hook session-start --agent claude` 的输出（不设 matcher；stdin 中 `source=startup` 只记录会话 ID、不追加内容，`resume`、`fork`、`clear`、`compact` 以及未知或缺失的 source 记录并追加指南，fork 出的新 ID 替换旧 ID；agstew 之外输出 `{}`），以及点明 `agstew spawn` 和 `agstew context --agent <agent>` 的每轮提醒，后者能打印出 Main 的指南；每份 steward 指南（各 Agent 与通用指南）都在 spawn 命令后写明只给 `--prompt` 时运行哪个 Agent、何时拒绝 prompt |
| `tui` | 以无头方式挂载真实 `TuiApp`（见下文）：带版本号的品牌标签（`agstew v<version>`）、标签徽标（不再显示 `✉N`）；通知中心（标签页 `●` / `!N` 及其优先级、跨组的 `🔔 N` 计数、卡片标记、进入工作组不清除任何标记；`m` / `🔔` 打开与关闭、↑↓、`Enter` 跳到任务、info 查看或跳转即处理而 decision 不会、`Space`、`a` 只处理 info、Handled 页的处理人与理由、`u`；单击行与滚轮；长文本滚动与小终端；两个 TUI 与命令行保持同步，已关闭任务的通知跳到 Main；Settings、`o` 和通知中心开关按钮切换通知开关及其按键提示，关闭时所有标记隐藏、弱化的 `🔕` 仍可打开通知中心，TUI 跟随 `agstew notify on|off`）、卡片（角色图标、Worktree 标记、状态、摘要）、模拟 Agent 的实时会话内容、PTY 尺寸与窗格一致、实时刷新；通过点击与键盘完成预览 / Pin / Split / 拆分 / Unpin；终端直通态下修饰键 Enter 送达 Agent；新建任务 / 重命名 / 设置 / 快捷键 / 关闭确认弹窗、`Ctrl-b` 前缀与工作组标签；右键菜单与快速创建；拖拽卡片、窗格标题栏与列边框；Detach / 重新挂载；窗口过小、缩放、回滚历史（回滚超过一屏并越过末尾）与备用屏幕应用；会话分页（`[` / `]`）、窗格 Unpin / ✕ 按钮、共享的主题与「默认 Pin 新任务」设置、新建任务弹窗中的 Worktree 勾选框，关闭确认弹窗对 Worktree 的处理（干净的默认删除，有未保存改动的默认保留、需手动勾选）；文本输入框在光标处编辑（←/→、Home/End、退格/删除）；只有标题区能拖动整框排列，边框与交界处只调整大小；Main 窗口独立的补色边框；状态栏目录以 `…` 截断（中文 / emoji 路径），任何宽度下都不会与按键提示粘连；`agstew show` 图片预览覆盖层（headless 下为半块字符：标题为文件名并提示协议，按键和点击被吞掉，Esc / q 关闭，之后连接的 TUI 不重放，缺失 / 不支持的文件由 CLI 拒绝（没有转换插件时 SVG 也被拒绝），无法解码的文件在覆盖层中显示错误）；插件内嵌图片：窗格中打印的 `screen.match` 标记会在其空白占位上画图（PNG 原生解码，SVG 经插件 transform：带像素框的一次 JSON 请求，之后走缓存），左对齐且不超出占位，窗格滚动时随文字移动，被弹窗遮住时隐藏、弹窗关闭后恢复，文字被清除或插件被禁用后消失，helper 出错时显示角标，`agstew show` 用同一个 transform 转换 SVG；连接到早于插件的 Daemon 时（代理去掉 `plugins_rev` 并拒绝 `GetPlugins`），TUI 从不请求插件规则，也不显示错误；点击内联图片打开可缩放覆盖层（滚轮以指针为中心缩放、拖动平移、`0` 恢复、底色按钮与 `b`，Esc / 关闭按钮 / 点击外部关闭；从图片上开始的拖动仍然选择文字） |
| `reboot` | 重启后恢复，通过 SIGKILL 杀掉 Daemon 和每个会话的进程组来模拟（pid 取自 `state/current/snapshot.json`）。两个工作组，含 claude / codex / agy / 自定义 / opencode 子任务、一个 Worktree 任务、一个嵌套任务、Pin、拆分、第二页、权重和卡片顺序：`start --no-tui` 只提示，`resume --list` / `--json` 列出每个工作组、任务和恢复方式，没有 TTY 时 `resume` 需要 `--yes`；恢复后 ID、标题、父任务、Pin、卡片和布局一致，每个任务都标记为已恢复，claude / codex / agy / 自定义 Agent 以各自的会话 ID（`--resume`、`resume`、`--conversation`、`--resume-session`）并带指南重新启动，opencode 带任务上下文重新启动，Shell 回放历史（文件 0600、目录 0700），Worktree 任务回到其中，使用后标记清除，新 ID 接着旧 ID 编号，快照被归档。zsh 和 bash：`less` 重新打开（显示文件的新内容，位于回放的屏幕之后），`sleep N` 不执行（zsh：放在提示符上，回车即执行；bash：打印出来）。已关闭的任务和工作组不会出现，`--discard` 归档，`stop` / `restart` 之后不询问，`--task` 只恢复 Main 和该任务。reload 后继续保存（reload 前后的历史都在，包括紧挨着 reload 之前的输出）；损坏的快照被归档并写入日志，更新 schema 的快照被拒绝并保留。无头 TUI 在创建工作组前先询问（Space 取消勾选，Enter 恢复，`d` 不恢复并创建第一个工作组） |
| `single_instance` | 每个 socket 目录只有一个 Daemon（`daemon.lock`）：socket 无法访问（chmod 000）的运行中 Daemon 会让第二个 `daemon run` 被拒绝并给出其 pid，`daemon status` 输出 `running but unreachable`，普通 `stop` 拒绝，`stop --force` 拒绝锁文件指向其他进程的情况，否则停止它（保存最终快照）；空目录上并发四个 `daemon run` 只留一个（其余退出码 0）；三次 `reload` 期间循环执行 `agstew status` 次次有应答，始终一个 Daemon、pid 不变、会话保留；热重载到不支持监听 socket 交接的构建（`daemon run --help` 中没有标记的包装脚本）仍保留锁和会话；窗格内（`AGSTEW_TASK_ID` + `AGSTEW_SOCKET` = 目标）socket 缺失或失效都报错且不启动任何东西，其他 socket 正常启动并把 `settings.json` 放在自己旁边；自动启动的 Daemon 自成会话（`setsid`），其窗格不带调用者的 `AGSTEW_*`、`CODEX_SANDBOX*` 和 Agent 会话 ID（指南中的 Daemon 规则则会送达）；最终快照很慢时（`AGSTEW_E2E_SLOW_FINAL_SNAPSHOT_MS`）`restart` 等待锁释放，新 socket 不被删除；被取代的 Daemon（socket 与锁文件被删、新 Daemon 已启动）既不写设置也不写快照，`SIGTERM` 后也不删新 socket；`agstew show` 从不启动 Daemon，并说明为何连不上（没有 Daemon、在该 socket 的窗格内、socket 无法访问而 Daemon 持有锁时给出其 pid） |
| `screenshot` | 以二进制方式运行 `agstew screenshot`。**只读约定**：在不同尺寸、其他工作组（ID、名称、标签序号、`$AGSTEW_GROUP_ID`）、text / ANSI / SVG 文件以及带 `resize:` / `wait:` 动作截屏之后，布局、Pin、预览、未读计数、Main 的未读 report、所有通知（截屏不会把通知标为已处理，不论只读、输入驱动还是打开了通知中心）与所有 PTY 尺寸均不变；不会启动 Daemon，也不会创建默认工作组。**输入驱动**：`key:?` + `wait:` 截到快捷键弹窗，`rclick:@文本` 截到卡片右键菜单，`key:Enter` + `type:` + `wait:` 在窗格里真实执行命令（`logs` 可见）且不改变其 PTY 尺寸；带注释的 `--script` 文件与 `wait-gone:`；等待超时以退出码 1 结束并把最后一帧打到 stderr；找不到的文本目标与语法错误都会给出明确报错 |
| `terminal` | 交互式 TUI（`agstew tui`）作为真实 pty 的会话首进程运行：`Ctrl-b q`、`SIGHUP`、`SIGTERM`、`SIGINT`、`SIGQUIT` 都会写出关闭鼠标上报（`?1000/1002/1003/1015/1006`）、alternate screen、kitty 键盘增强和隐藏光标的序列，且之后不再重新开启；信号会被重新触发（退出状态即该信号，`tui.log` 有记录），Daemon 继续运行；`SIGTSTP` 恢复终端并暂停进程，`SIGCONT` 重新开启各模式并重绘，之后退出再次恢复；真实 TUI 上的 `agstew show`：像终端一样应答字符格尺寸查询，`TERM_PROGRAM=WezTerm` 时以 iTerm2 协议、终端应答 kitty 查询时以 kitty 协议发送一次图片，Esc 后只擦除并重画图片所在矩形，不整屏清除（kitty 显式删除），且不再绘制；窗格中的插件标记：只在第一个标记出现时查询字符格尺寸，图片不动时只发送一次，文字滚动后擦除旧矩形（不清屏）并在新位置发送一次，在一次同步更新内；屏幕上有在 `AGSTEW_IMAGE_SCROLL=0`（不由终端滚动图片）时同样的场景：文字滚动时擦除旧矩形，图片稳定后在新位置只发送一次；两张图片时写出的字节数：静止时为零，其后一个单元格变化只需几百字节（不重发图片），持续滚动一秒期间完全不发送（WezTerm 带着图片滚动窗格，每次都复位边距）；由终端滚动图片，用一个小型终端模型（`support/vt.rs`：文字、附着在单元格上的 iTerm2 图片切片、带 `SU` / `SD` 的滚动边距）核对，其最终屏幕必须与同一状态的完整重画（TUI 挂起后恢复）逐个单元格一致：WezTerm 以 `XTVERSION` 识别时图片下方输出 20 行（不发送图片，逐帧看从不变空白也不重新变完整，在窗格顶部被截断，使用 `SU`，每次滚动后都在同步更新之内复位边距和 `DECLRMM`，`tui.log` 记录开启原因；同样场景在 `AGSTEW_IMAGE_SCROLL=0` 下测量作对比），滚轮滚动（`SD` 下移 5 行再 `SU` 回来，不发送；滚出窗格底部一部分后保持截断；完整回来时恰好发送一次；再回滚 60 行并越过回滚历史末尾，回到实时屏幕时发送一次），输出把图片从窗格顶部推出一部分后逐格滚回（用户报告的场景：图片从不停留在与其文字不符的行上，完整后回到原位），随机的输出与双向滚轮序列（连续快速或分开、回滚超过一屏、两张图片、标签隐藏或像 Claude Code 那样显示，以及底部固定输入框的窗格；种子由 `AGSTEW_E2E_SCROLL_SEEDS` 指定），每次 TUI 静止时逐张对照文字核对图片（位于其块的文字处，只在区域边缘被截断，视野中每个块都完整显示图片），最后与完整重画核对；一个类似 Claude Code 的模拟全屏 Agent（alternate screen，在固定提示行下自己滚动，底部固定输入框，重画一次写出或分两次写出）：回归测试一次小幅滚动把图片截在提示行下（两种顺序，合并的和拖尾的滚轮事件），以及随机会话，静止 600 ms 后图片对照文字、视野中的块完整显示图片、终端仍保留的图片依然显示；持续输出的窗格上打开右键菜单（不滚动，关闭后屏幕正确），以及 `TERM_PROGRAM=iTerm.app`（关闭，记录日志，沿用原来的隐藏后重发）；`AGSTEW_IMAGE_SCROLL=0` 时被滚轮一格移动的图片随后很快恰好发送一次（打印延迟）；iTerm2 数据按图片自身像素尺寸发送（`width=120px;height=60px`）；真实终端上的图片覆盖层：点击图片后只发送一次覆盖层图片，空闲时不写任何字节，一连串滚轮在缩放稳定后只发送一张，`b` 一张，Esc 关闭时不清屏 |
| `plugins` | 隔离 `HOME` 下的 `agstew plugin install / enable / disable / list [--json] / remove`：安装后默认禁用并打印声明，报告未知挂载点，每次变更后 daemon 重新扫描（`GetPlugins` 规则与 `plugins_rev`）；`[[guide]]` 文本只出现在它指定的角色 / agent 的指南中；`agstew <command>` 转发参数与退出码，对未启用插件的命令给出说明；拒绝：plugin api 2（安装时，以及手工放入时：列为 not loadable、不能启用）、缺失的 helper；错误正则或未知动作只丢弃该条声明 |

---

## 5. 无头 TUI 驱动器（`agstew_tui::HeadlessTui`）

`crates/agstew-tui/src/app/headless.rs` 把生产环境的 `TuiApp`（与 `run_tui` 相同的状态机、渲染器与输入处理）包装在 ratatui 内存后端 `TestBackend` 之上，依然是纯协议客户端：

```rust
let mut t = HeadlessTui::attach(&socket, project_dir, 160, 48).await?;
t.key_mod(KeyCode::Char('b'), KeyModifiers::CONTROL).await?; // Ctrl-b 前缀
t.key(KeyCode::Char('n')).await?;                            // 新建任务弹窗
t.click(x, y).await?; t.right_click(x, y).await?; t.drag(from, to).await?;
t.resize(120, 40).await?;
assert!(t.contains("🔍 Preview t2 · alpha"));
let (x, y) = t.find("t3 · bravo").unwrap();
let panes = &t.hit_map().panes; // 与鼠标处理使用的是同一份点击热区
```

文本提取按与 ratatui 完全一致的方式计算字符宽度，因此宽字符（emoji、中日韩文字）在 `lines()` / `text()` 中只占一个 `char`，子串断言更直观。`run_tui` 与 `HeadlessTui` 共用 `TuiApp::draw_frame` 和 `TuiApp::dispatch_event`，无头路径不会与交互路径产生偏差。

`agstew screenshot` 也基于同一个驱动器（`HeadlessTui::observe`），因此对真实二进制做冒烟测试不再需要 tmux：

```bash
export AGSTEW_SOCKET=$TMP/agstew.sock                     # 隔离的 Daemon
agstew screenshot -g g2 --size 120x36                     # 只读：工作组 g2 的文本帧
agstew screenshot -f ansi | grep -c $'\e\[[0-9;]*91m'     # 颜色（如通知红点）
agstew screenshot 'key:?' 'wait:Switch WorkGroup' -f svg -o shortcuts.svg
agstew screenshot key:Enter 'type:echo hi' key:Enter wait:hi   # 向聚焦窗格真实输入
```

不带输入动作时截屏严格只读：`Observe::ReadOnly` 会在请求离开客户端之前拒绝一切不满足 `RpcRequest::is_read_only` 的请求（一旦出现这种尝试，CLI 直接报错）；观察者在任何模式下（包括输入驱动）都不会调整 PTY 尺寸，也不会创建工作组。帧由 `agstew_tui::snapshot`（`buffer_to_text` / `buffer_to_ansi` / `buffer_to_svg`）转换，README 截图示例用的也是它；动作由 `agstew_tui::drive` 解析（语法见 `agstew screenshot --help`）。

---

## 6. 编写新的 e2e 用例

**规范（见 `AGENTS.md`）：每次改代码——无论修 bug 还是加功能——都要同时维护端到端测试。** 新增测试覆盖新功能或复现所修的 bug（修复前失败、修复后通过），并修改因本次改动而预期变化的已有测试。只要行为能通过 CLI、Daemon 或 TUI 观察到，仅有单元测试是不够的。

1. 在对应套件文件中新增 `pub fn`，并加入该文件的 `e2e_tests!["suite"; ...]` 列表。
2. 以 `let e = E2e::new("short-name");` 开始（需要 `.git_repo()`、`.default_keys()` 或额外环境变量时使用 `E2e::builder(..)`）。
3. 以用户或 Agent 的方式驱动产品：CLI 调用（`e.ok`、`e.ok_as`）、向 Agent 发送按键（`e.send`）或无头 TUI。
4. 等待可观察状态（`wait_log`、`wait_task`、`wait_until`、`Bg::wait_line`），切勿用固定 sleep 保证正确性。
5. 优先对结构化状态断言（`status --json`、`inbox --peek --json`），Agent 侧行为使用 `[fake:<id>]` 标记断言。
6. 不要在测试进程里写出一个文件后再执行它（脚本、`agstew` 的副本）：测试是同一进程里的多个线程，别的线程 fork 出的子进程在 exec 之前都持有这个写 fd，此时在 Linux 上执行该文件会偶发 ETXTBSY（"Text file busy"）。请用 `E2e::script`（或 `write_executable`），它们通过子进程 `sh` 写入；复制二进制则像 `tests/update_cmd.rs` 的 `copy_bin` 那样用子进程 `cp`。回归测试为 `copied_binary_runs_while_other_threads_fork`。

---

## 7. 持续集成（`.github/workflows/ci.yml`、`ci-macos.yml`）

CI 在 **Ubuntu**（`CI`）和 **macOS**（`CI (macOS)`）上运行 `cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace`（单元测试与本 e2e 套件），随后运行 `scripts/test-scripts.sh`，每个 Pull Request 和每次推送到 `main` 都跑。同一 PR 的新推送会取消该 PR 尚未完成的旧 run；`main` 上的 run 之间互不取消。打 tag 发版前，先确认 `main` 最新 commit 在两个平台上都是绿的。

**在维护者的 Mac 上跑 macOS（按 PR 显式选择）。** GitHub 的 macOS runner 可能排队很久。在 Mac 上，`scripts/ci-local.sh` 对已提交的 `HEAD` 跑同样的三条命令和脚本测试；commit 推送后再运行一次，它会在该 commit 上发布 `macos (local)` commit status、给 PR 打上 `macos-local` 标签，并重跑该 PR 的 `CI (macOS)` run，重跑后该作业显示为跳过（灰色，不是失败）。这种 PR 的 head 与 main 同步时合并进 `main`，`main` 上的 GitHub macOS run 也会跳过。只有有写权限的人能打标签或发布 status。步骤与规则见 [AGENTS.md §3](../AGENTS.md#3-ci-releases-and-local-macos-runs)。

**脚本测试（`scripts/test-scripts.sh`）。** 维护脚本（`ci-local.sh`、`release-macos.sh`）的任何失败都必须以非 0 状态退出。该测试会运行 shellcheck（Ubuntu 上用 `--strict`，必须通过），并用手头所有的 bash 做语法检查。它还检查 `release-macos.sh` 的退出保护：在 macOS 自带的 `/bin/bash` 3.2 下，如果设置了 EXIT trap，`cmd || ...` 列表里发生的致命错误会以 0 退出，v0.1.4 那次 stage 就是这样无声中止的。它检查 `release.yml` 保留了标记过的手工修改，编号为 `1/N`..`N/N`，N 等于 `ci-local.sh` 要求的数量；并从工作流中取出 host job 的 Cleanup 步骤，在 `bash -e` 下对一次漏了文件的 artifact 下载运行它：host 自己的 `dist-manifest.json` 和每个漏下的资产都必须出现在 `artifacts/` 中（GitHub 的 artifact 列表可能看不到几秒前刚上传的 artifact，v0.1.9 就因此发布时缺了 `dist-manifest.json`）。它用手头所有的 `python3`（包括 macOS 自带的 `/usr/bin/python3` 3.9）运行 `release-notes.py`，检查 CHANGELOG.md 的对应章节替换了 dist 的说明（v0.1.10 第一次 stage 就因 3.9 不接受的类型注解而中止）。在 macOS 上，它还会用假 `gh` 和 `/bin/bash` 运行 `release-macos.sh` 的每个子命令和 `ci-local.sh`，覆盖四种情况：GitHub 不可达、commit 尚未推送、CI run 无法停止、正常运行。它不联网，只在临时目录里写文件。

**构建版本号。** 本地构建报告 SemVer 预发布 + 构建元数据形式的版本，例如 `agstew 0.1.6-dev.12+g32d6278`（`v0.1.5` 之后的第 12 个提交；已跟踪文件有未提交修改时再加 `.dirty`）；恰好在 release tag 上、没有 git 或从源码包构建时，报告 `Cargo.toml` 中的纯版本号。版本由 `crates/agstew-cli/build.rs` 计算（构建环境中的 `AGSTEW_BUILD_VERSION` 可覆盖），二进制和 e2e 套件都读取它（`env!("AGSTEW_BUILD_VERSION")`）：`update_cmd::version_is_the_build_version` 检查格式，TUI 用例检查顶栏显示同一版本，`update_cmd::update_on_a_dev_build_compares_as_semver` 检查开发构建上的 `agstew update`（`AGSTEW_UPDATE_CURRENT` 指定参与比较的当前版本）。详见 [AGENTS.md §3](../AGENTS.md#build-versions)。

发布包由 `.github/workflows/release.yml`（cargo-dist，构建在 `release-build.yml` 中）构建，手动触发：`gh workflow run release.yml --ref vX.Y.Z -f tag=vX.Y.Z` 在 GitHub 上构建全部四个 target；`scripts/release-macos.sh stage|publish` 是可选路径，macOS 包在 Mac 上构建；`scripts/release-macos.sh verify <tag>` 可检查任意一个 release（13 个资产、校验和、包内文件、二进制、安装脚本、从上一版 `agstew update`），两条路径（包括默认的 GitHub 路径）之后都必须运行它。见 [AGENTS.md §3](../AGENTS.md#3-ci-releases-and-local-macos-runs)。
