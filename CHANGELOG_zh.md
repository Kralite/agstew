# 更新日志

[English](./CHANGELOG.md) | 中文

## 0.1.14

_2027-01-02_

- **`agstew spawn --model` / `--effort`、思考力度动态探测与 `steward_picks_model` 设置**：`agstew spawn` 新增 `--model <MODEL>` 与 `--effort <EFFORT>`（在重启/恢复时持久化保留；与普通 Shell 或 `-- <cmd>` 同用而会被丢弃时直接报错拒绝）。各 Agent 的思考力度参数名与可选档位从 `<agent> --help` 动态探测并按适配器映射（`claude` / `agy`：`--model`、`--effort`；`codex`：`-m`、`-c model_reasoning_effort="<level>"` 或探测到的 `--effort`；`opencode`：`--model`；自定义 `~/.agstew/agents/<id>.json` 适配器：`model_flag` / `effort_flag`）。Daemon 与 TUI 设置弹窗新增 `steward_picks_model`（`Main: Pick Subtask Model & Effort`，默认开启），开启时在 Main 的指南中引导按子任务复杂度选用合适的 `--model` 与 `--effort`；关闭后显式传入这两个参数依然有效。
- **子任务 `blocked` 需用户决策时，引导 Main 调用原生交互式提问工具**：当子任务汇报 `status=blocked` 且需要用户（而非 Main 自行）做出选择时，Main 的协同指南现在会要求它发起 `decision` 通知（`agstew notify raise --kind decision ...`），同时调用自身的原生多选提问工具（`agy` 的 `ask_question`、`claude` 的 `AskUserQuestion`、`codex` 的 `request_user_input`、`opencode` 的 `question`；工具不可用或通用/自定义适配器时退回对话中的清晰编号选项），拿到用户回答后再通过 `agstew reply <id>` 转达并确认通知。
- **Codex 的 `auto_approve` 改用 `--dangerously-bypass-approvals-and-sandbox`**：`CodexAdapter::apply_auto_approve` 现在注入 `--dangerously-bypass-approvals-and-sandbox` 而非 `--full-auto`（后者仍保留 workspace-write 沙箱限制，会拦截 `~/.agstew/agstew.sock` 与 Git Worktree 元数据写入）；命令行已包含该参数或 `--yolo` 时不会重复插入。

## 0.1.13

_2026-12-30_

- **修复 `agy` 等使用 `CSI Z` / `CSI I` 终端程序的同行编辑错位**：内置的 `vt100` 现已在 `csi_dispatch` 中支持 `CSI Pn Z`（CBT，向后制表）与 `CSI Pn I`（CHT，向前制表），修复在 `TERM=xterm-256color` 下向左跳到制表位时被忽略、导致光标停留在行尾并破坏行中退格/编辑的问题。同时更新 `build.rs`，使发布标签上存在未提交的已跟踪修改时报告 `<next>-dev.0+g<sha>`（不再带 `.dirty` 后缀）。
- **多 TUI 连接时活跃窗口可收回 PTY 尺寸**：多个不同窗口大小的 TUI 同时连接到同一个 Daemon 时，当前活跃的 TUI 现在可以从更宽但空闲的 TUI 手中收回 PTY 尺寸，不再卡在空闲客户端的较大尺寸上。
- **新增用户级 `auto_approve` 设置，自动为新派生的 Agent 任务开启免确认模式**：在 Daemon 设置和 TUI 设置弹窗中新增 `auto_approve`（`Auto-Approve New Agent Tasks`，重启后持久化）。开启后，新派生的 Agent 任务会自动附带对应适配器的免确认参数或环境变量（`agy` / `claude`：`--dangerously-skip-permissions`，`codex`：`--full-auto`，`opencode`：`OPENCODE_CONFIG_CONTENT={"permission":"allow"}`，自定义适配器：`auto_approve_args`）。

## 0.1.12

_2026-12-21_

- **`agstew spawn --prompt` 省略 `--agent` 时运行父任务的 Agent，而不是空 Shell**：只给 `--prompt`（不给 `--agent`、不给 `-- <cmd>`）派生的子任务，以前会启动普通 Shell 并静默丢弃 prompt、以 0 退出。现在它运行父任务正在运行的 Agent（`--parent`，否则 `$AGSTEW_TASK_ID`，否则该组的 steward），Main 不写 Agent 名也能派给同类 Agent；显式 `--agent` 仍然优先。`-- <cmd>`、不带任何参数（交互式 Shell）以及不带 prompt 的 `--agent shell` 行为不变。
- **Shell 会丢弃的 prompt 直接报错**：非空 `--prompt` 与 `--agent shell|sh|bash|zsh` 同用、与 `-- <cmd>` 同用，或不给 `--agent` 而父任务是普通 Shell 时，现在会报错，说明 `--prompt` 需要 Agent 适配器（`--agent <id>`，列出已注册的 Agent），或去掉 `--prompt` 以启动 Shell / 执行命令。daemon 在分配任务编号之前检查，被拒绝的派生不留下任务、也不占用编号。空的或纯空白的 `--prompt` 视为没有 prompt。
- **`spawned` 输出写明实际运行的 Agent**：`spawned task=<id> group=<id> title="..." worktree=<name|-> agent=<id|shell> cwd=<dir>`（其前的字段和行尾的 `cwd` 不变；`--json` 本来就有 `agent_id`）。steward 指南、`agstew spawn --help` 和文档都写明了这条规则。

## 0.1.11

_2026-12-17_

- **在手机上（Termius 等触屏 SSH 客户端）轻点 WorkGroup 标签能可靠切换工作组**：以前标签只响应恰好按在一行高标签栏中它自己单元格上的按下，触屏把轻点报告在下一行（Tasks 框的边框）、两个标签之间的空格、只有松开没有按下，或右键菜单开着时，轻点都没有反应。现在这些情况都会显示被点的工作组；轻点标签后 0.5 秒内的 `Tab` 键会被忽略，因为 Termius 把双击发成 `Tab`（否则会再切到下一个工作组）。文字选择、卡片拖动和其他点击不变；已在 pty 上用 SGR 和旧式 X10 鼠标报告测试。
- **经 SSH 使用 WezTerm 时图片正常显示，不再是一片方框**：SSH 不转发 `TERM_PROGRAM`，WezTerm 因此被分配了 kitty 协议，而它不绘制 kitty 的 Unicode 占位符。现在 TUI 也向终端查询 `XTVERSION` 名称，对已知支持 iTerm2 协议的终端（WezTerm、iTerm2、mintty 等）选用 iTerm2；优先级在 `AGSTEW_IMAGE_PROTOCOL` 和环境变量规则之后、kitty / sixel 应答之前；TUI 日志记录是哪条规则选定了协议。`agstew show` 和内联图片使用同一选择。
- **图片不再让 TUI 卡顿（尤其是经 SSH）**：屏幕上有 iTerm2 或 sixel 图片时（WezTerm、iTerm2，经 SSH 也一样），TUI 每秒约 55 帧，每帧都会重发图片之后的所有单元格，第二张图片则整张重发；图片移动时每帧发送两次，并伴随两次整屏重画。在 pty 上用两张小图实测：屏幕不变时每秒 234 KB、每秒发送 40 次图片。现在图片在 ratatui 单元格缓冲区之外单独写出，位置不变时只发送一次；TUI 只在内容变化时绘制新帧，屏幕静止时不写任何字节；移动中的图片保持空白，静止 120 ms 后发送一次，它离开的矩形被擦除并重画，而不是整屏重画。同样的测量：静止时 0 字节；图片旁一个计数器跳动一秒约 500 字节；滚动一秒共发送 2 次图片（原为 70 次，外加 16 次清屏）。图片画质不变。`agstew show` 覆盖层使用同一路径，关闭它也不再清屏。
- **点击图片即可放大查看，并可缩放、平移**：点击插件画在窗格中的图片（按下后不拖动就松开；拖动仍然是选择文字），会在 `agstew show` 使用的图片覆盖层中打开它。在覆盖层中：鼠标滚轮或触控板双指滚动（终端不会上报捏合手势）以及 `+` / `-` 以指针为中心缩放，最大 1600%；拖动或方向键平移；`0` 恢复完整显示；三个按钮（或 `b`）把图片放在透明 / 白色 / 黑色底色上，默认取标记的 `bg=`。`Esc`、`q`、`[✕]` 按钮或点击外部关闭。放大后的图片从原始分辨率的文件中按覆盖层的真实像素尺寸裁出；SVG（以及任何经插件转换的格式）由插件按放大后的尺寸重新渲染，缩放每翻一倍渲染一次，长边最多 4096 像素、总共最多 16 Mpx。渲染不在 UI 线程上进行，一连串滚轮或一次拖动只在停止 120 ms 后渲染一次，因此经 SSH 时每个手势只发送一张图片。支持 iTerm2、kitty、sixel 和半块字符。`agstew show` 也改在工作线程上渲染，TUI 不再等待慢的 `transform`。
- **在 WezTerm 中（经 SSH 也一样）图片随文字平滑滚动**：窗格文字在 iTerm2 或 sixel 图片下方移动时（Agent 持续输出、滚轮滚动回滚历史，向上或向下），TUI 让终端自己滚动该窗格的矩形区域（滚动边距：`DECSTBM`、`DECLRMM` 模式下的 `DECSLRM`，再 `SU` / `SD`），图片以原画质随文字移动，不再变空白，也不再重发。只滚动真正移动的行（Agent 界面底部固定的输入框保持不动），之后只写出内容不同的文字单元格。被滚出窗格一部分的图片仍然可见，在窗格边缘被截断；滚回来后整张发送一次。在 pty 上实测，图片下方输出 20 行：3.3 KB，不发送图片（之前 6.5 KB、发送一次；真实图片每次 230-390 KB）；滚轮一格：1.6 KB，不发送（之前 5.4 KB、发送一次）。其他情况（窗格上有弹窗、菜单、覆盖层或文字选择，窗口尺寸变化，不是单纯平移的变化）照旧绘制：图片移动期间隐藏，静止后发送一次。WezTerm（依据 `TERM_PROGRAM`，经 SSH 时依据其 `XTVERSION` 名字）默认开启，其他终端在验证之前默认关闭；TUI 环境中的 `AGSTEW_IMAGE_SCROLL=1|0` 可强制开启或关闭，TUI 日志会记录是否开启及原因。每次使用后、TUI 退出或挂起时都会立即复位滚动边距。
- **自己用滚轮滚动后，图片更快回来**：终端无法滚动图片时（其他终端，或回退情况），被窗格上的滚轮滚动移动的图片，现在停止移动 55 ms 后发送，而不是 120 ms（TUI 知道手势何时结束）；持续输出仍为 120 ms，因为一次没有变化的刷新并不代表输出已经停止。在 pty 上从滚轮事件到图片发出实测：约 130 ms，之前约 200 ms。
- **iTerm2 图片传输量减少 13-72%，像素完全相同**：agstew 现在自己生成 iTerm2 数据，而不再使用 `ratatui-image` 那种快速压缩、并用透明像素补齐到整格的 RGBA PNG：图片按自身像素尺寸发送（显示效果与之前完全相同），所有像素都不透明时用 RGB，只有图片确实不超过 256 种颜色时才用索引色 PNG（从不缩减调色板），在工作线程上使用最高 zlib 压缩（release 版本每张图约 30-60 ms）。每份数据解码后都与源像素完全一致（有测试）。在 `docs/images/overview.svg` 的 969x578 像素栅格（RGBA）上实测：262 KB → 208 KB（-21%）；一张不透明的 1200x1200 栅格：454 KB → 291 KB（-36%）；一张 232 色的图片：251 KB → 69 KB（-72%）。每通道 16 位的图片沿用原来的编码。经 SSH 使用时，`ssh -C`（或在 `~/.ssh/config` 中为该主机设置 `Compression yes`）还能再省下约四分之一的 base64 文本：在这一张图片上实测 208 KB → 156 KB。
- **图片滚出再滚回后不再停留为残片或错位（WezTerm）**：输出把图片从窗格顶部推出一部分、再用滚轮滚回后，图片可能只剩下部若干行的残片，停在图片区域顶部，其余为空白，并且再也不会整张重发（在 Claude Code 回复中一张 20 行的图片上出现）。残片下方全是占位行，上下错一行看起来也完全一样：文字已经移动的一帧被当成了静止（终端没有滚动，残片留在原处），此后它的位置就错了漏掉的行数；图片下方块中每多一行占位行，就多一次这样的帧。现在，终端中没有标记定位的图片只有在窗格文字能证明它位于文字所示位置时才保留（它周围直到第一行非占位行的各行，与上次完整绘制时相同，并且被截掉的行没有重新进入视野）；否则立即擦除，在图片再次完整时整张发送。移动只依据内容唯一的行判断，占位行或空行也不会再被误认为移动。标记上方的标签行离开窗格时（此时图片向下错一行布局），图片静止后按完整重画的位置绘制。有针对这一操作序列的回归测试，以及随机的滚轮和输出序列测试（连续快速、双向、回滚超过一屏、两张图片、底部固定输入框），逐一与文字和完整重画对照。
- **Claude Code 固定提示行下的图片，小幅滚动后不再消失（WezTerm）**：在 Claude Code 的全屏模式下（它在固定的提示行下自己滚动对话记录），一张完整显示的图片在一次滑动把它的顶部几行移到提示行下之后就永久消失了，静止时也一样。Agent 的一次重画分两次读取到达 TUI（经 SSH，或一次重画超过一次读取的大小）。两次读取之间那一帧，上面的行已经移动、下面的行还没有，于是图片下方那一行在屏幕上出现了两次：没有找到移动，图片被擦除；它的标记藏在提示行下，再也没有东西能把它画出来。现在 TUI 还会采用图片自己记录的文字所显示的移动；证明需要一行在屏幕上只出现一次的文字；图片周围的文字保持不变 150 ms 后才记录（否则重画中途读到的一帧会让它证明错误的行）；文字仍在变化时，未被证明的图片保持原样最多 150 ms。终端保留的那部分图片留在它应在的行上。朝被截断的一侧滚回时，终端已丢弃的行重新进入视野，图片在完整可见之前保持空白，与完整重画的结果相同。用一个重画分两次到达的模拟全屏 Agent 测试：一个回归测试（两种滚动顺序，合并的和拖尾的滚轮事件；修复前失败），以及随机会话，对照文字、完整重画和终端仍保留的内容检查。
- **回滚超过一屏不再弄坏 Daemon**：在窗格中用滚轮或 `PgUp` 回滚超过一屏后，回滚偏移会大于窗格高度，而 Daemon 内的终端模拟器 vt100 0.15 处理不了：debug 版本直接 panic，此后对该窗格的所有请求都失败；release 版本显示错误的行。agstew 现在附带一份只修了这一处的 vt100 0.15.2（与 vt100 0.16 的修复相同；0.16 本身暂时无法与 ratatui 0.29 一起使用，见 `vendor/vt100/PATCHED.md`），因此可以回滚浏览全部历史（每个窗格最多 5000 行）；到达最早一行后视图停在最早的一屏。窗格处于回滚状态时重新执行 Daemon（`agstew reload`、`agstew update`），现在保存的是该窗格的实时屏幕，而不是你正在看的那些行。

## 0.1.10

_2026-12-16_

`agstew` 本身没有变化：二进制的行为与 0.1.9 完全相同。本次发布用于实际检验修复后的发布流程。

- **发布始终包含 `dist-manifest.json`**：发布流程现在把刚写出的清单（以及因 Artifact 列表滞后而漏下载的任何资产）直接放进发布中。0.1.9 发布时缺少 `dist-manifest.json`，原因是 GitHub 的 Artifact 列表还没跟上几秒前的上传。
- **每次发布后都要检查**：`scripts/release-macos.sh verify vX.Y.Z`（13 个资产、校验和一致、归档内容、二进制版本、安装脚本、从上一版本执行 `agstew update`）现在是两条发布路径上的必需步骤。
- **修复一个不稳定的端到端测试**：重启 shell 测试现在先等待屏幕历史保存完毕再模拟崩溃，并使用该测试进程专属的 sleep 时长。仅涉及测试。
- **本机 macOS 发布路径可用 macOS 自带的 Python 运行**：`scripts/release-notes.py` 在 `/usr/bin/python3` 3.9 上失败（一个需要 3.10 的类型注解），导致 `scripts/release-macos.sh stage` 在创建草稿前中止；`scripts/test-scripts.sh` 现在用手头所有的 `python3` 运行它。另外修复了一个 `agstew update` 测试：其他测试复用它的端口时可能失败。仅涉及维护脚本和测试。

## 0.1.9

_2026-12-16_

- **通过插件在 Agent 回复中显示图片**：agstew 现在从 `~/.agstew/plugins/<name>/` 加载可选插件（一个 `plugin.toml` 清单，插件 API 1，加上按需运行的辅助程序；从不常驻）。清单只声明固定的挂载点：`[[screen.match]]`（对窗格可见文字做正则匹配；动作 `image` 在命中处下方的占位行中绘制图片，可选的 `transform` 辅助程序负责把文件转换为 PNG）、`[[guide]]`（按角色和 Agent 追加到 Agent 指南中的文字）和 `[[command]]`（`agstew <name> ...`）。用 `agstew plugin list|install <dir>|enable|disable|remove` 管理插件；安装后默认禁用，`enable` 会列出它将运行的每个辅助程序（插件以你的身份运行，没有沙箱），每次变更后运行中的 Daemon 会重新扫描。第一个插件 [`plugins/inline-image`](./plugins/inline-image) 让 Agent 在回复中写出 `⟪agstew:img /绝对路径 rows=N [bg=...]⟫` 并跟上占位行：已连接的 TUI 隐藏标记并在该处绘制图片（iTerm2 / kitty / sixel，无法识别时退回半块字符），按终端真实的单元格像素尺寸渲染，随文字滚动；其辅助程序负责渲染 SVG（使用系统字体，含中日韩文字）、GIF 和 WebP。它不包含在发布包中：用 `plugins/inline-image/package.sh` 构建，再执行 `agstew plugin install target/plugins/inline-image --enable` 安装。详见 [docs/plugins_zh.md](./docs/plugins_zh.md)。
- **`agstew show <file>`**：在每个已连接的 TUI 中打开居中的图片预览浮层（Esc 或 q 关闭）。PNG 与 JPEG 由 agstew 自行解码；其他格式需要启用带 `transform` 的插件（inline-image：SVG、GIF、WebP）。它从不启动 Daemon。TUI 环境中的 `AGSTEW_IMAGE_PROTOCOL` 与 `AGSTEW_IMAGE_CELL_PX` 可强制指定图形协议与单元格尺寸。
- **`agstew update` 不再把失败的 curl 当成响应**：部分 curl 版本（macOS 27 自带的 `/usr/bin/curl` 8.14）带 `--retry` 时连接失败仍以 0 退出，只在 stderr 留下 `curl: (7) ...`，HTTP 状态码为 `000`；`agstew update` 曾把它当作成功的空响应，报出 `could not parse` 或 `HTTP 200`。现在 stderr 中的 `curl: (N)` 错误、或 HTTP(S) 请求状态码为 `000`（缺失或无法解析）一律视为网络错误（`network error: curl: (7) ...`，并附代理提示）；下载只有在 curl 未报错且输出非空时才算成功。
- **热重载保留最后时刻的屏幕历史**：`agstew reload`（以及会触发热重载的 `agstew update`）用重启快照中的 scrollback 文件为每个会话恢复已保存的屏幕历史，而 Daemon 每 2 秒才写一次这些文件。上次保存之后打印的输出因此从历史中永久丢失（之后的重启恢复重放屏幕时也看不到它）。现在 Daemon 会在热重载前先保存一次快照。

## 0.1.8

_2026-12-15_

- **`agy` 能在其终端沙箱下连上 Daemon**：agy 的沙箱（默认的 `auto` 模式下开启）拒绝一切对 agstew socket 的连接，agy 的 Main 或子任务因此无法汇报、等待或读取信箱。现在 agy 指南的第一条就要求它把每条 `agstew` 命令放到沙箱外运行（`run_command` 加 `BypassSandbox: true`），agy 会逐条请你确认。若不想每次确认，执行一次 `agstew install`：它在 `~/.gemini/antigravity-cli/settings.json` 的 `permissions.allow` 中加入一条允许规则 `"command(agstew)"`，文件其余内容保持不变，其他命令仍在沙箱中（加 `--skip-agy-hook` 则不改动该文件）。首次启动绝不修改 agy 的权限设置；`agstew --help` 与 `agstew install --help` 中写明了如何添加该规则。详见 [docs/coordination-and-agents_zh.md](./docs/coordination-and-agents_zh.md)。
- **Enter 被改绑时，发给 `agy` 的消息也会被提交**：`agstew send`（以及对停在输入提示处的子任务的 `reply`）此前按 agy 并不使用的动作名查找发送键，结果总是回退到 Enter。当 `~/.gemini/antigravity-cli/keybindings.json` 把 `cli.enter` 改到别的键（例如 `alt+enter` / `ctrl+s`，Enter 只换行）时，文字会留在 agy 的输入框里。现在 agstew 读取 `cli.enter`（vim 模式下读取 `vim.insert.submit`）。
- **每个 socket 目录只有一个 Daemon，沙箱里也一样**：Daemon 在整个生命周期内持有 `<socket 目录>/daemon.lock`（排他 `flock`，从不删除；记录 pid、版本、启动时间和 socket），只有持锁者才能删除失效的 socket、bind 或写入状态。此前曾两次出现：在 Agent 沙箱（`agy`、Codex）内运行的 agstew 调用（沙箱中 `connect` 失败，而 `unlink` 和 `bind` 成功）删掉了正在使用的 socket 并另起第二个 Daemon，所有会话随之失联。现在：
  - `agstew daemon run` 最多等待锁 10 秒（正在停止的 Daemon），持锁者的 socket 能应答时静默退出，否则报错：`cannot reach the agstew daemon socket at <path>: <error>. An agstew daemon (pid N, …) holds <dir>/daemon.lock, so it is running: the socket was left alone and no new daemon was started. …`。不支持 `flock` 的文件系统直接拒绝（请使用本地磁盘上的 socket）。
  - 在 agstew 窗格内（设置了 `$AGSTEW_TASK_ID` 且 `$AGSTEW_SOCKET` 指向目标 socket），连不上 Daemon 的命令直接报错（`This command runs in agstew pane <id>, whose daemon serves this socket and must still be running …`），绝不启动新的 Daemon；其他 socket 和窗格外的使用不变。agstew 自动启动的 Daemon 运行在独立会话中（`setsid`），不带调用者的窗格变量、Agent 会话 ID 和 `CODEX_SANDBOX*`。
  - 所有 Agent 指南末尾新增：遇到 `cannot reach the agstew daemon socket` 时不要运行 `agstew start` / `restart` / `stop` / `daemon run`，也不要删除 socket 或 `daemon.lock`；告诉用户。
  - `agstew reload` 在 `exec` 时交接锁，并（对支持的构建）交接监听 socket：热重载期间 socket 一直接受连接，期间运行的命令不会再另起第二个 Daemon 并带走全部会话。从旧版本热重载上来或热重载到旧版本仍然可行。
  - `agstew stop` / `restart` 会等待（最多 30 秒）Daemon 保存最终快照并释放锁，`restart` 不再与停止较慢的 Daemon 竞争；锁被持有时绝不删除 socket，Daemon 也只删除自己 bind 的 socket 文件。锁文件被替换的 Daemon 不再写快照、设置，也不再推送 `codex queue` 唤醒。
  - `agstew daemon status` 输出 `running`、`running but unreachable socket=<path> pid=N`（退出码 1）或 `stopped`。新增 `agstew stop --force`：Daemon 持有锁但无法连接时，先核对锁文件中的 pid（仍是持锁者、在加锁之前已启动、为 `agstew … --socket <socket> daemon run`），再发送 `SIGTERM` 并等待锁释放。
  - 只有 `~/.agstew/agstew.sock` 上的 Daemon 读写 `~/.agstew/settings.json`；其他 socket 上的 Daemon 使用其 socket 旁边的 `settings.json`。
- **无权访问的 socket 绝不会被删除或替换**：此前只要连接 Daemon socket 失败，就一律当作“没有 Daemon”，于是在沙箱内运行的 `agstew`（Agent 的命令沙箱拦截了 socket）会删掉正在运行的 Daemon 的 socket 文件，并在沙箱内另起第二个 Daemon，TUI 和其他命令从此连不上原先那个 Daemon 的会话。现在只有 socket 不存在或无人监听（`ECONNREFUSED`）才算遗留文件并被替换；其他错误（`EPERM` / `EACCES` 等）下命令直接报错 `cannot reach the agstew daemon socket at <path>: ... The socket was left alone and no new daemon was started`，并指出可能是沙箱所致；`agstew stop`、`agstew daemon status`、`agstew daemon start`、`agstew daemon run` 同样如此。
- **Codex 主任务会被子任务事件唤醒**：codex-cli 0.177 或更新版本下，汇报、退出、空闲、批复事件进入 Codex 主任务的信箱时，Daemon 用 `codex queue --thread <id> --message <text>` 向其会话推送一行 `[agstew event] ...` 消息，Main 派出子任务后正常结束回合，不必再阻塞在 `agstew wait --any`。Main 读取信箱之前只推送一次；调用的是真实的 `codex` 二进制，不带 `-c` 覆盖参数。agstew 会先检查 `codex queue --help`：codex 版本较旧，或 Daemon 环境中设置了 `AGSTEW_CODEX_QUEUE_WAKE=0` 时，指南与行为保持原样（`agstew wait --any`）。Codex 子任务不变。Codex 默认沙箱会拦截 agstew socket，[docs/coordination-and-agents_zh.md](./docs/coordination-and-agents_zh.md) 给出了让 `agstew` 命令在沙箱外运行的一行 Codex 规则。

## 0.1.7

_2026-12-11_

- **TUI 无论怎样结束都会恢复终端**：此前 `SIGHUP`（终端关闭、ssh 会话挂断）、`SIGTERM`、`SIGINT`、`SIGQUIT` 会在鼠标上报仍开启时直接杀掉 TUI，之后在 shell 提示符下移动鼠标会打印 `35;22;2M35;23;3M…`。现在 TUI 会先关闭它开启的所有模式（鼠标上报、alternate screen、键盘增强、隐藏的光标、raw mode），再按该信号退出；若 TUI 正卡在等待 Daemon，由看门狗线程完成。`SIGTSTP` 会在暂停前恢复终端，`SIGCONT` 后重新开启。`SIGKILL` 和 ssh 连接断开无法处理，手动恢复方法（`reset`）见 [docs/tui-and-layout_zh.md](./docs/tui-and-layout_zh.md#终端模式与恢复)。

## 0.1.6

_2026-12-11_

- **本地构建标明自己的身份**：不是恰好在 release tag 上的构建，会报告 SemVer 预发布 + 构建元数据形式的版本，例如 `agstew 0.1.6-dev.12+g32d6278`（`v0.1.5` 之后 12 个提交，有未提交修改时加 `.dirty`），显示在 `agstew --version` 和 TUI 顶栏。正式发版构建仍是纯 `0.1.x`。`agstew update` 改为按 SemVer 比较版本：当前为 `0.1.6-dev.N` 时，`0.1.6` 正式版会提示可升级，`0.1.5` 不会被当成升级；提示中会说明当前运行的是本地开发构建。
- **子任务把长等待放后台**：所有子任务指南现在都写明，CI、发版流水线、需要几分钟的构建或测试套件不能阻塞子任务。子任务要覆盖成功和失败两种结局，期间继续干活或先汇报，先汇报时说明还在等什么。每份指南写的是该 Agent 自己的机制：Claude Code 用 `run_in_background` / `Monitor`；`agy` 用 Background Task；Codex、OpenCode 等把命令作为 agstew 子任务运行，其 `exited` 事件（带退出码）进入 `agstew inbox`。Main 的指南说明无需在 `--prompt` 中重复这一条。
- **Main 先派子任务，并且每轮都被提醒**：派子任务规则现在是每份 steward 指南的第一条指令，并给出可数的触发条件。Main 在动手前、以及每当发现工作比看起来更大时都要决定是否派出；预计超过约 3 次工具调用、要逐个处理一个列表（文件、文档、链接、PR、主机）、有互不依赖的部分、要忙超过几分钟、或会改动系统（安装、卸载、升级）时默认派出，代码与非代码工作一样；自己只用 1–2 次调用侦察，然后带着已找到的信息派出。使用 Claude Code 和 OpenCode 时，Main（不含子任务）发给它的每条消息还会附带一行提醒：Claude 通过会话级 `UserPromptSubmit` 钩子，OpenCode 通过只在 Main 的 `OPENCODE_CONFIG_CONTENT` 中传入的 agstew 插件（都执行 `agstew hook user-prompt-submit`；不改动两者的配置）。`agy` 与 Codex 没有可按次启动使用的每轮钩子；在 Settings → *Main: Delegation Reminder Per Turn* 或 `~/.agstew/settings.json` 中写 `"delegation_reminder": false` 可关闭。
- **重启后恢复**：Daemon 把状态快照保存在 `~/.agstew/state/current/`（最多每 2 秒写一次，关闭任务或工作组后立即写；文件 `0600`、目录 `0700`），包括工作组、任务、卡片、页 / 列 / 拆分 / 尺寸、Pin、未读信箱、通知、各 Agent 自己的会话 ID、各 Shell 的前台程序和目录，以及每个会话最多 2 MiB（合计 64 MiB）的原始屏幕历史。无论 Daemon 如何结束（电脑重启、崩溃或被杀，或 `agstew stop` / `restart`），下一次 `agstew` 在创建工作组之前都会先询问，并说明何时、如何结束（"You stopped it with `agstew stop` at 14:03 (not a crash)" 与意外退出相区分）：每个工作组和任务带复选框并写明恢复时做什么（`Space`、`a`，`Enter` 恢复，`d` 不恢复，`Esc` 稍后）。命令行用 `agstew resume [--list] [--json] [--yes] [-g <组>] [--task <id>]` 和 `agstew resume --discard`；`agstew start --no-tui` 只给出提示。不恢复、被替换或已恢复的快照移到 `~/.agstew/state/archive/`，不会删除。
  - 恢复的任务保持原 ID、标题、父任务、卡片、布局和 Pin，被使用前显示 `↻ RESTORED`，ID 计数器接着旧 ID 继续。仍存在的 Worktree 重新挂上；已不存在的会注明，任务改在工作组目录中启动。
  - Agent 恢复到各自原来的会话，并照常注入指南：Claude Code `--resume <id>`（新任务现在以 `--session-id` 启动，SessionStart 钩子在 `/clear`、`/compact` 之后也会记录 ID），Codex `codex resume <id>`，`agy --conversation <id>`。OpenCode 以及从未拿到会话 ID 的 Agent 带着任务标题、摘要和最后输出重新启动。自定义 Agent 可在 JSON 中声明 `session_id_env` 和 `resume_args`。`agstew agents` 显示每个 Agent 的恢复方式。
  - Shell 回放屏幕历史（仅显示，之后一条分隔线），在原目录启动，并重新打开 `vim`、`nvim`、`less`、`man`、`htop`、`top`、`btop`、`tail -f`、`ssh <主机>`、不带参数的 REPL，或 `~/.agstew/settings.json` 中 `restore_programs` 列出的程序；其他命令（构建、`rm`、部署）放到 zsh 提示符上或写入 bash 历史并打印——绝不执行。在 Shell 中启动的 Agent 在该 Shell 中恢复。
  - 随旧进程丢失的内容会在卡片和通知中心说明：未答复的 `blocked` 问题、正在运行的 `wait` / `watch`。
  - `agstew stop` / `restart` 会关闭全部会话，但仍可恢复（你自己关闭的工作组和任务不会出现）；`agstew restart` 也不会自动恢复。`agstew stop --discard` / `restart --discard` 不保留恢复：快照归档为 `<时间>-discarded`。新 Daemon 绝不覆盖上一份快照：仍待恢复的旧快照归档为 `superseded`（写入日志），没有快照只有历史的归档为 `incomplete`；新工作组的编号排在快照之后，因此在对话框按 `Esc` 后 `agstew resume` 仍可用。`reload` / `update` 照旧保留运行中的会话。`SIGTERM` / `SIGHUP` 会在 Daemon 退出前保存快照。屏幕历史可能包含敏感信息：设置 → *Save Screen History*（或 `"save_screen_history": false`）可关闭并删除已保存的内容。

## 0.1.5

_2026-12-11_

- **Main 默认派子任务**：steward 指南（所有 Agent）现在要求 Main 开工前先评估：任务包含两块以上互不依赖的工作，或预计自己要连续工作超过几分钟时，默认先派子任务并行，自己只做拆分、汇总和判断，并在派出后立即告诉你派了什么；只有几步就能完成、或后一步严格依赖前一步结果时才自己做。
- **通知可以关闭**：Settings → *Notifications*、通知中心内按 `o`（按键提示和 `🔔 On` / `🔕 Off` 开关会显示当前状态），或 `agstew notify off` / `on` / `status`。一个开关对所有工作组生效。关闭期间不产生任何通知（done 汇报、失败退出、未答复的 `blocked` 问题），`agstew notify raise` 会失败并提示 "not raised: the user turned notifications off"（Main 的指南要求它此时改在对话里询问），TUI 不显示标记，只保留一个弱化的 `🔕`，单击仍可打开通知中心。已有的未处理通知保留、隐藏，重新打开后再次显示；关闭期间发生的事不会补发。关闭时 `agstew notify list` 第一行为 `notifications: off`。
- **设置在重启 Daemon 后保留**：Daemon 设置（主题、静默阈值、Pin 默认值、通知开关）保存在 `~/.agstew/settings.json`，因此重启 Daemon 和升级后都保留，不再只在 `agstew reload` 时保留。
- **发布脚本出错即失败**：`scripts/release-macos.sh` 和 `scripts/ci-local.sh` 任何一步失败都以非 0 退出（此前 `stage` 中止后在 macOS 自带的 bash 3.2 下仍 exit 0），GitHub API 调用断连时会重试，`stage` 拒绝不是纯版本号的 dist release 标题。`scripts/test-scripts.sh`（shellcheck、bash 3.2、模拟的 `gh`）在 CI 和 `ci-local.sh` 中检查它们。

## 0.1.4

_2026-12-10_

- **通知中心**取代了未读更新红点。通知是 Daemon 中明确记录的条目，只为需要你处理的事情产生：子任务的 `done` 汇报送达 Main，或任务在汇报 done 之前以非 0 退出码退出时，产生 *info*；向 Main 提出的 `blocked` 问题 10 分钟仍未答复，或 Main 用 `agstew notify raise --kind decision` 请你决定时，产生 *decision*。终端输出、空闲 / 运行切换、进度汇报、正常退出、重绘和 `agstew reload` 都不再产生标记。
  - 工作组标签页上 `●` 表示有未处理的 info，`!N` 表示有 N 条未处理的 decision（单纯处于 blocked 的任务不再显示 `!N`），卡片上显示同样的标记，`⎋` 左侧的 `🔔 N` 统计所有工作组。切换到某个组不再清除任何标记。
  - 通知中心（`m`、`F3` 或单击 `🔔`）按工作组列出未处理通知，decision 在前，并显示选中通知的全文。`Enter` 跳到任务，`Space` 标为已处理，`a` 将所有 info 标为已处理，`Tab` 切到 Handled 页查看处理人与理由，`u` 重新打开；也支持鼠标单击和滚轮。info 选中即算处理；decision 只有你明确处理才算。
  - 答复问题（`reply` / `send`）、关闭任务或关闭工作组时会自动处理相关通知，记录理由并可撤销。
  - 新增 `agstew notify list | raise | ack (resolve) | reopen`（支持 `--json`）；注入给 Main 的指南说明了何时发起 decision，以及如何附理由 `ack`。
  - 通知在 `agstew reload` 后保留。0.1.3 的未读状态不会迁移过来（列表从空开始）；热重载回 0.1.3 会保留全部会话，但丢失通知。
- **空闲兜底事件需要 10 秒输出**：子任务未汇报就安静下来时的 `event=status status=idle` 唤醒，现在要求一段运行期内至少持续输出 10 秒，单个字节、一小段输出或周期性刷新不再唤醒 Main。
- **`agstew reload` 后恢复的任务不再显得忙碌**：热重载时发给每个恢复终端的重绘信号不再算作输出，因此一次热重载不再标记所有工作组，也不再为每个存活任务向 Main 发送“安静下来但未汇报”的事件。
- `＋ New Task` 卡片的内容垂直居中，终端较矮时同样如此。
- **本地偏好（`agstew prefs`）**：保存在本机 `~/.agstew/` 下的自由格式 Markdown 偏好，分全局（`preferences.md`）与按项目（Git 仓库根目录；Worktree 归属其主仓库；从不写进仓库）两层。agstew 启动的每个任务（Main 与子任务，任何 Agent）都会在指南中收到适用的偏好，标明为用户偏好：优先于仓库的默认做法，但不授予任何权限；每个文件最多 8 KiB，超出部分截断并提示。`agstew prefs show | path | edit | set | append | clear | list` 无需 Daemon 即可管理；Main 的指南要求它用 `agstew prefs append` 记下用户的长期偏好。热重载、升级和回滚都不影响这些文件。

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
