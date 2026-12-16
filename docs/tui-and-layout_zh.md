# TUI 双区动态布局、拖拽与快捷键规范

[English](./tui-and-layout.md) | 简体中文

本文档描述 `agstew-tui` 的视图分区、按宽度自动换行的卡片流、下半区上下 Split 分屏与拖拽调整大小规则及键鼠操作定义。

---

## 1. 界面三层结构

1. **顶部栏（WorkGroup Tabs）**：工作组**没有固定目录**——它跟随 Main 终端的实时工作目录（在 Main 里 `cd` 后，新建子任务、Worktree 与状态栏目录都随之变化；卡片显示每个任务的实时目录）。新建工作组只需填名称，Main 在当前工作组 Main 所在目录启动。左上角品牌标签显示当前 TUI 二进制的版本号（如 `agstew v0.1.4`）；宽度不足以同时放下版本号和全部工作组标签页时退化为只显示 `agstew`。展示每个工作组标签页（组名及其通知标记 `●` 或 `!N`，见下文）及 `[+]` 新建按钮；**右上角依次是通知铃铛 `🔔 N` 和纯图标 Detach 按钮 `⎋`**（实心底色，单击等同 `Ctrl-b q`，退出 TUI 而后台会话保持运行）。
   - **底部状态栏右下角**提供两个实心底色按钮：**`? Shortcuts`**（快捷键 `?` / `F1`）与 **`⚙ Settings`**（快捷键 `S` / `F2`，支持切换**配色主题**——`Slate`（长春花蓝 · 琥珀橙，石板灰底，默认）、`Ocean`（蓝 · 珊瑚橙）、`Violet`（紫 · 薄荷绿）、`Dusk`（蓝 · 兰花紫）、`Classic`（青 · 品红）、`Mono`，每套都是主色搭配一个对比色，改变 agstew 自身的边框、标题、按钮与浮层颜色——以及活动状态 `RUN -> IDLE` 静默阈值（`0.8s` / 默认 `1.8s` / `3s` / `5s`）、窗格内 TUI 应用的滚轮策略、选中自动复制开关、**Pin New Tasks by Default**、**Notifications**（通知开 / 关，见下文）、**Save Screen History**（默认开启：为重启后恢复保存每个会话的屏幕历史；关闭会删除已保存的内容）、**Main: Delegation Reminder Per Turn**（默认开启：发给 Main 的每条消息附带一行派子任务提醒，见[协同文档](./coordination-and-agents_zh.md)），以及「清除当前选区」（Clear Active Text Selection）操作；`↑`/`↓` 选择行，`←`/`→` 或 `Enter` 修改。主题、静默阈值、Pin 默认值、通知开关与派子任务提醒保存在 Daemon 中、所有 TUI 客户端共享，并写入 `~/.agstew/settings.json`，`agstew reload`、重启 Daemon 和升级后都保持；滚轮与复制开关仅作用于当前 TUI 会话）；打开的面板对应按钮高亮。
   - **状态栏左侧**依次为模式徽标（`NORMAL` / `TERMINAL`）、工作组目录（或状态消息），按钮左侧是按键提示（`Ctrl-b q Detach` / `Ctrl-\ Normal`）。窄宽度下目录与卡片的缩写方式一致（家目录写作 `~`，从左侧截断为 `…/上级/目录`，保证叶子目录可见；状态消息则从末尾截断），且与提示之间至少留一个空列；当目录连 12 列都放不下时，先舍弃提示。宽度按显示列计算，中文与 emoji 路径同样对齐。
   - **弹窗与右键菜单为浮层样式**：独立深色底色 + 右下投影；弹窗打开时背景整体变暗，一眼可见屏幕中央出现了浮窗。
2. **上半区（任务卡片区 · `CardGridLayout`）**
   - 卡片边框保持纯线条无遮挡，**标题置于框内首行左侧**（`🏠 t1 · Main` 或 `t2 · worker`），**框内右上角提供两个按钮**：
     1. **Pin 状态按钮**：未固定时显示**暗色小圆点 `○`**，处于临时预览时显示**放大镜 `🔍`**，固定后显示**图钉 `📌`**；单击直接切换 Pin / Unpin（主任务以标题前的 `🏠` 标识）；
     2. **关闭按钮 `✕`**：单击弹出**二次确认弹窗**（支持鼠标点击 `[ Confirm ]` / `[ Cancel ]` 或键盘 `Enter/y` 确认、`Esc/n` 取消；关闭主任务卡片时将提示确认关闭整个工作组）。
   - 标题下面还有三行（所有卡片等高，框内共 4 行）。**第二行是当前任务的工作目录路径**，独占整行（自动将 `$HOME` 缩写为 `~`，超窄时保留末尾目录名左截断，含独立 Worktree 时前面附带 `⎇ <name>` 标记）。**第三行是运行状态加上该任务正在运行的 Agent**，如 `● IDLE · Claude Code`——使用对人友好的名称，如 `Claude Code`、`Codex`、`Antigravity`、`OpenCode`（自定义 Adapter 显示其 `display_name`，未配置时回退为 `id`）；在 Shell 窗格里直接敲 Agent 命令启动时也会跟随切换。没有 Agent 的普通 Shell 只显示状态（`▶ RUN`），不留悬空分隔符；卡片较窄时 Agent 名以 `…` 截断，状态之后剩余不足 6 列时省略。**第四行是最近在执行的命令 / 最近活动**，即任务的 `summary`：起初是启动命令，之后是最近一次 `agstew card --summary`、`report` 消息或 `agstew send` 发送的那行内容；为空时该行留空（卡片高度不变）。终端较矮时先省略第四行；再矮时卡片退化为标题加一行 `状态 路径`。
   - **通知标记**：工作组有未处理的 *info* 通知时，标签页显示红色 `●`；有 N 条未处理的 *decision*（待决定）通知时显示红色粗体 `!N`（两者都有时只显示 `!N`）；通知所属任务的卡片标题前显示同样的标记（`●` 或 `!`）。标记只来自通知：查看或切换到该组不会清除，单纯处于 blocked 的任务也不再显示 `!N`，终端输出、重绘和 `agstew reload` 都不会产生标记。`⎋` 左侧的铃铛 `🔔 N` 统计所有工作组的未处理通知数（为 0 时不显示数字）：有 decision 时红底，只有 info 时红字，没有时为灰色。单击它（或按 `m` / `F3`）打开通知中心。通知保存在 Daemon 中，所有挂载的 TUI 看到的一致，Detach 和 `agstew reload` 后仍保留。标签栏放不下时优先舍弃标记，不会挤掉组名。**通知被关闭时**（Settings、通知中心内按 `o`，或 `agstew notify off`；对所有工作组生效的同一个开关），标签页和卡片都不显示标记，铃铛变成不带数字的弱化图标 `🔕`，单击它仍可打开通知中心。（TUI 不显示 Agent 自己邮箱的未读数；`agstew status` / `agstew inbox` 仍会输出。）
   - **通知中心**（`m` / `F3` / 单击 `🔔` 打开；`m`、`F3`、`Esc`、`q`、单击浮窗外或再次单击 `🔔` 关闭）：分 `Open (N)` 与 `Handled` 两页。未处理通知按工作组（标签页顺序）分组，组内 decision 在前；Handled 页按处理时间倒序，显示处理人和理由。列表下方显示选中通知的全文（`PgUp` / `PgDn`、`J` / `K` 或在其上滚动滚轮翻阅）。按键：`↑` / `↓`（`k` / `j`、`Home` / `End`、`g` / `G`）选择；`Enter` 切换到该组并选中、聚焦对应任务（已 Pin 的聚焦其窗格，否则打开预览）；`Space` 将选中的通知标为已处理；`a` 将所有未处理的 info 标为已处理（不动 decision）；`Tab` 或 `←` / `→` 切换页；`u` 重新打开（Handled 页上的，或刚处理的）；`o` 对所有工作组关闭或打开通知（按键提示会写明当前按下的效果，页签右侧的 `🔔 On` / `🔕 Off` 开关单击效果相同）。关闭期间不产生新通知，所有标记隐藏；已有的未处理通知保留，仍在这里列出（顶部注明已关闭）并可照常处理，重新打开后再次显示，而关闭期间发生的事不会补发通知。鼠标：单击页签切换；单击一行选中，再次单击已选中的行跳到其任务；在列表上滚动滚轮移动选择。**info 看过即算处理**：选中它（此时全文已显示）或跳到其任务，即由你标为已处理；它会以 `✓` 暗色留在列表中直到离开该页，方便用 `u` 撤销。decision 只能显式处理。跳转到任务已关闭的通知时，会转到该组 Main 并提示 `Task … was closed`。`agstew screenshot` 显示通知不会把它标为已处理。屏幕较小时浮窗随之缩小，内容区不足 8 × 30 时显示 `Window too small · Esc`。哪些事件会产生通知、`agstew notify` 命令见 [coordination-and-agents_zh.md](./coordination-and-agents_zh.md#给用户的通知)。
   - 网格末尾常驻 **`＋ New Task` 空卡片**（左键点击弹出新建面板，右键点击支持一键快速创建 Shell / Claude / Antigravity / Codex / OpenCode 子任务）。
   - **点击卡片智能路由（临时预览 vs 跳转已 Pin 会话）**：
     - 点击**未 Pin** 的任务卡片时，自动在下半区的**临时预览会话窗格（`🔍 Preview`）**中展示其实时终端内容（后续点击其他未 Pin 卡片会复用同一个临时预览窗格，不堆积列数；点击预览窗格右上角 `Pin` 按钮即可一键转为常驻 Pin 列，`✕` 可收起预览）。
     - 点击**已 Pin** 的任务卡片时，自动切换到其所在会话页并将焦点移到该卡片对应的已 Pin 会话窗格。
   - **单一有序卡片流，按宽度自动换行**：所有卡片（含末尾 `＋ New Task`）是一个有序序列，**默认 1 行**；一行放不下时自动折到第 2 行，最多同时显示 2 行，更多行可用 `,` / `.` 或滚轮上下滚动（标题显示 `rows a-b/N ▲▼`）。不再支持手动拖出新行或记忆行数。
   - **新任务默认标题**：`worker`（快速创建时为 Agent 名，如 `claude`），不再追加 `-N` 序号（卡片已有 `t3` 等编号）。
   - **拖拽排序**：
     - 按住卡片拖到另一张卡片的左/右半边即插入其前/后；拖到某行空白处（含 `＋ New Task` 位置）即放到该行末尾。
     - 支持直接将卡片从上半区拖入下半区完成 Pin 或直接合并为上下 Split 窗格。
     - **落点预期高亮线**：拖拽过程中实时在预期落点绘制一条黄色竖线（插入位置），松手后消失；底部状态栏同步显示 `DROP · <落点描述>`。
3. **下半区（会话与临时预览区 · `Vec<SessionColumn>` + `preview_task_id`）**
   - 渲染所有已 **Pin** 的原生 PTY 终端列，以及当前激活的单个**临时预览会话窗格**（`🔍 Preview`，边框使用主题的预览强调色，聚焦时为斜体）。**你手动创建**的任务（TUI 新建面板 / 右键 / `+`，或在外部终端执行 `agstew spawn`）默认 Pin——在 TUI 中放到当前所看会话页的最后一列，经命令行则放到最后一个会话页——由 **「Pin New Tasks by Default」** 设置控制（Settings 中，默认开启，保存在 Daemon）。**任务内部拉起**的子任务（Agent 执行 `agstew spawn`，即设置了 `$AGSTEW_TASK_ID`）默认**不 Pin**，点击卡片即可临时预览。新建面板的 Pin 复选框与 `agstew spawn --pin` / `--no-pin` 可逐个覆盖；显式指定分屏位置（`Split Right/Down`）时总是 Pin。
   - **窗格标题图标**：主任务会话为 **`🏠`**（主页），临时预览为 **`🔍 Preview`**，其余已 Pin 会话为 **`📌`**。
   - **鼠标右键上下文菜单**（文案简短、按使用频率排序、破坏性操作放最后；单击已能完成的操作如"打开预览/聚焦会话"不再重复提供）：
     - **WorkGroup 标签**：`New Task…`、`Rename…`、`Close Group`。
     - **`＋ New Task` 卡片**：`Claude`、`Codex`、`Antigravity`、`OpenCode`、`Shell`（一键创建）、`Custom…`（打开完整新建面板）。
     - **任务卡片**：`Pin` / `Unpin`、`Rename…`、`Close`（主任务为 `Close Group`）。
     - **会话窗格**：`Copy`（仅当该窗格有选中文本时出现在首位）、`Split Right`、`Split Down`（新建 Shell 子任务并放到当前列右侧的新列 / 紧贴当前窗格下方，同步新增卡片；在预览窗格上操作时会先把预览 Pin 住）、`Pin` / `Unsplit` / `Unpin`、`Rename…`、`Close`（预览窗格为 `Close Preview`）。
   - **窗格标题栏按钮**：预览窗格显示 `Pin` 与 `✕`（收起预览）；已 Pin 窗格显示 `Unpin` 与 `✕`（二次确认后关闭任务，主任务则关闭工作组）。
   - **会话分页（不再横向滑动）**：下半区一次显示一个**会话页**，该页所有列铺满宽度；新 Pin 的会话追加到当前所看的会话页。用 `[` / `]` 或点击 `Sessions` 标题里的页码切换会话页（多于一个会话页时显示）。
   - **会话页布局浮窗**：按 `w` 或点击 `Sessions` 标题上的 `▦ Layout` 打开。每个会话页画成一个方框，框内按比例用小方框表示会话窗格（中间显示任务编号与名称），最右侧是表示新增会话页的虚线框。把小方框拖到另一个小方框的上/下半部即与其上下分屏，拖到其左/右边缘即插入为独立列，拖到某页空白处即追加到该页末尾，拖进虚线框即新建一个会话页；拖动时有落点高亮线。单击虚线框会打开一个空白的新会话页，在该页 Pin 任务或拖入会话后即成为正式的会话页。点击某个会话页（或某个会话）即切换过去。浮窗内不支持拖边框调整大小。命令行等价操作为 `agstew layout move-session --page`。
   - **列内上下 Split 与拖拽编排**：
     - 横向任意一列均允许包含纵向堆叠的多个窗格（`panes.len() >= 2`，按高度切分并自动同步各自 PTY 的 `rows x cols`）。
     - 按住窗格的**标题文字**（卡片则是左上角的图标与标题）进行鼠标左键拖拽。只有这块区域会触发整框排列；边框与交界处只用于调整大小，框内其他区域两者都不触发：
       - 落点在目标列的**左 / 右侧边缘（各约 20% 宽度）**：作为独立单行满高列插入或重排左右顺序（若原在 Split 内则拆出恢复满高）；
       - 落点在目标窗格的**上 / 下半区**：与该列合并为**上下排布的 Split 窗格**，或在同一列多个上下窗格间调整纵向顺序。
       - 拖拽时实时显示**落点高亮线**：插入新列 → 目标列左/右边缘竖线；上下 Split → 目标窗格上/下边框横线；松手后消失。
   - **拖动交界处调整大小**：按住两个相邻列（包括临时预览列）之间的竖直边框左右拖动可调整列宽；按住同列上下两个 Split 窗格之间的横向边框上下拖动可调整高度（标题栏所在行仍用于拖动窗格本身）。比例保存在 Daemon（`SessionColumn.weight` / `PaneSlot.weight`），PTY 尺寸自动同步；命令行等价操作为 `agstew layout resize`。
   - **拖入框的默认尺寸**：横向插入到某一排时，新框宽度取该页最窄的列；纵向叠入某一列时，高度取该列最矮的窗格；原有的框按当前比例一起缩小，你调好的比例保持不变。插入只有一个框的排/列时各占一半。移走一个框后，其余框按原比例放大填满。渲染时只要放得下，列宽不小于 12 格、窗格高度不小于 4 行（放不下时平均分配）。
   - **Main 窗口强调色**：Main（主任务）窗格边框与卡片使用独立强调色——取当前主题强调色的补色（色相旋转 180°），并调整到在深色/浅色终端上都清晰而不刺眼——随主题切换自动变化。
4. **恢复对话框（重启后）**：Daemon 中没有工作组、且上一个 Daemon 留下了工作组时（无论如何结束：电脑重启、崩溃、`kill -9`、`agstew stop`、`agstew restart`；`--discard` 除外），TUI 在创建第一个工作组之前先询问。标题和第一行说明何时、如何结束：重启或崩溃后为 *Restore the session from before the restart?*，主动停止后为 *Restore the session you stopped with `agstew stop`?* / *… closed with `agstew restart`?*，并写明例如 "You stopped it with `agstew stop` at 2026-12-11 14:03 (not a crash)."。每个工作组及其任务各占一行，带复选框（默认全选），并写明恢复时会做什么（`resume Claude Code session 1a2b3c4d`、`shell; reopen \`less notes.txt\``、`shell; \`make deploy\` typed at the prompt, not run`、`start OpenCode afresh …`、`(worktree gone)`、保存的历史大小）。按键：`↑` / `↓`（`k` / `j`）移动，`Space` 切换一个工作组（及其全部任务）或一个任务（勾选子任务会同时勾选其 Main），`a` 全选 / 全不选，`Enter` 恢复已勾选的，`d` 不恢复（快照移到 `~/.agstew/state/archive/`），`Esc` / `q` 稍后再说（之后仍可用 `agstew resume` 恢复：新工作组的编号排在快照之后）。不恢复时随后照常创建第一个工作组。ID 已被占用的工作组不显示复选框。恢复的卡片显示 `↻ RESTORED`，摘要处显示做了什么，直到任务汇报或收到输入；没能带回来的内容（`blocked` 问题、已不存在的 Worktree、重新启动的 Agent）也会出现在通知中心。详见 [architecture_zh.md](./architecture_zh.md#重启后恢复reboot-snapshot)。

---

## 2. 双模态输入与快捷键速查

### `Normal` 导航统筹态（默认）

会改变布局或新建 / 关闭 / 重命名的命令都需要 tmux 式 **`Ctrl-b` 前缀**（先按 `Ctrl-b` 松开，再按对应键），避免在 `Normal` 态误敲字符造成破坏；不加前缀直接按这些键只会提示 `Use Ctrl-b …`。前缀命令在 `TerminalFocus` 态同样可用。导航类按键仍是单键。

| 按键 / 鼠标 | 作用 |
|---|---|
| `Tab` / `Shift+Tab` / `1..9` / 点击标签 | 切换顶部 WorkGroup 标签页 |
| `Ctrl-b g` / `Ctrl-b G` | 新建工作组 / 重命名当前工作组 |
| `h` `j` `k` `l` 或 方向键 | 在上半区任务卡片网格中移动选中焦点 |
| `Ctrl-b H` / `Ctrl-b L` | 将当前选中卡片在卡片序列中前移 / 后移一位 |
| `Ctrl-b K` / `Ctrl-b J` | 将当前选中卡片前移 / 后移一整行（按当前每行卡片数） |
| `,` / `.`（或卡片区滚轮） | 卡片超过 2 行时上下滚动卡片区 |
| `Ctrl-b p` | Pin / Unpin 当前选中的任务卡片到下半区 |
| `Ctrl-b r` | 重命名当前选中任务卡片（弹出重命名对话框） |
| 任意文本输入框（重命名、新建工作组、新建任务） | `←`/`→` 移动光标，`Home`/`End`（或 `Ctrl-A`/`Ctrl-E`）跳到行首/行尾，`Backspace`/`Delete` 删除光标前/光标处的字符，`Ctrl-U`/`Ctrl-K` 清除到行首/行尾；输入的字符插入在光标处 |
| `Ctrl-b c`（或 `Ctrl-b n`） | 弹出新建子任务面板（标题、Agent、启动命令 / 提示词、**Git Worktree 复选框**——勾选后才填写名称，默认按标题生成，会创建分支 `agstew/<名称>` 及独立目录——以及是否立即 Pin） |
| `Ctrl-b x` | 经二次确认后关闭当前选中的任务（带 Worktree 的任务会在确认框中一并提供删除选项）；对主任务则提示关闭整个工作组 |
| `[` / `]`（或点击页码） | 上一个 / 下一个会话页 |
| `w`（或点击 `▦ Layout`） | 打开会话页布局浮窗（拖动会话跨会话页编排；`←`/`→` 切换会话页；`Esc` 关闭） |
| `{` / `}` | 在下半区各会话窗格（已 Pin 窗格与临时预览）之间切换聚焦框 |
| `Ctrl-b s` / `Ctrl-b u` | 将选中任务作为下方 Split 窗格并入当前聚焦列（尚无任何列时直接 Pin）/ 将当前 Split 子窗格拆出为独立满高列 |
| `Ctrl-b <` / `Ctrl-b >` | 将当前聚焦会话列向左 / 向右移动换位 |
| `?` 或 `F1` / `S` 或 `F2` | 打开 **Shortcuts** 快捷键面板 / 打开 **Settings** 设置面板 |
| `m` 或 `F3`（或单击 `🔔`） | 打开 / 关闭**通知中心**（见上文顶部栏）；在通知中心内按 `o` 关闭 / 打开通知 |
| `PgUp` / `PgDn` / `End`（或窗格内滚轮） | 上下滚动当前会话的 5000 行历史回滚缓冲（若内部运行启用了鼠标协议的 TUI 应用，滚轮默认自动转发给内部应用，按住 `Shift+滚轮` 强制滚动外层回滚历史） |
| 窗格内容区内按住鼠标左键拖拽 | 原生单窗格内文本高亮选中，松开鼠标自动复制至系统剪贴板（`pbcopy`、`wl-copy` 或 `xclip`，不可用时回退 OSC 52；SSH 会话中使用 OSC 52，内容进入你**本机**的剪贴板，tmux 下自动包装；可在 Settings 关闭） |
| `Cmd+C` / `Ctrl+Shift+C`（存在选区时） / 右键选区 → `Copy` | 复制当前选区到系统剪贴板（`TerminalFocus` 态同样生效；无选区时按键照常透传，普通 `Ctrl+C` 永不拦截） |
| `Enter` 或 `i`（或点击终端内容区） | 进入当前聚焦窗格的 **`TerminalFocus` 终端直通态** |
| 先按 `Ctrl-b` 再按 `q`（或 `d`） | Detach 退出 TUI（后台 Daemon 与所有会话保持运行）。采用 tmux 式前缀键，单按 `q` 不会误退出；`TerminalFocus` 态同样可用；`Ctrl-b` 后按其他键即取消 |

### `TerminalFocus` 终端直通态

| 按键 | 作用 |
|---|---|
| `Ctrl-\` 或 `Ctrl-g` | 退出终端直通态，回到 `Normal` 导航统筹态 |
| 先按 `Ctrl-b` 再按前缀键 | 与 `Normal` 态相同的前缀命令，如 `q` / `d` Detach 退出 TUI（连按两次 `Ctrl-b` 则向终端发送一个真实的 `Ctrl-b`） |
| `Shift+PgUp` / `Shift+PgDn` | 不退出直通态，直接滚动当前会话的历史回滚 |
| `Cmd+C` / `Ctrl+Shift+C`（存在选区时） | 复制选区，而不是把按键发给终端 |
| 其他所有按键与组合键 | 编码为标准 xterm/VT100 + Kitty CSI-u 扩展修饰键序列（支持透传 `Cmd+Enter`、`Ctrl+Enter`、`Shift+Enter`、`Alt+Enter` 等）直通写入当前聚焦任务的 PTY |

### 终端模拟器 `Cmd+C` 说明

TUI 开启了鼠标捕获，选区由 `agstew` 自绘，宿主终端自身并没有选区。多数 macOS 终端默认把 `Cmd+C` 绑定为「复制终端自身选区」并吞掉按键，导致按键无法到达 `agstew`。处理方式：

- 默认已开启「松开鼠标自动复制」，以及右键选区 → `Copy`，这两种方式在任何终端都可用。
- **WezTerm**：在 `wezterm.lua` 中启用 kitty 键盘协议，并让 `Cmd+C` 在宿主无选区时透传给应用：

  ```lua
  config.enable_kitty_keyboard = true
  config.keys = {
    { key = 'c', mods = 'SUPER', action = wezterm.action_callback(function(window, pane)
        if window:get_selection_text_for_pane(pane) ~= '' then
          window:perform_action(wezterm.action.CopyTo 'Clipboard', pane)
        else
          window:perform_action(wezterm.action.SendKey { key = 'c', mods = 'SUPER' }, pane)
        end
      end) },
  }
  ```
- **Ghostty**：`keybind = performable:cmd+c=copy_to_clipboard`；**kitty** 默认即可透传。
- 按住 `Shift`（WezTerm / kitty）或 `Option`（iTerm2）拖拽可绕过鼠标捕获，使用终端原生选区。

### 终端模式与恢复

TUI 运行期间会开启 raw mode、alternate screen、鼠标上报（`?1000` / `?1002` / `?1003` 任意移动 / `?1015` / `?1006` SGR）、kitty 键盘增强（`CSI > 1 u`），并隐藏光标；不开启 bracketed paste 和 focus 事件。所有可捕获的退出方式都会把它们全部关闭：

| TUI 如何结束 | 行为 |
|---|---|
| `Ctrl-b q` / `⎋` 退出、出错（绘制失败、stdout 不可写） | 退出时恢复 |
| panic | panic hook 在写崩溃报告前恢复 |
| `SIGHUP`（终端关闭、ssh 会话挂断）、`SIGTERM`、`SIGINT`、`SIGQUIT` | 先恢复，再按默认动作重新触发该信号，退出状态仍是该信号；若 TUI 正卡在等待 Daemon，1.5 秒后由看门狗线程恢复 |
| `SIGTSTP`（`kill -TSTP`；raw mode 下 `Ctrl-Z` 只是普通按键） | 恢复后进程暂停；收到 `SIGCONT`（`fg`）后重新开启各模式并重绘 |
| Daemon 停止、重启或升级 | TUI 不退出，自动重连 |

有两种情况 `agstew` 无法处理：`SIGKILL`（`kill -9`）不给进程任何执行机会；TUI 在远端主机运行时 ssh 连接断开，恢复序列到不了本地终端，本地终端会继续上报鼠标移动（在提示符下移动鼠标会打印 `35;22;2M35;23;3M…`）。此时手动恢复：

```bash
printf '\e[?1000l\e[?1002l\e[?1003l\e[?1006l\e[?1015l\e[?1049l\e[?25h'   # 鼠标、alternate screen、光标
reset                                                                    # 或完整重置终端
```

`agstew` 有意不提供专门的恢复命令：需要恢复的往往是本地终端，那里不一定装了 `agstew`，而 `reset` 到处可用。若希望 shell 在任何程序之后自动清理，zsh 用户可以在 `~/.zshrc` 加一个提示符钩子（只在绘制提示符时执行，不影响正在使用鼠标的程序）：

```zsh
autoload -Uz add-zsh-hook
_mouse_reporting_off() { printf '\e[?1000l\e[?1002l\e[?1003l\e[?1006l\e[?1015l' }
add-zsh-hook precmd _mouse_reporting_off
```

### 图片预览（`agstew show`）

子窗格无法显示图片：它们的输出经虚拟屏幕再由 TUI 重绘，内联图片转义序列（iTerm2、kitty、sixel）会被丢弃，且子窗格 PTY 不报告像素尺寸（`wezterm imgcat` 会提示 "no size information"）。在任意子窗格运行 `agstew show <文件>`，daemon 会让每个已连接的 TUI 弹出预览：居中覆盖层（约占屏幕 80%），标题为文件名，图片按比例缩放适配（不会放大，经插件转换的文件例外，例如 SVG：按覆盖层像素尺寸渲染），底部显示 `Esc/q close · <协议>`。打开期间 `Esc`、`q` 或 `Ctrl-C` 关闭，其余按键和点击都被忽略；关闭时显式删除 kitty 图片，并擦除图片所在的矩形（包括 iTerm2 / sixel 的像素），然后只重画这个矩形和覆盖层遮住的部分，屏幕其余部分不会重发。终端窗口尺寸变化时重新适配。

- 格式：agstew 自己解码 `.png` 和 `.jpg`/`.jpeg`。其他格式要经过已启用插件的 `transform` helper（[插件](./plugins_zh.md)）：inline-image 插件把 `.svg`/`.svgz`（系统字体，含中文）、`.gif`、`.webp` 渲染成 PNG。没有这样的插件时，命令行会拒绝该文件并给出提示。
- 图形协议（`ratatui-image`）在启用了插件的 TUI 启动时确定（否则在第一次显示图片时），且在任何同步更新之外，向终端发一次查询（kitty 图形协议、`XTVERSION`、DA1、字符格像素尺寸 `CSI 16 t`，以 `CSI 5 n` 结尾）：TUI 环境中的 `AGSTEW_IMAGE_PROTOCOL=kitty|iterm2|sixel|halfblocks` 优先；其次 `TERM_PROGRAM` 为 WezTerm / iTerm.app 等（tmux 内则看外层终端的环境变量）→ iTerm2；再次看终端 `XTVERSION` 回复中的名字：WezTerm / iTerm2 / mintty 等 → iTerm2（覆盖经 SSH 使用 WezTerm 的情况：SSH 不转发 `TERM_PROGRAM`，而 WezTerm 会应答 kitty 图形查询却不支持 kitty 的 Unicode 占位符）；然后 kitty 图形应答 → kitty，DA1 回复中有 sixel → sixel；2 秒内无应答则回退为 unicode 半块字符。TUI 日志记录所选协议及原因，例如 `image protocol iterm2 (XTVERSION WezTerm 20240203-…), cell 17x33 px (CSI 16t)`。字符格像素尺寸：`CSI 16 t`（设备像素），否则取窗口像素尺寸，再否则 16×32；`AGSTEW_IMAGE_CELL_PX=<W>x<H>` 可强制指定。
- 之后才连接的 TUI 不会重放先前的请求；请求不会跨 daemon 重启保存。

### 窗格内嵌图片（插件）

装了声明 `[[screen.match]]`、动作为 `image` 的插件（例如 inline-image）后，TUI 会扫描每个窗格的可见文字寻找标记，把图片画在每个标记下方的占位行上（空白或只含 `⠀`；比要求的少时按实际行数缩小），并跟随文字滚动；占位区域被窗格边缘截断，或被弹窗、菜单、拖拽、预览层遮住时不画。图片移动期间（窗格持续输出、滚动），其区域保持空白，不发送任何图片数据；在同一位置停留 120 ms 后按原画质发送一次，它离开的矩形被擦除并重画（从不整屏重画）。终端的图形协议在第一个标记出现时探测。

**发往终端的数据**（经 SSH 时尤其重要）：只有屏幕内容可能变化时 TUI 才绘制一帧（输入、窗格输出、daemon 状态、图片准备完成、定时器，例如等待稳定的图片或通知中心里的时间）；屏幕静止时不向终端写任何字节。iTerm2 或 sixel 图片在帧之后单独写出，不经过 ratatui 的单元格缓冲区，并且只在终端上还没有它时才发送：首次显示、移动后稳定、文件 / 尺寸 / 底色改变、清屏或改变窗口尺寸之后，或被其他内容覆盖之后。其他位置的文字变化只发送变化的单元格，不会重发图片或其后的文字。kitty 图片只传输一次，用占位字符绘制；半块字符就是普通单元格。不会为了节省带宽而降低图片画质。规则、标记格式和局限见 [插件](./plugins_zh.md#动作-image属于-screenmatch)。
