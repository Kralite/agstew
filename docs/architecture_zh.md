# 系统架构与运行时设计 (`agstew`)

[English](./architecture.md) | 简体中文

本文档详述 `agstew` 的 C/S 守护进程架构、Crate 边界、PTY 双路输出管线与按需 Git Worktree 隔离机制。

---

## 1. C/S 解耦与守护进程模型

`agstew` 编译为单一二进制，同时承担 **Daemon (`agstew daemon run`)**、**TUI 客户端 (`agstew` / `agstew tui`)** 与 **协同 CLI (`agstew spawn/watch/wait/...`)** 三种角色：

- **常驻状态归属 Daemon**：所有子进程 PTY 句柄、`vt100::Parser` 虚拟屏幕状态机、剥离 ANSI 后的纯文本环形日志、WorkGroup 任务树、卡片顺序与下半区 Split 分屏拓扑（含列宽/窗格高度比例）、事件信箱均驻留在 Daemon（`agstew-core` + `agstew-server`）内存中。
- **无状态视图客户端**：`agstew-tui` 仅通过本地 Unix Domain Socket（默认 `~/.agstew/agstew.sock`）的 NDJSON 协议帧读写状态与终端画面。TUI 随时 Detach（`Ctrl-b q`）或关闭终端窗口，后台 Agent 与任务继续运行；重新执行 `agstew` 即可秒级恢复排布与画面。未来若开发独立桌面 GUI 客户端，同样作为对等协议客户端接入即可。

### 热重载（升级不丢会话）

`agstew reload` 让正在运行的守护进程在**同一个进程**内重新 `exec` 为你刚执行的 agstew 二进制（例如重新运行安装脚本之后的新版本）：

1. 守护进程把全部状态（工作组、任务、布局、信箱、设置、每个窗格的 `vt100` 屏幕与日志环形缓冲）序列化到 `~/.agstew/handoff-<pid>.json`，并清除自己持有的所有 PTY 主端描述符上的 `FD_CLOEXEC`。
2. 执行 `agstew daemon run --resume <文件>`。进程号不变，因此所有窗格进程仍是它的子进程（退出码仍可通过 `waitpid` 回收），所有 PTY 主端描述符都被继承下来。`daemon.lock` 的描述符同样被继承；若新二进制的 `daemon run --help` 中含有 `takes over the daemon lock and listening socket`，监听 Socket 也一并继承：在 `exec` 之前清除它们的 `FD_CLOEXEC`（`exec` 失败则恢复），并把描述符编号写入文件（`daemon_lock_fd`、`listener_fd`，以及 Socket 的设备号和 inode；均为可选字段，任一方是旧版本都能工作）。
3. 新二进制先读取交接文件，接管锁和监听 Socket（核对描述符确实是该锁文件 / 在该路径上监听的 Socket，再重新设置 `FD_CLOEXEC`），然后重建引擎、重新接管 PTY（并让全屏程序重绘一次），继续提供 Socket 服务。整个热重载期间锁从不释放，Socket 也从不拒绝连接：期间运行的命令在监听队列中等待，而不会看到失效的 Socket 并启动第二个守护进程。目标是旧版二进制时只交接锁（旧版忽略它，进程继续持有），Socket 由它重新 bind；来自旧版守护进程的交接文件两者都没有，新进程像全新启动一样获取锁并 bind。

窗格里的 Shell 和 Agent 完全无感。`agstew watch` 流与阻塞中的 `agstew wait` 会自动重连（正常结束的 watch 会发送显式的 `WatchEnded` 帧，从而能识别出连接是被中断的），TUI 会在下一次请求时自动重连。早于此功能的旧守护进程无法交接，需要先执行一次 `agstew restart`。`start` / `stop` / `restart` 是常规的生命周期三件套：`stop`（以及 `restart` = stop + start）会关闭全部会话。

### 单实例（`daemon.lock`）

每个 Socket 目录只有一个守护进程：`<socket 目录>/daemon.lock`（`0600`，从不删除：新文件是另一个 inode，第二个守护进程就能锁住它）在守护进程整个生命周期内以排他 `flock` 持有，热重载期间也不释放；进程死亡（包括 `kill -9`）时由内核释放。持有者把 `pid`、`version`、`started_at_ms`、`socket` 写入其中。

- **启动**（`daemon run`）：先获取锁，最多重试 10 秒（正在停止的守护进程可能还在保存最终快照）；Socket 已能连通或无法访问时提前放弃。锁被其他进程持有时：其 Socket 能应答就静默退出，否则报错并给出其 pid，不动任何东西。只有持锁者才会删除失效的 Socket（connect 返回 `ENOENT` / `ECONNREFUSED`；能应答的 Socket 属于旧版无锁守护进程，留给它）并 bind；bind 后立即记录 Socket 文件的设备号和 inode，然后轮转重启快照。不支持 `flock` 的文件系统（NFS、SMB）直接拒绝，错误信息建议使用本地磁盘上的 Socket。
- **退出**（`SIGTERM`、`SIGHUP`、`agstew stop` / `restart`）：最终快照 → 仅当该路径仍是本守护进程 bind 的文件（`lstat` 设备号 + inode）时删除 Socket → 释放锁 → 退出。
- **被取代的守护进程**：锁文件被替换（描述符的 `fstat` 与路径的 `stat` 不同）的守护进程不再写重启快照、设置、`--discard` 归档，也不再推送 `codex queue` 唤醒。
- **客户端**：`agstew stop` 等待锁释放（最多 30 秒），锁被持有时绝不删除 Socket；`agstew daemon status` 输出 `running`、`running but unreachable`（pid 取自锁文件，退出码 1）或 `stopped`；`agstew stop --force` 在核对之后（仍是持锁者、在加锁之前就已启动、`ps` 显示为 `agstew … --socket <socket> daemon run`）向无法连接的持锁进程发送 SIGTERM。需要守护进程的命令只在无人持锁且 Socket 缺失或被拒绝时才启动新的，并且在 `$AGSTEW_SOCKET` 就是目标 Socket 的 agstew 窗格中绝不启动（该守护进程必定在运行：那里连接失败就是错误，通常是沙箱所致）。这样启动的守护进程运行在独立会话中（`setsid`），不带调用者的 `AGSTEW_*` 窗格变量、窗格 Shim 目录、Agent 会话 ID 和 `CODEX_SANDBOX*`。不做沙箱自检，`daemon run` 也从不按环境变量拒绝：守护进程继承启动者的环境，而 `daemon run --resume` 必须在上一个镜像运行过的任何环境中都能工作。
- **设置**：只有 `~/.agstew/agstew.sock` 上的守护进程读写 `~/.agstew/settings.json`；其他 Socket 上的守护进程使用其 Socket 旁边的 `settings.json`（若是 `~/.agstew` 内的其他 Socket，则为 `settings-<socket 文件名>.json`），从默认值开始。

### 重启后恢复（reboot snapshot）

热重载保留进程；重启（或崩溃、`kill -9`）则会丢失进程。为此 Daemon 在磁盘上保存快照，之后的 Daemon 可据此重建。它不取代热重载的交接：reload 交接的是活着的 PTY，不会询问恢复。

```
~/.agstew/state/                (0700)
  current/                      运行中的 Daemon 写入
    snapshot.json               (0600) schema、版本、pid、clean_shutdown、ended_by、ID 计数器、工作组、任务
    scrollback/<task>.bin       (0600) 原始 PTY 输出（保留 ANSI），每个任务最多 2 MiB，合计 64 MiB
  pending/                      上一个 Daemon 留下的（新 Daemon 全新启动时移到这里）
  archive/<UTC 时间>-<原因>/     restored / restored-partly / declined / discarded / superseded / incomplete / unreadable
```

- **写入**：后台循环最多每 2 秒保存一次，关闭工作组或任务后立即保存；`snapshot.json` 只在内容变化时重写，scrollback 文件只在该任务有新输出时重写（原子替换，`0600`）。最后一次保存会在 `ended_by` 中记录 Daemon 的结束方式：`stop` / `restart`（`RpcRequest::StopDaemon`，同时写 `clean_shutdown: true`）或 `signal`（`SIGTERM` / `SIGHUP`：注销或关机）；崩溃或 `kill -9` 不会写入（即 `unexpected`）。这几种情况下次都会询问恢复，并标明来源；`agstew stop --discard` / `restart --discard` 则在最后一次保存后立即把 `current/` 移到 `archive/<时间>-discarded/`，下次不再询问。最近 10 秒内被信号杀死的任务按之前的状态保存，因此关机时先被杀掉的进程仍能恢复。
- **每个任务记录的内容**：`TaskInfo`（ID、标题、角色、父任务、Agent、cwd、Worktree、Pin、Agent 自己的会话 ID）、未读信箱消息、未答复的 `blocked` 问题、任务命令是哪个 Agent（或 Shim 记录的在 Shell 中启动的 Agent）、尺寸、pid，以及终端的前台进程（对 PTY master 调用 `tcgetpgrp`，再从 macOS 的 `KERN_PROCARGS2` / `proc_pidinfo` 或 Linux 的 `/proc` 读取 argv 和 cwd）。
- **Agent 会话 ID**：Claude Code 以 `--session-id <uuid>` 启动，并通过 `SessionStart` 钩子（`--settings`，每次启动都会触发，包括 `/clear`、`/compact` 以及转成后台任务时的 fork）上报 ID；Codex（`CODEX_THREAD_ID`）、`agy`（`ANTIGRAVITY_CONVERSATION_ID`）和 Claude（`CLAUDE_CODE_SESSION_ID`）会把 ID 导出给它们执行的命令，因此 Agent 发起的任何 `agstew` 调用都会顺带上报（`UpdateTask.agent_session`）；自定义 Agent 用 `session_id_env` 指定变量名。Daemon 会从窗格环境中去掉这些变量，嵌套的 Agent 不会继承父 Agent 的 ID。Codex 主任务的线程 ID 也是 Daemon 推送唤醒消息的目标（`codex queue`，见 [coordination-and-agents_zh.md](./coordination-and-agents_zh.md)）：事件总线上的订阅者在独立线程中限时运行真实的 `codex` 二进制，Daemon 不会因此阻塞。
- **启动**：全新启动（不是热重载交接的 `--resume`）的 Daemon 绝不覆盖上一个 Daemon 留下的 `current/`：无论上一个 Daemon 如何结束，都把它移到 `pending/`（从未恢复也未拒绝的旧 `pending/` 移到 `archive/<时间>-superseded/`，并写入 Daemon 日志），无法读取的归档为 `unreadable`，只有屏幕历史而没有 `snapshot.json` 的归档为 `incomplete`，更新 schema 的留给对应版本；只有不含任何工作组的快照（没有可恢复的内容）会被删除，并记入日志。随后新工作组的编号排在待恢复快照之后，因此期间新建的工作组（TUI 中按 `Esc` 后、`agstew group new`）不会占用 `agstew resume` 需要的 ID；在没有打开工作组时拒绝恢复会归还这些编号。`ListRestorable` 还返回 `ended_by` 与 `origin`（以本地时间说明何时、如何结束，例如 "You stopped it with `agstew stop` at 2026-12-11 14:03 (not a crash)."），对话框和 `agstew resume --list` 会显示；重新启动的 Agent 也会被告知是用户停止了 agstew 还是电脑重启。`ListRestorable` 描述 `pending/` 及每个任务的恢复方式；`RestoreSnapshot { group_ids, task_ids }` 重建所选工作组（任务所在组的 Main 总会一起恢复；未恢复的父任务的子任务改挂到最近的被恢复祖先），保持原 ID、卡片网格、页/列/拆分/权重和 Pin，把 ID 计数器提高到不低于快照中的值，并归档 `pending/`。ID 已被占用的工作组会跳过。`DiscardRestorable` 直接归档。
- **重建任务**（`plan_task`）：Agent 任务恢复其会话（`AgentAdapter::build_resume_launch`，照常注入指南）；没有可恢复的 ID 时，带着标题、摘要、丢失的问题和最后 20 行输出重新启动。Shell 先回放 scrollback（在 Shell 启动前送入新的 `vt100` 解析器和历史，再加一条分隔线），在原目录启动；在其中发现的 Agent 在 Shell 中恢复；白名单内的查看类程序通过 zsh 代理 `.zshrc`（`AGSTEW_RESTORE_RUN`，一次性 `precmd`）或 bash `--rcfile` 重新运行；其他命令放到 zsh 提示符上（`print -z`）或写入 bash 历史，其他 Shell 则打印出来。恢复的任务带有 `TaskInfo.restored`（方式和说明，显示在卡片上），直到它汇报或收到输入。

### 后台生命周期与日志命令
```bash
agstew start            # 按需启动守护进程并打开 TUI（--no-tui 仅启动）
agstew stop             # 停止守护进程（关闭全部会话，下次启动可恢复），等待它释放 daemon.lock
agstew stop --discard   # 同上，但不保留恢复（快照归档为 <时间>-discarded）
agstew stop --force     # 守护进程持有 daemon.lock 但 Socket 无法连接：核对后发送 SIGTERM
agstew daemon status    # running / running but unreachable（pid）/ stopped
agstew restart          # stop + start：关闭全部会话（下次询问恢复，不会自动恢复）后重新启动并打开 TUI（--no-tui 仅重启；--discard）
agstew reload           # 热重载到当前二进制，保留全部会话，并打开 TUI（--no-tui 仅重载）
agstew resume           # 重启后：恢复上一个 Daemon 留下的会话（--list、--yes、-g、--task、--discard）
agstew logs --daemon    # 查看后台守护进程日志 (~/.agstew/logs/daemon.log)
agstew logs --tui       # 查看 TUI 客户端日志 (~/.agstew/logs/tui.log)
agstew logs --crash     # 查看崩溃堆栈回溯日志 (~/.agstew/logs/crash.log)
```

---

## 2. Cargo Workspace 五层模块职责

| Crate | 分层 | 核心职责与依赖约束 |
|---|---|---|
| `agstew-proto` | 协议契约层 | 定义 `WorkGroupInfo`、`TaskInfo`、`CardGridLayout`、`SessionColumn` / `PaneSlot`、`MailboxMessage`、`ScreenSnapshot`、`AgentAdapterInfo`、`DaemonSettings` 及 `RpcRequest` / `RpcResponse`。仅依赖 `serde`，零系统 I/O。 |
| `agstew-core` | 运行时引擎层 | `engine.rs`（工作组与任务生命周期、信箱唤醒）、`agents/`（多厂商 `AgentAdapter` 插件与注册表）、`layout.rs`（单一有序卡片序列、会话列、纵向 Split、会话分页与拖拽尺寸权重）、`pty.rs`（`portable-pty` + `vt100`）、`log_ring.rs`（纯文本日志环）、`shims.rs`（窗格 `PATH` Shim 与 `ZDOTDIR` 代理）、`worktree.rs`（按需 Git Worktree）、`presets.rs`（默认 Shell 与启动命令解析）、`prefs.rs`（用户本机偏好文件 `~/.agstew/preferences.md` 及按项目的偏好，附加到每份指南）、`logging.rs`（`~/.agstew/logs/` 诊断与崩溃日志）。 |
| `agstew-server` | 传输服务层 | 本地 Unix Domain Socket 多连接服务端与异步 `UdsClient`，支持常规请求响应与 `WatchEvents` 长连接事件流。 |
| `agstew-tui` | 终端界面层 | 基于 `ratatui` + `crossterm` 的多工作组标签、双区动态布局（按宽度换行的卡片流 + 分页会话列）、鼠标拖放与落点预览、拖动边框调整大小、配色主题与终端按键直通客户端。严禁绕过协议层直接持有私有业务状态。 |
| `agstew-cli` | 统一入口层 | 基于 `clap` 的命令行入口、Daemon 自动自举、`install` 全局安装器及毫秒级 `shim` / `hook` 执行入口。 |

---

## 3. PTY 双路输出分流管线

每个任务（无论是 CLI Agent 还是普通 `zsh`/`bash` 脚本）均运行在独立的原生伪终端（`portable-pty`）中。后台读取线程消费 PTY 主端字节流时同步写入两条内存支路：

1. **VT100 屏幕网格支路（服务 UI 渲染）**
   - 喂入 `vt100::Parser`，维护精确的字符、16 色 / 256 色 / TrueColor RGB、粗体/斜体/下划线/反色属性与光标坐标。
   - 当 TUI 调整终端大小或对某列执行上下 Split 时，自动下发 `ResizePty` 同步底层 `TIOCSWINSZ`。
2. **ANSI 剥离纯文本环形日志支路（服务 Agent 轻量巡检）**
   - 字节流经过跨分片 UTF-8 安全与状态机式的 ANSI/CSI/OSC 转义剥离器（正确处理 `\r` 进度条覆写与退格符），按行存入固定容量（默认 500 行）的环形队列 `PlainTextLogRing`。
   - 供 `agstew logs <task-id> --tail N` 直接读取干干净净的纯文本，彻底避免重型屏幕快照。

---

## 4. 按需 Git Worktree 隔离

- **默认关闭**：新建或派生子任务默认直接在所属工作组的目录中启动，即 Main 任务的实时工作目录（工作组没有固定路径），零分支与磁盘额外负担。
- **显式开启**：当 TUI 新建子任务面板勾选 Git Worktree 复选框（名称默认按标题生成），或 CLI 传入 `agstew spawn --worktree <name>` 时，`worktree.rs` 自动定位任务目录所在仓库的根目录并在 `<repo>/.agstew/worktrees/<slug>` 下执行 `git worktree add -b agstew/<slug>`（同名 Worktree 已存在则直接复用，`agstew/<slug>` 分支已存在则检出该分支而非新建），将该子任务 PTY 切入隔离工作树。
- **不出现在 `git status` 里**：创建时自动把 `/.agstew/` 写入仓库本地的 `.git/info/exclude`（不会提交，也不改动受版本控制的 `.gitignore`）。
- **`.worktreeinclude`**：若仓库根目录有此文件（gitignore 语法，如 `.env`），会把主检出目录中匹配的未跟踪/被忽略文件复制进新 Worktree，让 Agent 拿到本地配置。
- **关闭时清理**：在 TUI 关闭任务时先检查其 Worktree：干净的（无改动/未跟踪文件，且自建分支以来没有新提交）连同 `agstew/<名称>` 分支自动删除；有改动的会列出改动并默认保留，勾选「同时删除」（`r` 或点击）才删除；仍被其他打开任务使用的 Worktree 一律保留。命令行 `agstew kill <task-id> --cleanup-worktree` 会删除 Worktree 及其 `agstew/` 分支。删除只限受控的 `.agstew/worktrees/` 前缀之下。
