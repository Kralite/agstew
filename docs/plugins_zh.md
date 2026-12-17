# 插件

[English](./plugins.md) | 简体中文

插件是用户可选安装的扩展。插件**不是**常驻进程，也**不是**动态库：它是一个目录，包含 `plugin.toml` 清单，以及可选的 helper 程序；agstew 按需调用 helper（调用一次，随即退出，类似 git 子命令）。agstew 在代码里预定义固定的**挂载点**和**动作**，清单只声明挂在哪个挂载点、何时触发、交给哪个 helper 处理。agstew 不认识的内容一律忽略，并在 `agstew plugin list` 里说明。

第一个插件是 [inline-image](#inline-image-插件)：在 agent 回复里显示图片。

---

## 1. 目录结构

```
~/.agstew/plugins/
├── enabled.json                 # {"enabled": ["inline-image"]}（由 agstew plugin enable/disable 写入）
└── inline-image/                # 每个插件一个目录，目录名与清单的 `name` 相同
    ├── plugin.toml              # 清单
    ├── guide.md                 # 清单引用的文件（这里是 [[guide]] file = "guide.md"）
    └── bin/agstew-inline-image  # helper，可执行文件
~/.agstew/cache/plugins/<name>/  # helper 可以写入的目录（会传给 helper）；删除插件时一并删除
```

清单里的 helper 和文件路径都相对于插件目录，且不能跑出该目录（`..` 和绝对路径会被拒绝）。

## 2. 清单（`plugin.toml`）

```toml
name = "inline-image"            # 必填：小写字母、数字、- 和 _；与目录名相同
version = "0.1.0"                # 在 `agstew plugin list` 中显示
api = 1                          # 必填：插件接口版本（第 5 节）
description = "在 agent 回复里显示图片"

[[screen.match]]                 # 每个挂载点都可以写任意多个
regex = '⟪agstew:img\s*(/\S+?)\s*rows=(\d+)(?:\s*bg=(\S+?))?\s*⟫'
action = "image"
path = "$1"
rows = "$2"
bg = "$3"
transform = { exec = "bin/agstew-inline-image", args = ["transform"], when = "ext not in [png, jpg, jpeg]", timeout_ms = 15000 }

[[guide]]
file = "guide.md"                # 或 text = "..."
roles = ["steward", "worker"]    # 可选；默认所有角色
agents = ["claude", "codex"]     # 可选；默认所有 agent

[[command]]
name = "inline-image"            # agstew inline-image ...
exec = "bin/agstew-inline-image"
args = []                        # 可选，放在用户参数之前
about = "打印标记块"
```

除 `name`、`version`、`api`、`description` 和各挂载点之外的顶层键，都按未知挂载点报告并忽略。

## 3. 挂载点与动作（插件 API 1）

| 挂载点 | 触发时机 | 字段 | agstew 的行为 |
| --- | --- | --- | --- |
| `[[screen.match]]` | TUI 每画一帧（窗格可见文字不变时使用缓存） | `regex`（必填，[`regex-lite`](https://docs.rs/regex-lite) 语法）、`action`（必填）、`path`（默认 `$1`）、`rows`（默认 `$2`）、`transform`（可选）、`hide_above`（可选）、`bg`（可选） | 对每个窗格的可见行做正则匹配，每个命中执行 `action` |
| `[[guide]]` | 为 agent 生成指南时（任务启动、shim、SessionStart hook、`agstew context`） | `text` 或 `file`（二选一，最多 4 KiB）、`roles`、`agents` | 把文本用 `<<< plugin <name> … >>>` 包起来，追加在用户偏好之后 |
| `[[command]]` | `agstew <name> …` | `name`（必填，不能与内置命令重名）、`exec`（必填）、`args`、`about` | 用 `args` + 剩余参数运行 helper，继承标准输入输出，以 helper 的退出码退出。环境变量：`AGSTEW_PLUGIN_NAME`、`AGSTEW_PLUGIN_DIR`、`AGSTEW_PLUGIN_CACHE` |

### 动作 `image`（属于 `screen.match`）

一个**命中**是：从某个窗格行开始的正则匹配，后面紧跟至多 `rows` 行占位：

- `path` 和 `rows` 是基于正则捕获组（`$1`、`${name}`）的模板。路径必须是绝对路径；`rows` 取 1–200。
- `bg`（可选）也是模板（inline-image 用 `$3`，即标记里可选的 `bg=`）：`transparent`、`white`、`black`、`#rgb` 或 `#rrggbb`。为空（可选捕获组没匹配上）、`transparent` 或无法识别的值：图片保留自身透明度，透出终端背景（没有背景矩形的 SVG、带 alpha 的 PNG）。是颜色时：图片合成到该颜色上（transform 以 `bg` 字段收到它，agstew 解码后还会再合成一次，所以不经 transform 的 PNG / JPEG、以及忽略 `bg` 的 helper 也一样生效）。清单里写死的 `bg` 在加载插件时校验。
- 如果 agent 的渲染器把标记折到了最多 4 行，先把这几行拼起来再匹配（后续行去掉行首空白）；匹配必须从第一行开始。
- 占位区域是标记正下方、从标记所在列起**全是空白**的行，至多 `rows` 行，范围从标记所在列到窗格右边缘减一列。空白指空白字符或 U+2800（盲文空白 `⠀`）：渲染器会压缩连续空行（Claude Code 在代码块里也会），但不会裁掉含 `⠀` 的行，所以 inline-image 的块在每个占位行写一个 `⠀`；纯空行依然算占位行。遇到第一行有其他内容的行，占位就结束，因此不会盖住文字。占位行少于 `rows`（被渲染器裁掉了一部分）时，图片按实际存在的行数缩小画进去；一行都没有时，标记仍然隐藏，原处显示一行提示 `⚠ <plugin>: 占位行被裁掉，图片未显示 (no placeholder rows under the marker)`。占位行一直延伸到窗格底部、还不满 `rows` 行时不画（可能是被截断，而不是被裁掉）。
- 标记本身不显示：标记所占的行（含折行的续行）和占位行一样被盖住（占位行里的 `⠀` 在加载中、失败时也不显示）；标记正上方紧邻的一行，若去掉首尾空白后正好等于 `hide_above`，也一并盖住（inline-image 插件设置了 `hide_above = "agstew-img"`：Claude Code 会把代码块的语言名单独显示成一行）。覆盖区域从这些行首字符中最靠左的列开始，到窗格右边缘为止；该区域先被清空，图片从它的左上角开始画，所以可用高度是占位行数加上被隐藏的行数。
- 图片按比例缩放放进该区域（去掉窗格最后一列；不放大），左对齐、顶部对齐。像素尺寸 = 区域的格数 × 终端真实的字符格像素尺寸（设备像素，含 HiDPI / Retina）：transform 按这个尺寸生成，位图用 Catmull-Rom 滤波缩小（不放大）并补齐到整格，终端按像素原样显示。
- 图片准备期间，区域里只显示一行暗色提示 `⧗ loading <file>…`（标记依然隐藏）。
- 图片跟随文字：窗格滚动（新输出、回看历史）时，标记移动，图片画到新位置。占位区域被窗格上沿或下沿截断时整张不画（不画半张），被弹窗、菜单、拖拽或图片覆盖层遮住时也不画。
- 点击图片会在图片覆盖层（`agstew show` 使用的那个）中打开：可缩放、平移，并切换透明 / 白色 / 黑色底色，默认底色为标记的 `bg=`。需转换的文件会按放大后的尺寸再次请求 `transform`（缩放每翻一倍请求一次，长边最多 4096 像素、总共最多 16 Mpx），因此 SVG 放大后依然清晰。见 [TUI 与布局](./tui-and-layout_zh.md#图片覆盖层agstew-show或点击图片)。
- 只显示本地文件，不发任何网络请求。文件不存在、格式不支持或 transform 失败时，在区域第一行显示一行红色角标 `⚠ <plugin>: <原因>`，不画图（标记依然隐藏）。

绘制方式（本体侧，`agstew-tui/src/inline/`）：匹配器（`matcher.rs`）只负责把窗格文字变成 `ScreenHit { area, cover, picture, action }`；装饰层（`decoration.rs`）负责清空屏幕矩形并在里面画图，对标记一无所知。图片使用 TUI 的图形协议（`ratatui-image`：WezTerm / iTerm 用 iTerm2，依据 `TERM_PROGRAM`，经 SSH 时依据终端的 `XTVERSION` 回复；终端有应答时用 kitty 或 sixel；否则用 unicode 半块字符；见 [TUI 与布局](./tui-and-layout_zh.md)）和字符格像素尺寸（`CSI 16 t` 的应答，否则窗口像素尺寸，否则 16×32），在启用了插件的 TUI 启动时、任何同步更新之前探测一次（终端会把应答压到同步更新结束后才发）。TUI 环境中的 `AGSTEW_IMAGE_PROTOCOL` 和 `AGSTEW_IMAGE_CELL_PX=<W>x<H>` 可覆盖探测结果；TUI 日志（`~/.agstew/logs/tui.log`）记录探测结果，以及每张图各步骤的耗时（transform、解码、缩放、编码）。每张图按（文件、mtime、格数、底色）在工作线程上准备一次，编码结果会缓存（按最近最少使用淘汰；kitty 图片只在显示期间保留）。iTerm2 图片由 agstew 自己编码为按自身像素尺寸的无损 PNG（不透明时用 RGB，只有不超过 256 种颜色时才用索引色，最高 zlib 压缩：`iterm2_payload.rs`）。iTerm2 / sixel 图片从不放进 ratatui 的单元格缓冲区（一个单元格装下整段转义序列，会让 ratatui 每帧重发其后的所有单元格和其后的每张图片）：它的单元格被预留（空白、*skip*），转义序列在帧之后写出（`raw_image.rs`），且只在终端上还没有它时才发送；kitty 图片只传输一次，用缓冲区中的占位字符绘制。图片移动期间其区域保持空白，在原地停留 120 ms 后发送一次（在 WezTerm 上则由终端滚动窗格中包含图片的行，图片随文字移动且不重发：`scroll_region.rs`，见 [TUI 与布局](./tui-and-layout_zh.md)）；图片离开的矩形被擦除并重画，从不整屏重画，这些都在一次同步更新（`CSI ? 2026 h/l`，支持的终端不会闪烁）中完成，kitty 图片会被显式删除。只有内容变化时才绘制新帧，屏幕静止时不发送任何数据。

## 4. `transform`：helper 调用约定

transform 把 agstew 不能解码的文件（agstew 自己只解码 PNG 和 JPEG）转成 PNG：

- `when`（可选，默认总是）：`ext == svg`、`ext != png`、`ext in [svg, svgz]`、`ext not in [png, jpg, jpeg]`（小写扩展名，不带点），或 `always`。
- agstew 运行 `exec args…`，**标准输入**是：`{"input": "/abs/file.svg", "width_px": 1360, "height_px": 240, "cache_dir": "/home/u/.agstew/cache/plugins/inline-image"}`，只有标记要求了底色时才多一个 `"bg": "#rrggbb"`。像素框就是占位区域在终端像素下的大小。helper 默认保留图片自身的透明度（非预乘 alpha 的 PNG），收到 `bg` 时把图片合成到该颜色上。`bg` 在 API 1 中是可选字段：忽略它的 helper 照常可用（agstew 会对返回的 PNG 再合成一次），读取 `bg` 的 helper 必须接受不带它的请求。
- helper 写出一个 PNG（通常放在 `cache_dir`），在**标准输出**打印 `{"output": "/abs/file.png"}` 或 `{"error": "原因"}`，然后退出。
- agstew 按（输入路径、mtime、像素尺寸、底色）缓存解码结果：只有文件、占位尺寸或底色变化时才再次调用 helper（helper 自己缓存输出时，缓存键也要包含 `bg`）。超过 `timeout_ms`（默认 10000）会被杀掉。超时、崩溃、输出缺失或不是 PNG，都降级为角标；TUI 不会被卡住（调用在工作线程上进行；`agstew show` 的预览层会等它完成）。
- `agstew show` 使用同样的 transform：没有启用适用的插件时，`agstew show diagram.svg` 会被拒绝，并提示安装插件。

## 5. API 版本与兼容规则

- `api` 是插件接口版本；当前 agstew 实现的是 **1**（没装插件时 `agstew plugin list` 会显示）。
- 只有 `api` 与本体相同的插件才会加载。`api` 更高会提示“升级 agstew”，更低会提示“升级插件”；这样的插件在列表里显示为 *not loadable*，不能启用。
- 同一个 API 版本内 agstew 只做增加：新挂载点、新动作、新的可选字段。旧版 agstew 会报告它不认识的内容（`unknown mount point`、`unknown action`），其余照常加载。删除或改变任何含义都要升级 `api`。
- 无效的声明（正则错误、未知动作或角色、helper 在插件目录外、与内置命令重名）会被忽略并给出警告，插件的其他声明照常加载。清单不是合法 TOML、缺少 `api`/`name`、或 `name` 与目录名不一致时，整个插件不加载。

## 6. 安装与启用

```bash
agstew plugin install <dir> [--enable]   # 把本地插件目录复制到 ~/.agstew/plugins/<name>
agstew plugin enable <name>              # 打印它声明的全部内容，包括会运行的 helper
agstew plugin disable <name>
agstew plugin list [--json]              # 已安装插件、状态、声明、问题
agstew plugin remove <name>              # 删除插件、它的缓存和启用标记
```

- `install` 复制目录（符号链接的 helper 会复制成它指向的文件），并检查清单引用的每个 helper 都存在且可执行；重新安装会替换副本并保留启用状态。新安装的插件默认**禁用**。
- 执行 `install`/`enable`/`disable`/`remove` 后，正在运行的 daemon（如果有）会重新扫描插件（`ReloadPlugins`）；已连接的 TUI 在下一个刷新周期内拿到新的 `screen.match` 规则（`State.plugins_rev`）。指南文本对之后启动的 agent 生效。`agstew <command>` 在运行时读取插件。
- 从 GitHub release 安装暂未实现。设计方案：`agstew plugin install <owner>/<repo>[@tag]` 从 `api.github.com` 下载 release 资产 `agstew-plugin-<name>-<target>.tar.xz` 及其 `.sha256`（查找和代理规则与 `agstew update` 相同），校验 checksum，解包到暂存目录，再按本地目录完全相同的流程安装（同样的检查，默认禁用）。插件将由 `release.yml` 构建并附加到 agstew 的 release（每个 target 一个独立的 dist 产物）；发布脚本暂不修改。

## 7. 安全说明

- 插件**以用户身份运行，没有沙箱**：helper 能做你的用户能做的任何事。只启用你信任的插件。
- `enable`（以及 `install --enable`）会先打印每一条声明，包括每个 helper 的路径和参数、每个正则；`agstew plugin list` 随时可以再看。
- helper 只在挂载点触发时运行：`transform` 在已连接的 TUI 遇到匹配的标记时运行（标记只是文字，窗格里任何程序都能打印，所以 transform 必须把输入路径当作不可信内容：只读取，绝不执行），`command` 在你输入命令时运行。
- 指南文本会原样发给插件面向的每个 agent：里面只能放说明，不能放任何机密。
- helper 路径不能跑出插件目录；正则引擎（`regex-lite`）不会出现回溯爆炸；transform 超时会被杀掉。

## inline-image 插件

源码：[`plugins/inline-image`](../plugins/inline-image)（workspace crate `agstew-inline-image`，helper 为 `agstew-inline-image`）。它让 SVG 渲染（`resvg`、`usvg`、通过 `fontdb` 加载的系统字体，含中文）不进入 agstew 本体。

标记格式（agent 在回复里这样写）：用 markdown 代码块包起来（Claude Code 画代码块时没有边框和行号，缩进与回复的其他部分相同）；每个占位行写一个 `⠀`（U+2800），因为连续空行会被压缩，正文里如此，实际使用中发现代码块里也会：

````
```agstew-img
⟪agstew:img /absolute/path/diagram.svg rows=12⟫
⠀
⠀
（共 12 行 ⠀）
```
````

- 可选底色，写在 `rows` 之后：`⟪agstew:img <路径> rows=N bg=transparent|white|black|#rrggbb⟫`。不写 `bg` 时跟随文件本身：没有背景矩形的 SVG 是透明的（透出终端背景），自带背景的 SVG 保留背景，PNG / WebP / GIF 保留 alpha。终端多为深色背景：透明图要用浅色文字和线条，或者写 `bg=white`。旧版 agstew 不匹配带 `bg=` 的标记（会显示为文字）；不带 `bg` 的标记在各版本都可用。
- 文件必须是不含空格的绝对路径；PNG/JPEG 直接绘制，SVG/SVGZ/GIF（第一帧）/WebP 经过 `agstew-inline-image transform` 转换。
- `agstew inline-image block <file> [--rows N] [--bg 颜色]` 会打印这个块（默认 12 行 `⠀`，不加底色）。只要渲染器保留这些行，用纯空行的块依然可用。
- 它的 `[[guide]]` 会把格式告诉每个 agent（见 [`guide.md`](../plugins/inline-image/guide.md)）。

构建与安装：

```bash
plugins/inline-image/package.sh     # cargo build --release -p agstew-inline-image，暂存到 target/plugins/inline-image
agstew plugin install target/plugins/inline-image --enable
```
