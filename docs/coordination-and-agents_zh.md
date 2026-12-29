# 主子协同协议与多厂商 Agent 扩展架构

[English](./coordination-and-agents.md) | 简体中文

本文档说明 `agstew` 的**纯文本事件信箱协议**、**单二进制动态上下文注入机制**、已内置的 4 家主流 Agent 适配器（`claude`、`agy`、`codex`、`opencode`），以及如何扩展接入新 Agent。

---

## 1. 纯文本事件信箱（Event Mailbox）

子任务调用 `agstew report` 或子进程退出时，Daemon **绝不自动向主任务 PTY `stdin` 强塞字符**（避免打断用户打字或误触交互式 TUI 菜单），而是将结构化消息写入目标任务的**纯文本事件信箱**并广播到事件总线，由主任务按自身机制主动消费：

- **流式单行唤醒 `agstew watch`（适配 Claude Code `Monitor`，生命周期与子任务严格绑定）**
  - 每次有新汇报或子进程退出即向 `stdout` 输出单行纯文本并立即 `flush`，由 `Monitor` 异步中断唤醒主任务，平时不阻塞用户与主任务正常对话。
  - 注入的协同指南会写明完整调用方式，因为 `Monitor` 是 Claude Code 的延迟加载工具（deferred tool）且有必填参数：先用 `ToolSearch` 查询 `"select:Monitor"` 加载，再以 `command="agstew watch"`、`description="agstew subtask reports"`、`timeout_ms=1800000`（上限 30 分钟；到期时若仍有活跃子任务则重新挂上）调用 `Monitor`。
  - **自动随子任务关闭而退出**：当工作组内被监听的子任务全部退出或在界面/命令行中被关闭（`Close` / `agstew kill`）时，Daemon 立即结束 `watch` 流，使 `agstew watch` 进程以 `exit 0` 立即退出，从而联动关闭 Claude Code 后台的 `Monitor`（不会残留 30 分钟超时等待；若需手动永久监听可传 `--persistent`）。子进程**自然退出**会推送 `exited` 事件；**用户主动关闭**子任务则不写信箱、不推送事件，避免主任务被唤醒后对"关闭"一事发表评论（只留下 `Monitor` 结束那一行）。
- **子任务忘记汇报时的兜底**：(1) 子任务指南把“每个任务（包括之后追派的指令）都以 `agstew report --status done` 结束”放在第一条并标注 IMPORTANT；(2) `agstew send` 发给 Agent 子任务时会追加一行提醒其执行 `agstew report --status done`（`/斜杠命令`、`!shell` 输入、已经提到 `agstew report` 的文本、`--no-reminder` 或设置了 `AGSTEW_NO_REPORT_REMINDER=1` 时不追加）；(3) 子任务在一段运行期内持续输出至少 10 秒后未汇报就静默下来，Daemon 会向最近的存活祖先推送 `event=status status=idle`（每个忙碌周期一次，附最后一行输出），`watch` / `wait` 依然能唤醒主任务，主任务再用 `agstew logs <id> --tail 80` 查看。这段时间从第一次输出算到最后一次输出，短于空闲阈值的停顿不会打断它，窗格尺寸变化或 `agstew reload` 后的重绘不计入。因此单个字节、一小段输出或周期性的少量输出（时钟、进度刷新）都不会唤醒主任务。
- **系统提示词里没有指南的 Claude 会话**（`--resume` / `--continue`、后台任务）：Claude Code 恢复会话时不会应用 `--append-system-prompt`；把会话转成后台任务时，它会直接重新执行自己的二进制（`--fork-session --resume <记录文件>`，不经窗格 Shim），带上 `--settings` 钩子和窗格的环境变量，却不带 `--append-system-prompt`。因此窗格 Shim（以及直接启动）还会通过 `--settings` 传入一个不设 matcher、对所有 `source` 都触发的 SessionStart 钩子，执行 `agstew hook session-start --agent claude`。钩子记录会话 ID，并对 `startup` 以外的所有 `source` 以 `additionalContext` 返回指南：`resume`、`fork`（转后台任务时的重新拉起）、`clear`、`compact`、未知的 source 以及没有 source。只有 `startup` 的进程是 agstew 自己带着系统提示词里的指南启动的；环境变量是继承来的（包括 `AGSTEW_SHIM_INJECTED_CLAUDE=1`），无法区分重新拉起的进程，所以在经 Shim 启动的进程里 `/clear` 或压缩之后指南会出现两份，这无害。不会改动用户的 Claude 配置。
- **Main 何时派子任务**（steward 指南，所有 Agent；是指南的第一条指令）：*Delegation first*。Main 在处理请求前、**以及每当发现工作比看起来更大时**，都要重新决定是否派子任务。满足任一条件即默认派出：预计超过约 3 次工具调用；要逐个处理一个列表（文件、文档、链接、PR、主机），无论每项多简单；包含两块以上互不依赖的部分；自己要忙超过几分钟；或会改动系统（安装、卸载、升级）。非代码工作同样适用（查询、阅读或从文档中提取、调研、写作）。自己的侦察只用 1–2 次调用来估量规模；一旦发现列表或更多工作，即使已经开始也要停下，带着已找到的信息（路径、ID）派出。只有单个简短回答、或严格需要上一步结果留在自己上下文中的步骤才自己做，并在派出后立即告诉用户派了什么。子任务指南不含这条规则。
- **派生的子任务运行什么**（`agstew spawn`；steward 指南和通用指南在 spawn 命令后附有这条规则）：`-- <cmd>` 原样运行该命令；显式 `--agent <id>` 优先级最高；只给 `--prompt` 不给 `--agent` 时，运行父任务当前正在运行的 Agent（`--parent`，否则 `$AGSTEW_TASK_ID`，否则该组的 steward），Main 不用写出 Agent 名即可派给同类 Agent；什么都不给（或 `--agent shell`）则启动交互式 `$SHELL`，与 Main 拉起 Shell、TUI 新建普通终端一致。非空的 `--prompt` 绝不会被静默丢弃：与 `--agent shell|sh|bash|zsh` 同用、与 `-- <cmd>` 同用，或不给 `--agent` 而父任务本身是普通 Shell 时，daemon 会在分配任务编号之前拒绝这次派生，不留下任何任务，并在错误中说明 `--prompt` 需要 Agent 适配器（`--agent <id>`，列出已注册的 Agent），或去掉 `--prompt` 以启动 Shell / 执行 `-- <cmd>`。空的或纯空白的 `--prompt` 视为没有 prompt。输出行写明实际运行的 Agent：`spawned task=<id> group=<id> title="..." worktree=<name|-> agent=<id|shell> cwd=<dir>`（`--json` 中为 `agent_id`）。
- **长等待放后台**（所有子任务指南；steward 指南只说明子任务已经有这条，Main 无需在 `--prompt` 里重复）：CI、发版流水线、需要几分钟的构建或测试套件不能阻塞子任务。成功和失败两种结束状态都要覆盖，等待期间继续干活或先汇报；在结果出来前汇报时要说明还有什么在等。措辞按各 Agent 的实际能力：Claude Code 用 Bash 工具的 `run_in_background: true`，或对每种结束状态都输出一行的命令挂 `Monitor`；`agy` 用 Antigravity Background Task（`run_command`，`WaitMsBeforeAsync: 500`）并由 Reactive Wakeup 唤醒；Codex、OpenCode、自定义 Agent 和普通 Shell 用 agstew 本身：把命令作为自己的子任务运行（`agstew spawn --title "<what>" -- sh -c '<cmd>'`），其 `event=exited`（带退出码）通过 `agstew inbox` 送达，没有别的事可做时用 `agstew wait --any --timeout 300` 等待。
- **Main 的每轮提醒**（设置 `delegation_reminder`，默认开启）：只在会话开始时注入一次的规则在长对话里会逐渐失效，因此在 Agent 提供「每次提交提示词」钩子时，用户发给 Main 的每条消息还会附带一行上下文：`` [agstew] Main: delegate with `agstew spawn` (a subtask in its own pane, not your built-in subagent tool) if this takes more than ~3 tool calls, repeats over a list, has independent parts or changes the system — code or not; scout with 1–2 calls at most. No agstew guide in your context? Run `agstew context --agent <agent>`. ``（`<agent>` 为 `claude` 或 `opencode`）。这一行可以独立理解：即使 Main 丢了指南，它也点明了该用的命令以及如何重新打印指南 它按轮附加（不会在提示词中累积），只给 Main，不给子任务。**Claude Code**：Main 的 `--settings`（与 SessionStart 钩子同一份会话级 JSON，不改动用户的 Claude 配置）注册一个 `UserPromptSubmit` 钩子，执行 `agstew hook user-prompt-submit --agent claude`；它在 Main 的窗格中输出 `{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"<那一行>"}}`，对子任务、agstew 之外或设置关闭时不输出任何内容。钩子向运行中的 Daemon 查询设置（最多 200 ms），查不到时读 `~/.agstew/settings.json`，再不行视为开启。在 Settings（*Main: Delegation Reminder Per Turn*）中关闭，或在 `~/.agstew/settings.json` 中写 `"delegation_reminder": false`（Daemon 启动时读取）。**OpenCode**：只在 Main 的启动配置中传入的 agstew 插件（见 §3）。`agy` 与 `codex`：不支持，见 §3 的表。
- **`done` 汇报的输出落定（Settle）后再唤醒**：交互式 Agent（尤其 Claude Code）常在调用 `agstew report --status done` 工具后继续流式输出最终答复。为避免主任务在子任务最终输出完成前就开始总结，`watch` / `wait` 对 `status=done` 的汇报会先等待发送方 PTY 静默满一个空闲阈值（最长 60s，`DONE_SETTLE_MAX_MS`）再投递；`blocked`、普通汇报、`reply` 与 `exited` 事件仍立即投递。同时注入的协同提示词约定：子任务必须把 `report --status done "<完整最终结果>"` 作为**最后一步**且正文携带完整结果，进度更新只用 `agstew card`；主任务只有收到 `status=done` 或 `exited` 才视为子任务完成，总结前须用 `agstew status` 确认所有派发的子任务均已完成。
- **单次退出唤醒 `agstew wait --any`（适配 Antigravity `agy` Background Task）**
  - `agy` 通过 `run_command`（设 `WaitMsBeforeAsync: 500` 与 `BypassSandbox: true`，见下文）将 `agstew wait --any` 挂入后台任务栏并正常结束当前回合；任一事件到达时命令打印纯文本并 `exit 0`，直接触发 `agy` 的 **Reactive Wakeup** 自动唤醒（处理完后若仍有活跃子任务再续挂一条即可）。
  - 子任务遇到阻塞需要请示主任务时，执行 `agstew report --status blocked "<问题>"` 后同样执行 `agstew wait` 挂起；主任务调用 `agstew reply <task-id> "<批复>"` 即通过纯信箱直接唤醒子任务。
  - **agy 终端沙箱与 agstew socket**：agy 的 `auto` 模式（1.5.7 起为默认）或开启 `enableTerminalSandbox` 时，agy 执行的每条命令都在 macOS Seatbelt 沙箱内（Linux 为命名空间）。已在 agy 1.5.30 上验证：沙箱内对 agstew socket 的 `connect()` 以 `EPERM` 失败，尽管 `--add-dir <socket 所在目录>` 让该目录可写（在其中创建、绑定、删除 socket 文件都能成功，0.1.8 之前的 agstew 正因此在沙箱内替换掉了正在使用的 socket）。agy 没有“只为某条命令放宽沙箱”的规则；命令只有在模型通过 `run_command` 的 `BypassSandbox: true` 请求时才会离开沙箱，此时 agy 会询问用户，除非 `~/.gemini/antigravity-cli/settings.json` 的 `permissions.allow` 中有覆盖该命令行的 `command(...)` 允许规则（`auto` 模式下 agy 还会放行它判定为可逆的命令，例如 `agstew status`，但不包括 `agstew report`）。因此 agstew 做两件事：
    1. agy 指南以第 0 条开头：每条 `agstew` 命令从第一次起就带 `BypassSandbox: true` 运行，且单独写成一条纯命令，运行 `agstew wait` 的 Background Task 也一样。
    2. 只有执行 `agstew install` 时（未加 `--skip-agy-hook`，且存在 `~/.gemini/antigravity-cli`），agstew 才会在该 `settings.json` 的 `permissions.allow` 中加入 `"command(agstew)"`，文件其余内容保持不变；不是纯 JSON 的文件不会被改动（`agstew install` 会提示需要添加的内容）。这与你在 agy 的确认框里选择 “always allow for commands that start with 'agstew' (Persist to settings.json)” 时 agy 自己写入的规则相同。`agstew` 本就能让 Daemon 运行任意命令，因此没有扩大能力范围；其他命令仍在沙箱中。删掉这一行即可恢复逐次确认。首次启动绝不写入该文件（只登记钩子）：没有这条规则也不会出错，只是 agy 对每条在沙箱外运行的 `agstew` 命令都会请你确认（你也可以在确认框里自己选择 “always allow”）；`agstew --help` 与 `agstew install --help` 会提示执行 `agstew install`。
    - agy 对命令行中的每条命令逐词匹配该规则。能匹配（不询问）：`agstew ...`、`agstew a && agstew b`、`cd <目录> && agstew ...`、`VAR=x agstew ...`。不能匹配（agy 会询问）：与其他程序用管道或 `;` / `&&` 连接（`agstew status | head`、`echo hi && agstew ...`）、参数中含 `$(...)`、用绝对路径调用二进制。这里不使用 `--settings` 参数：它的 `permissions` 会在该会话中替换用户的规则列表，而不是追加。
- **通过 `codex queue` 推送唤醒（适配 Codex 主任务）**
  - Codex 没有 `Monitor`：后台命令不会唤醒模型，钩子也无法开启新回合。自 codex-cli 0.177 起（已在 0.177.4 上验证），`codex queue --thread <id> --message <text>` 可以做到：线程已加载且空闲时约 2 秒内以该消息开启新回合，忙碌时则在之后作为独立回合运行。Daemon 向一个存活的、前台 Agent 为 `codex` 且已知线程 ID 的主任务投递信箱事件（`report`、`exited`、`status idle`、`reply`）时，会以一行以 `[agstew event]` 开头的消息调用该命令（发送方、事件类型、状态、正文前 120 个字符，以及"运行 `agstew inbox` 和 `agstew status`"）。此时主任务指南写明：会话开始时先运行一次 `agstew status`（让 agstew 得知 `CODEX_THREAD_ID`），派出子任务后正常结束回合，不要运行 `agstew wait` / `agstew watch` 或轮询，收到 `[agstew event]` 消息时运行 `agstew inbox` 和 `agstew status`。
  - **合并唤醒**：推送一次后，在该主任务读取信箱（`agstew inbox`、`wait`、`watch`）之前或 10 分钟内不再推送，多条汇报只触发一个回合。主任务自己正阻塞在 `agstew wait` / `watch` 中时不推送（由该调用投递事件）。
  - **真实二进制、无覆盖参数**：Daemon 运行其 `PATH` 上第一个不是 agstew Shim 的 `codex`（设置 `CODEX_HOME` 的包装脚本按原样使用），只带 `queue --thread --message`：不加 `-c`（有配置覆盖时 codex 拒绝排队，这也是 `queue` 成为窗格 Shim 透传子命令的原因），也从不加 `--resume`。调用在独立线程中运行，15 秒后被终止；Daemon 从不等待它。
  - **仅在支持时启用，否则行为不变**：`codex queue --help` 必须描述 `--thread` 与 `--message`（旧版 codex 会以退出码 0 打印主帮助）；结果按二进制缓存 10 分钟。不支持时，或 Daemon 环境中设置了 `AGSTEW_CODEX_QUEUE_WAKE=0` 时，主任务指南保留 `agstew wait --any --timeout 300`，也不推送。线程 ID 尚未得知或调用失败（非 0 退出、超时）时，事件照常留在信箱中，`~/.agstew/logs/daemon.log` 记录原因（`codex wake for <task> not sent (...)`）；失败的推送不会阻止下一次推送。
  - **仅限主任务**：Codex 子任务仍用 `agstew report --status blocked` + `agstew wait`（批复通过信箱送达正在等待的子任务；停在输入提示处的子任务则像以前一样由 agstew 键入）。
  - **Codex 沙箱与 agstew socket**：Codex 默认的 `workspace-write` 沙箱（无网络）下，无论 socket 放在哪里，连接 agstew socket 都会因 `EPERM` 失败，Codex 主任务既无法上报线程 ID，也读不了信箱。范围最小的解法（已在 0.177.4 上验证）是在 `$CODEX_HOME/rules/default.rules` 中加一行：`prefix_rule(pattern=["agstew"], decision="allow")`。此后以 `agstew` 开头的命令在沙箱外运行且无需逐次批准（`agstew` 本就能让 daemon 运行任意命令，因此没有扩大能力范围），其余命令仍在沙箱中。Codex 只对“纯”命令应用该规则：单个 `agstew ...` 调用，或用 `&&` 串起的多个调用，不带管道，引号内不含 `\"` 转义。其他写法仍在沙箱中运行，并以 `cannot reach the agstew daemon socket` 报错（绝不会删除 socket 或另起 daemon）。Codex 指南编号列表的最后一条写明了这一点。关闭沙箱或开启 `sandbox_workspace_write.network_access` 同样可行，但放开的远不止 agstew。
  - **任何沙箱（Codex、`agy` 等）与 Daemon**：在 agstew 窗格内（设置了 `$AGSTEW_TASK_ID`），若 `$AGSTEW_SOCKET` 就是目标 socket，命令绝不会启动 Daemon：该窗格的 Daemon 必定在运行，因此那里出现 `cannot reach the agstew daemon socket` 说明有东西拦截了 socket（`agy` 的沙箱放行 `unlink` 和 `bind`，但 `connect` 会以 `EPERM` 失败）。Daemon 本身持有 `<socket 目录>/daemon.lock`，所以即使在沙箱里显式运行 `agstew daemon run` 也会被拒绝，并给出正在运行的 Daemon 的 pid。所有指南（各适配器与通用指南）末尾都有同一条规则：遇到该错误时不要运行 `agstew start` / `restart` / `stop` / `daemon run`，也不要删除 socket 或 `daemon.lock`；把错误原文告诉用户，由用户让 `agstew` 在沙箱外运行。详见 [architecture_zh.md](./architecture_zh.md#单实例daemonlock)。
  - 已知限制：最后一个客户端（TUI）离开约 60 秒后 Codex 会卸载线程，此时排队的消息要等线程再次加载才会运行（agstew 从不传 `--resume`）。空闲线程自动开启回合是 0.177.4 上观察到的行为，Codex 未在文档中说明。
- **轻量纯文本巡检**
  - 首选结构化状态：`agstew status` 与 `agstew inbox`（几十字节级纯文本）。
  - 兜底尾部日志：`agstew logs <task-id> --tail 30`（读取剥离 ANSI 转义序列后的干净纯文本，适合不会主动调 `report` 的普通 Shell 构建/测试任务）。
- **向下分发决策（`reply` 信箱批复 vs `send` 终端追派）**：
  - `agstew status` 会显式输出每个子任务的 `alive`（进程是否存活）与 `waiting_mailbox`（是否正挂在 `agstew wait` 等批复，或已汇报 `blocked` 即将进入等待）：
    1. **`waiting_mailbox=true`**：子任务正处于阻塞请示等待态，主任务应调用 `agstew reply <task-id> "<批复>"` 走纯信箱唤醒。对已汇报 `blocked` 的子任务，即使它还没进入 `agstew wait`，批复也一定进信箱，之后的 `wait` 会立即取到。
    2. **`alive=true` 且 `waiting_mailbox=false`**：交互式子任务（如已完成上一轮任务停在输入提示符的 `agy` / `claude` / `codex` / `opencode`，或正在运行需要由子 Agent 自身机制决定 steer/排队的新指令），主任务应调用 `agstew send <task-id> "<新任务>"` 直接向其终端提交。
       - **自适应发送键解析（适配用户自定义快捷键如 `cmd+enter`）**：`agstew` 不仅在窗格 Shim 启动 Agent 时自动登记该任务的活跃 `agent_id`（该 Agent 进程退出后登记自动失效，窗格恢复按普通 Shell 处理），还会在执行 `agstew send`（及 `reply` 自动兜底转发）时通过对应 `AgentAdapter` 自动读取本机快捷键配置（Claude Code `~/.claude/keybindings.json`、Codex `~/.codex/config.toml`、OpenCode `~/.config/opencode/tui.json`、Antigravity `~/.gemini/antigravity-cli/keybindings.json`（取绑定到 agy 提交动作 `cli.enter` 的按键，vim 模式下取 `vim.insert.submit`：当 Enter 被改绑为 `prompt.insert_newline` 时，单独的 Enter 只会在输入框里换行），或环境变量 `$AGSTEW_SUBMIT_KEY_<AGENT>` / `~/.agstew/submit_keys.json`），将配置中的发送键（如 `cmd+enter` $\rightarrow$ Kitty CSI-u `\x1b[13;9u`、`ctrl+enter` $\rightarrow$ `\x1b[13;5u`、多步弦 `ctrl+x ctrl+s` 等）与正文分帧发送，也支持 `--submit-key <key>` 显式覆盖。
    3. **`alive=false`**：一次性命令子进程已退出，需调用 `agstew spawn` 重新拉起新子任务。
- **混合实时状态感知（协议上报 + PTY 输出流活跃度）**：
  - 除显式 `agstew card` / `agstew report`（如 `blocked` / `done`）与进程退出码检测外，Daemon 实时追踪每个 PTY 的输出流活跃时间戳：无论主任务还是子任务，只要正在思考（刷新终端 Spinner）或执行命令持续产生输出，卡片状态即自动切换为 `RUNNING`；当终端静默超过阈值（默认 `1.8s`，可在 TUI `Settings` 菜单实时调节）后自动回落至 `IDLE`（或保持已上报的 `DONE` / `BLOCKED`）。

### 给用户的通知

信箱是给 Agent 的，**通知**是给你的。通知由 Daemon 按工作组保存，TUI 中显示为标签页和卡片上的标记（`●` / `!N`）、`🔔 N` 铃铛与通知中心（见 [tui-and-layout_zh.md](./tui-and-layout_zh.md)）。通知分两种：**info**（有事情完成或失败；看过即算处理）和 **decision**（有事情等你回答；只能显式处理）。只有以下情况会产生通知：

| 来源 | 通知 |
|---|---|
| 子任务的 `agstew report --status done` 送达本组 Main | info：标题为汇报第一行（最多 120 个字符），正文为完整汇报 |
| 子任务向 Main 的 `agstew report --status blocked` 10 分钟后仍未得到答复（Daemon 设置 `blocked_escalation_ms`，`0` 为关闭） | decision，内容为该问题 |
| 任务（包括 Main）以非 0 退出码退出，且之前没有汇报 `done` | info `Exited with code N`，附最后 8 行输出 |
| Main 执行 `agstew notify raise` | info 或 decision |

其他事件都不会产生通知：进度汇报、子任务之间的汇报、`agstew card`、`send`、`reply`、终端输出、running ↔ idle、正常退出（退出码 0）、关闭任务、窗格尺寸变化或 `agstew reload` 后的重绘，以及 `agstew screenshot`。

blocked 问题一旦得到答复就不再计时：`agstew reply`、`agstew send`（或在该任务里按 Enter 输入）、新的汇报、任务离开 `blocked` 或任务退出。如果它已经变成 decision，Daemon 会把该 decision 标为由 `steward` 处理，理由为答复内容。关闭任务时，它未处理的通知会被标为已处理，理由为 `<task> was closed`；关闭工作组会删除其全部通知。所有已处理的通知都可以重新打开。每个工作组保留最近 100 条已处理通知；未处理的通知不会被丢弃。通知在 Detach 和 `agstew reload` 后仍保留。从没有通知功能的旧版本升级上来时列表为空；热重载回这样的旧版本会丢失通知（会话保留）。

命令行（`agstew notify --help` 列出全部参数）：

```bash
agstew notify list [-g <group> | --all-groups] [--handled] [--json]      # 默认：$AGSTEW_GROUP_ID，否则所有工作组
agstew notify raise [-k info|decision] [--task <id>] "<标题>" ["<详情>"]
                                       # 任务默认取 $AGSTEW_TASK_ID，否则为本组 Main
agstew notify ack <id>... [--by user|steward] [--reason "<理由>"]
                                       # 即 `resolve`；在任务内 --by 默认为 steward，此时必须给出 --reason
agstew notify reopen <id>...
agstew notify status | on | off [--json]   # 见下面的开关
```

**关闭通知。** 对所有工作组生效的同一个开关，默认打开：`agstew notify off` / `on`、TUI 设置里的 *Notifications* 一行，或通知中心内按 `o`。关闭期间：
- 上表中的任何来源都不产生通知；关闭前或关闭期间提出的 blocked 问题之后也不会升级，重新打开通知不会补发关闭期间发生的事；
- `agstew notify raise` 以退出码 1 失败，提示 `not raised: the user turned notifications off (…); tell the user in the chat instead`，主任务指南要求 Main 此时只在对话里询问；
- 已有的未处理通知保留，不清空。TUI 隐藏它们的标记、显示弱化的 `🔕`；通知中心仍列出它们，也可以照常处理。重新打开后它们再次显示，因为它们仍未处理。如果清空，就等于替用户把尚未决定的 decision 标成已处理；
- `agstew notify status` 输出 `notifications: off …`（`--json`：`{"enabled": false, "open": N}`），`agstew notify list` 第一行是 `notifications: off`（其 `--json` 输出不变）。

开关是 Daemon 设置，和 TUI 的其他 Daemon 设置（主题、静默阈值、Pin 默认值）一起保存在 `~/.agstew/settings.json`，因此 `agstew reload`、重启 Daemon 和升级后都保持；热重载经过不认识该设置的旧版本时也会保留。

id 不存在、已处理（`ack`）或仍未处理（`reopen`）时，命令以退出码 1 失败，整批都不做改动。主任务指南要求 Main 在需要用户做决定时发起一条 decision，事情解决后用 `ack` 附理由处理；done 汇报、未答复的问题和失败退出会自动产生通知，Main 不必重复。

### 注入托管终端的环境变量
每个由 `agstew` 托管的 PTY 自动注入以下上下文变量（CLI 子命令会自动读取作为默认值）：
- `AGSTEW_SOCKET`：当前 Daemon Unix Domain Socket 路径
- `AGSTEW_GROUP_ID`：所属工作组 ID（如 `g1`）
- `AGSTEW_TASK_ID`：当前任务 ID（如 `g1.t1`）
- `AGSTEW_PARENT_ID`：父任务 ID（子任务具备）
- `AGSTEW_ROLE`：`steward`（主任务管家）或 `worker`（子任务）

**任务 ID 按工作组划分**：每个工作组的任务都从 `t1`（主任务）开始编号，完整 ID 为 `<组>.t<n>`（如 `g2.t3`），不同工作组之间不会串号。TUI 中只显示短编号（`t3`）。所有 CLI 命令与 RPC 也接受短编号：依次按命令自身的工作组、`$AGSTEW_GROUP_ID`（agstew 窗格内自动设置）、跨组唯一匹配进行补全；若短编号同时存在于多个工作组则报错，并提示使用完整 ID 或 `-g`。

**派生子任务的 Pin 规则**：在任务内部拉起的子任务（Agent 执行 `agstew spawn`，即设置了 `$AGSTEW_TASK_ID`）默认**不 Pin**，不会挤占用户的会话区；它以卡片形式出现，点击即可临时预览。用户在外部终端执行 `agstew spawn` 创建的任务遵循 TUI 的「Pin New Tasks by Default」设置（默认开启）。`--pin` / `--no-pin` 可覆盖上述默认行为。

---

## 2. 单二进制动态上下文注入（无需外置 Skill）

所有协同指令模板均直接编译在 `agstew` 二进制内部，随二进制升级自动同步，不生成任何外置静态 `SKILL.md` 文件（从而不污染全局 `/skills` 列表，也不存在文档与二进制版本脱节问题）。无需执行任何配置命令：安装脚本会把 `agstew` 放进 `PATH`，其余配置自动完成（可选的 `agstew install` 可显式重做一遍）：

1. **位于全局 `PATH`**：安装脚本会把 `agstew` 放到 `~/.local/bin`（`agstew install --bin-dir` 可复制到其他目录）。
2. **窗格级 `PATH` 透明垫片（In-Pane PATH Shim）**：
   - Daemon 仅在受控子终端内部将 `~/.agstew/shims` 置顶（并配合 `~/.agstew/zdotdir` 确保交互式 `zsh` 执行完用户 `~/.zshrc` 后依然保持 `shims` 优先，宿主机外部普通终端完全不受影响）。
   - 用户在窗格内输入 Agent 命令时，`agstew shim <bin>` 自动按对应 `AgentAdapter` 的规则附加会话级系统提示词参数（或运行时配置环境变量）并 `exec` 替换为真身进程；遇到 `--help`、`--version` 或 `mcp` / `auth` 等管理子命令则原样透传。
3. **条件触发的 `SessionStart` 启动钩子（针对无命令行系统提示词参数的 `agy`）**：
   - `agy` 交互态不提供类似 `--append-system-prompt` 的命令行参数，因此首次启动时（存在 `~/.gemini` 目录且未设置 `AGSTEW_NO_AUTO_SETUP=1` 时；或显式执行 `agstew install`）agstew 会在 `~/.gemini/config/hooks.json` 中无损合并一条 `agstew-session-context` 钩子，调用 `agstew hook session-start`。
   - 在 `agstew` 外部终端运行 `agy` 时，因不存在 `$AGSTEW_TASK_ID`，钩子直接返回 `{}`（零上下文注入、零 Token 消耗）；在 `agstew` 窗格内运行 `agy` 时，钩子自动返回 `injectSteps.systemMessage`，静默注入当前身份与协同规范。

4. **你的偏好（`agstew prefs`）**：每份指南末尾附上适用于该任务的用户本机偏好：先是全局文件，再是任务所属项目的文件。偏好是自由格式的 Markdown，保存在 `~/.agstew/` 下，从不写进仓库（无需提交，也无需 gitignore）：

   | 层级 | 文件 |
   |---|---|
   | 全局 | `~/.agstew/preferences.md` |
   | 项目 | `~/.agstew/projects/<name>-<hash>/preferences.md`（旁边的 `root` 文件记录项目路径） |

   - **项目**：任务目录所在的 Git 仓库根目录；关联的 Worktree（如 `agstew spawn --worktree` 创建的）归属其主仓库，子模块是独立的项目，不在 Git 中时目录本身就是项目。这里的目录指 Agent 启动时所在的目录：直接启动时为任务目录，在 Shell 中启动（Shim）或经 `SessionStart` 钩子注入时为窗格的当前目录。
   - **Agent 如何对待**：指南把它们标为用户在本机的偏好，优先于仓库文档中描述的默认做法，但不是越权许可（原本需要批准的操作仍需批准）。每个文件最多注入 8 KiB，超出部分截断，并提示用 `agstew prefs show` 查看全文。
   - **生效时机**：Agent 启动时读取。已在运行的任务不会被更新；每份指南都说明 `agstew prefs show` 可查看当前偏好，`agstew context` 会重新生成指南。没有偏好时，指南里只有一行说明。
   - **记录**：Main 的指南要求它在用户表达长期偏好（“以后都……”）时用 `agstew prefs append`（当前项目，或加 `--global`）记下来，并告知用户。
   - **独立于 Daemon**：这些文件不属于 Daemon 状态，`agstew reload`、升级和回滚都不会影响它们；`agstew prefs` 命令不需要 Daemon。
   - **不要放密钥**：Agent 能看到全文，不要写入 token、密码或密钥。

   ```bash
   agstew prefs show [--global | --project] [-C <dir>] [--json]   # 默认：此处适用的偏好（先全局，后项目）
   agstew prefs path [--global | --project] [-C <dir>]            # 文件路径，不论是否存在（默认：项目）
   agstew prefs append [--global] "<偏好>"                         # 单行文本会成为 `- ` 列表项；`-` 读取 stdin
   agstew prefs set [--global] "<markdown>" | -                   # 替换；原内容保存在 preferences.md.bak
   agstew prefs edit [--global]                                   # $VISUAL / $EDITOR（默认 vi）
   agstew prefs clear [--global]                                  # 删除（原内容保存在 .bak）
   agstew prefs list                                              # 列出所有偏好文件
   ```

5. **插件指南文本**：偏好之后是已启用插件（[插件](./plugins_zh.md)）中面向该任务角色和 agent 的 `[[guide]]` 片段，每段用 `<<< plugin <name> … >>>` 包起来。与偏好一样，在生成指南时读取；inline-image 插件用它把标记格式告诉 agent。

---

## 3. 内置 4 家主流 Agent 适配矩阵

可运行 `agstew agents` 查看所有已注册适配器及本机二进制检测结果：

| Agent ID | 二进制 | 推荐唤醒方式 | 静默上下文注入实现 |
|---|---|---|---|
| `claude` | `claude` | `Monitor` 工具后台流式运行 `agstew watch` | 窗格 Shim 自动追加 `--append-system-prompt "<guide>"` 以及 `--settings` 钩子（SessionStart；Main 另有每轮 `UserPromptSubmit` 提醒） |
| `agy` | `agy` | Background Task (`WaitMsBeforeAsync: 500`, `BypassSandbox: true`) 运行 `agstew wait --any` | 条件 `SessionStart` 钩子注入隐藏 `systemMessage` + 窗格 Shim 补充 `--add-dir ~/.agstew` + 在 agy 的 `settings.json` 中为其终端沙箱加入 `command(agstew)` 允许规则（由 `agstew install` 添加） |
| `codex` | `codex` | 主任务：通过 `codex queue` 推送 `[agstew event]` 消息（codex-cli ≥ 0.177）；否则及子任务：`agstew wait --any` / `agstew inbox` | 窗格 Shim 自动追加 `-c developer_instructions="<guide>"` |
| `opencode` | `opencode` | `agstew wait --any` / `agstew inbox` | 窗格 Shim 动态生成 `~/.agstew/context/<task>-opencode.md` 并无损合并至 `OPENCODE_CONFIG_CONTENT` 的 `"instructions"`（Main 另加每轮提醒 `"plugin"`） |

**Main 的每轮派子任务提醒**（`delegation_reminder`，见 §1）：各 Agent 的支持情况。

| Agent | 每次提交提示词的钩子 | 提醒 | 原因 |
|---|---|---|---|
| `claude` | `UserPromptSubmit`（`additionalContext`），会话级 `--settings` | 有 | 可按次启动开启，不写用户配置 |
| `codex` | `UserPromptSubmit`（可经 `-c hooks.UserPromptSubmit=...` 传入） | 无 | 未标记为可信的钩子会被跳过，除非 Codex 以 `--dangerously-bypass-hook-trust` 运行，agstew 不会替用户加这个参数 |
| `agy` | `PreInvocation`（每次模型调用），`injectSteps` | 无 | 只能写在全局 `~/.gemini/config/hooks.json` 或受信任工作区的 `.agents/hooks.json`，且注入的步骤会留在对话里，提醒会逐轮累积 |
| `opencode` | 插件钩子 `chat.message`（每条用户消息）+ `experimental.chat.system.transform`（每次模型请求） | 有 | 对 Main，窗格 Shim / 直接启动时写出 `<runtime>/context/agstew-opencode-delegation-reminder.js`，并加入本次启动的 `OPENCODE_CONFIG_CONTENT` 的 `"plugin"` 数组（保留用户自己的插件；不向 opencode 的配置目录写任何文件）。插件在每条用户消息时执行 `agstew hook user-prompt-submit --agent opencode`（Main 且设置开启时输出那一行，否则无输出），并把这一行追加到该轮模型请求的系统提示词中；系统提示词每次请求都重建，因此不会累积。`system.transform` 在 opencode 中标为实验性 |

**重启后恢复**（`agstew resume`，见[架构文档](./architecture_zh.md#重启后恢复reboot-snapshot)）：每个适配器说明如何得知并恢复会话（`AgentAdapter::session_id_env`、`resume_args`、`build_resume_launch`；`agstew agents` 的 `resume` 列）。

| Agent | 会话 ID 来源 | 恢复方式 | 说明 |
|---|---|---|---|
| `claude` | 启动时指定 `--session-id <uuid>`；`SessionStart` 钩子的 stdin（`session_id`，每次启动都会触发，包括 `/clear`、`/compact` 以及转后台任务时的 fork，fork 出的新 ID 替换旧 ID）；工具调用中的 `CLAUDE_CODE_SESSION_ID` | `claude --append-system-prompt <guide> --settings <hook> --resume <id>` | 除 `startup` 外的所有 `source`，钩子都会重新补充指南 |
| `codex` | 工具调用中的 `CODEX_THREAD_ID` | `codex -c developer_instructions=<guide> resume <id>` | 该变量 Codex 未写入文档；在 codex-cli 0.169 中可见 |
| `agy` | 工具调用中的 `ANTIGRAVITY_CONVERSATION_ID` | `agy … --conversation <id>` | 该变量未写入文档；在当前 `agy` 中可见 |
| `opencode` | 无（运行中的 TUI 没有公开的方式告知会话 ID） | 带任务标题、摘要和最后输出重新启动 | `opencode --session <id>` 存在，但拿不到 ID |
| 自定义 | `session_id_env` 指定的变量 | 直接启动命令 + `resume_args`（替换 `{session_id}`） | 两者缺一则重新启动 |

只有 Agent 执行过命令（任意一次 `agstew` 调用都会上报）后才知道 ID；从未执行过命令的 Agent 重启后会重新启动。Daemon 会从每个窗格的环境中去掉这些变量。

---

## 4. 扩展接入新 Agent 的两种方式

### 方式一：免重新编译的声明式 JSON 扩展
在 `~/.agstew/agents/<id>.json` 新建配置文件，Daemon 与 CLI 会自动加载并生成对应的窗格 `PATH` Shim：

```json
{
  "id": "myagent",
  "display_name": "My Custom Agent",
  "binary": "myagent",
  "aliases": ["ma"],
  "system_prompt_flag": "--system-prompt",
  "system_prompt_env": null,
  "prompt_flag": "--prompt",
  "submit_key": "enter",
  "extra_args": [],
  "passthrough_subcommands": ["auth", "config", "mcp"],
  "session_id_env": "MYAGENT_SESSION_ID",
  "resume_args": ["--resume", "{session_id}"]
}
```

其中只有 `id` 与 `binary` 必填；`session_id_env`（Agent 把会话 ID 告诉其执行的命令所用的环境变量）和 `resume_args`（恢复该会话的参数，`{session_id}` 会被替换）让 `agstew resume` 在重启后恢复它的会话，缺少时恢复的任务会带着任务上下文重新启动 Agent；`display_name` 是任务卡片上显示的 Agent 名称（缺省为 `id`）；`submit_key`（如 `cmd+enter`，默认 `enter`）是 `agstew send` 提交消息时使用的发送键。创建后执行 `agstew agents` 即可看到 `myagent [custom]`，并可直接使用 `agstew spawn --agent myagent ...` 或在窗格内直接敲 `myagent`。

### 方式二：Rust 编译期 `AgentAdapter` 插件扩展
1. 在 `crates/agstew-core/src/agents/` 下新增 `<vendor>.rs` 并实现 `AgentAdapter` Trait（定义 `id`、`display_name`、`binary_name`、`wakeup_strategy`、`injection_strategy`、`render_guide`、`build_direct_launch`、`prepare_shim_exec`，以及可选的 `card_label`（任务卡片上的简短名称，缺省为 `display_name`）、`aliases`、`passthrough_subcommands`、`resolve_submit_key`、`install_host_hooks` 与 `render_hook_output`）。
2. 在 `AgentRegistry::builtin_only()` 中注册 `Arc::new(<vendor>::VendorAdapter)`。
3. 协议层（`agstew-proto`）、TUI（`agstew-tui`）、CLI（`agstew-cli`）与 Shim 分发层均无需修改。
