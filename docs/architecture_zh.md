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
2. 执行 `agstew daemon run --resume <文件>`。进程号不变，因此所有窗格进程仍是它的子进程（退出码仍可通过 `waitpid` 回收），所有 PTY 主端描述符都被继承下来。
3. 新二进制从文件重建引擎、重新接管 PTY（并让全屏程序重绘一次），重新提供 Socket 服务。

窗格里的 Shell 和 Agent 完全无感。`agstew watch` 流与阻塞中的 `agstew wait` 会自动重连（正常结束的 watch 会发送显式的 `WatchEnded` 帧，从而能识别出连接是被中断的），TUI 会在下一次请求时自动重连。早于此功能的旧守护进程无法交接，需要先执行一次 `agstew restart`。`start` / `stop` / `restart` 是常规的生命周期三件套：`stop`（以及 `restart` = stop + start）会关闭全部会话。

### 后台生命周期与日志命令
```bash
agstew start            # 按需启动守护进程并打开 TUI（--no-tui 仅启动）
agstew stop             # 停止守护进程（关闭全部会话）并移除 Socket 文件
agstew restart          # stop + start：关闭全部会话后重新启动并打开 TUI（--no-tui 仅重启）
agstew reload           # 热重载到当前二进制，保留全部会话，并打开 TUI（--no-tui 仅重载）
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
