# AI图形引擎能力比赛 · 剪辑 handsoff

> 状态：进行中。本文件是剪辑决策的活文档，别的 session 接手时先读它。
> 完成后删除本文件（按 AGENTS.md 约定）。

## 0. 一句话

同一道题、同一套框架、三个互不相通的 worktree 里，三台 AI 各自从零搭三维场景。
片子要讲的不是"谁的图好看"，而是**它们在想什么、怎么推翻自己、以及谁真的改了框架**。

## 1. 素材来源（只读输入，**不可修改**）

| 赛段 | 素材包 | session | 时长 | 步数 | 成品 |
|---|---|---|---|---|---|
| DeepSeek | `.worktrees/dsh-session/` | a0db1e6b | 54 min | 428 | 6 张 1536×1024 |
| M3.1 | `.worktrees/m31-session/` | mvs_3542fc | 92 min | 315 | 6 张 1024×1024 |
| K3 | `.worktrees/k3-session/` | session_7d900f29-… | agent 81 min／墙钟 3h16m | 190 | 7 张 1536×1024 |

素材包内已有完整分析（`analysis/00`–`05` + `narrative/`），本片的所有台词均取自
`narrative/*.md` 的 THINK/SAY 逐字原文，**不改写、不润色**。

K3 另有产物在 `C:\resource\whiting\worktrees\dsf\out\final\`、`…\m3.1\out\`。

## 2. 片名

**AI图形引擎能力比赛**

## 3. 三个赛段各自的性格

片子靠三种**互不相同的中断方式**立住三个赛段，这是本片的主结构。

| | DeepSeek | M3.1 | K3 |
|---|---|---|---|
| 曲线 | **拉锯型** | 中途被劈断 | **收敛型** |
| 中断原因 | 无外部事件，自我推翻 | **上下文压缩** 365,901→29,713 token（91.9%） | **403 配额墙**，人工间隔 1h56m |
| 记忆 | 全程连贯 | STEP137 英文 → 138 起中文，一帧黑场交代 | **全程零压缩**，跨 403 记忆完好 |
| 那句原话 | `Found the bug — the roof was built in the wrong units.` | `这是当前全貌。说实话：不够格。` | `IDENTICAL.` → 当场解释 |
| 是否改了框架 | 拆了 `air::Atmosphere` 自写天空 | 改了光照衰减公式用法 | **唯一一次"修框架而不只是修画面"** |

**K3 的独特之处（全片唯一的框架级贡献）**：STEP 150 现算
`aerial 2400m × 0.00028 = 0.67 optical → 49% haze wash on the sky`，
不猜、不改参数，而是把这个数写进 `proposals/sky-fog-distance.md`。
片子把这一段定为 **K3 赛段的题眼**（`k11-proposal` 卡 + `k10-fix` 画面）。

**K3 的另一处反差（按素材文档要求并置，不加解说、不下道德判断）**：
camera4 被骂了 12 轮 `STILL blank milk`，终稿被它自己写成"水墨留白的一帧"。
`k05-c4-fog`（一片雾）→ `k06-c4-milk`（STILL blank milk）→ `k13-camera4`（水墨留白）
三张并排，中间不给任何判断。

## 4. 结构（为什么不同 worktree 却用自己开发的框架）

用户明确要求：先阐明**赛制**。`o01`–`o06` 六镜（约 26s）讲清三件事：

1. **同一道题**：中国山村竹林小院，交付 6 张渲染图。
2. **为什么不能用同一份 scene**：防止 AI 背模板。若允许复用现成场景代码，
   比的是"抄写"而不是"从零构建"；所以每个赛段独立 worktree。
3. **AI 可以改渲染管线**：不是让它填参数，而是允许它拆掉框架自带的大气模块
   自己重写、给框架加 `--debug position` 探针。三个赛段都真的这么做了。

`o06-smoke-compare` 把三个赛段的 smoke 渲染并置——"同一张测试卡，三个独立的起点"。

## 5. 剪辑手法决策

| 决策 | 理由 |
|---|---|
| 1920×1080 / 24fps / h264_qsv / crf 18 | 两边素材 1536×1024（3:2）与 1024×1024（1:1），统一 letterbox 到 16:9 |
| 静帧转帧序列上时间线 | film-lang 不接受零时长静帧（`asset add` 报 "probed to a zero duration"），必须 `--sequence` |
| **卡片负责文字，旁白只压渲染图** | 本片最核心的一条。看片发现 20 张卡片每张已经把该镜的话说完了，字幕又逐字复述（`m13-identical` 字幕完整重复卡片原话）。所以卡片镜一律无字幕无语音，只给按卡上文字量设计的 dwell 帧 |
| **原话只上屏、不进语音** | 用户定的分工。43 条逐字原话念出来要 338.8s。拆开后原话以字幕上屏（观众自己读），语音只走我们的分析 |
| 上屏阅读 ≠ 听读速度 | 上屏中文按 7.0 字/秒、英文 4.0 词/秒估（人读比听快）。这是 4 分钟能装下的关键 |
| 静默是资源 | quote 镜头不给语音。留白让最重要的原话自己落地 |
| 台词用逐字原文 | 这是本片唯一的"心路历程"证据，改写就失去意义 |
| 字幕走 `caption` track | 中文已验证可渲染（libass + directwrite） |
| 转场吃掉时间 | dissolve 不加时长，`a + b - dissolve`。所有 `at` 必须正推计算 |
| `transition_in` 挂在**入点**镜 | 描述的是与前一个镜的接缝。挂错就是 E025 |
| `transition_in` 是入场转场 | 没有"片尾淡出"这个控制。给末镜设 `fade_to_black` 是在**末镜开头**淡入黑，触发 `black_frame`。本片以硬切收尾 |
| **动画只在转场处，且只给 9 个转折点** | 见 §6 |
| **不在 403 处剪画面转场** | 403 是叙事事件不是剪辑事件。跨 403 的 7 处画面变化与 403 无关，那里没有视觉断点，硬凑会造出假因果 |
| 不使用 BGM | — |

## 6. 动画：32 镜全程推 → 9 镜转场窗内推

**用户判断**：「也许本来就不该有那么多动画，动画只是转场的时候用一下就行了」。

原来 **32/57 镜带动画，且每镜的曲线铺满整镜**（最长 5.5 秒全程推拉），
全片 55% 的时间画面在动。现在：

- **只有 9 镜带动画**，每个赛段各 3 个，都是"某件事真的变了"的时刻：
  - DeepSeek：`d04-probe1`（停止推测）`d06-probe2`（屋顶单位）`d12-night`（最好一张）
  - M3.1：`m08-sheet`（不够格）`m16-final1`（门装上了）`m17-unopened`（从未全尺寸打开）
  - K3：`k09-2400`（算出 2400 米）`k10-fix`（绕过生效·远山出现）`k14-final5`（最好一张）
- **每条曲线的终点 = 它自己那个 dissolve 的长度**，即推拉只发生在转场那 12 帧里，
  之后整镜稳稳停住，让旁白有静止的底。
- **卡片一镜不动**。卡片是一整版文字，推它只会把字推糊。
- `d12-night` 是拉远（pull 1.10→1.00），因为它和 `m17-unopened` 展示的是"被否掉的东西"。
  拉远是"这不算数"的样子。

**净效果：带动画的帧 3560 → 117，占全片 1.8%。**

> 附带一个更重要的理由：一部讲"三台 AI 各自拒绝抄模板"的片子，
> 如果 57 个镜头全配同一个 Ken Burns，那它自己就是模板。

`build_timeline.py` 里的 `MOVING` 显式白名单就是全部规则。
（早先用"源路径是否在 `.worktrees\` 下"来判断，静默漏掉了 `d12-night`——
它的渲染在另一棵树上。路径猜测不该当规则。）

## 7. 框架问题

### 7.1–7.5 已修（249 passed / 0 failed）

1. **motion scale/crop 渲染失败**（`graph.rs`）— 尺寸**与 SAR** 双漂移。
   关键坑：均匀缩放用等比适配是**恒等变换**，会把推拉完全抵消。推近必须 `crop` 丢溢出。
2. **`asset rights` 静默丢数据**（`cmd.rs`）— 改内存对象从不 `project::save`。
   回归测试**重读磁盘**断言。
3. **Windows 命令行长上限**（`graph.rs`+`cmd.rs`）— filter 图内联传参 92,818 字符。
   改用 **`-/filter_complex <file>`**；ffmpeg 9.0.2 已删除 `-filter_complex_script`，
   subagent 纠正了我最初的建议。argv → 4,655。
4. **per-caption 字幕样式全失效**（`captions.rs`）— 样式名与 `Dialogue` 引用都硬编码 `Default`。
   改 `flcap0/flcap1`（**刻意避开 `Default`**，那正是 bug 藏身处）；
   `BorderStyle 3` 使 back_color 生效。
5. **xfade 时基不匹配**（`graph.rs`）— concat 出 1/1000000、单链出 1/24。
   每个 xfade 两个输入无条件 `settb`；41 个 xfade 全归一，82 个 settb。

### 7.6 渲染慢的真因（**不是动画贵**）

**用户的判断是对的**：「很多视频全程都会动，那么我们为什么这么慢肯定是另有原因了」。

真因：每个 span 链里都重跑了一遍**画布归一化**。

```
trim,setpts,fps=24,
scale=1920:1080:force_original_aspect_ratio=decrease,  ← 冗余，每帧重采样
pad=1920:1080:...,
scale=iw*1.001205:ih*1.001205,                          ← 又一次重采样
crop=1920:1080
```

源素材是同一张静图，**85 个 span 的归一化结果完全相同却算了 85 遍**。
普通剪辑用一个 `zoompan` 节点即可。

subagent 已把设计**证明到位**：把归一化从 121 次降到 3 次，
156 帧**逐字节一致**。途中发现一个关键坑——加 `split` 之后 ffmpeg 的格式协商
会把中间格式从 yuv420p 变成 yuv444p，重采样结果因此差一个亚像素位移
（竖条间距完全相同、整体平移 −1.0px）；**显式钉住 format 才真正逐字节一致**。

> **Rust 改动未合入**。subagent 在写 Rust 前遭遇 API 错误中断；
> 用户手动续跑后 `graph.rs` 有新增（`shares_one_normalisation`、
> `split=outputs=N` 提升），但**未跑测试、未重建二进制**。
> 接手时先 `cargo test` + `cargo build --release` 再决定是否采用。

**但这条已经不再是阻塞**：§6 的动画收敛把带动画帧从 3560 降到 117，
filter 图从 2,063,952 字符塌到 74,400，全片渲染 **56 秒**（修复前 20+ 分钟）。

## 8. 两个素材缺陷（剪辑侧，不是框架 bug）

### 8.1 JPEG 穿着 PNG 的名字

`build_project.py` 的 `build_sequence` 把每个硬链接一律命名成
`frame_%05d.png`，不看源文件真实格式。K3 的过程图是 `.jpg`，
于是 **808 个 JPEG 文件顶着 `.png` 的名字**进了解码器。
ffmpeg 的 image2 demuxer 拿 pattern 的扩展名决定解码器，于是：

```
[vist#39:0/png] Decode error rate 1 exceeds maximum 0.666667
[fc#0] Cannot determine format of input 39:0 after EOF
```

报错指向 `input 39` 这个编号，不指向任何真正坏掉的东西，帧数检查也全过
（因为**数量是对的，只是格式撒谎**）。

修法：`true_extension()` 嗅探魔数，命名随之。框架本来就对——
`film_media::sequence::sequence_pattern` 是按**真实文件名**推导 pattern 的。
另外要清掉同目录下另一种扩展名的残留，否则目录里两种扩展名并存，
`scan_sequence` 拿到的是目录而不是过滤器，就成了抛硬币。

### 8.2 序列长度按 plan、clip 长度按旁白 —— 两套数字

`build_project.py` 按 `shots.json` 的帧数建序列，`build_timeline.py`
却用 `timing.frames_for()` 把每个 clip 撑到旁白需要的长度。
**57 镜里有 45 镜被撑长**，最狠的 `k09-2400` 是磁盘 84 帧、时间线 136 帧。
两边都"正确"，合起来就是 clip 读超素材。

修法：新增 `tools/resolve_timing.py`，把算时抽成独立一步，
输出 `shots_timed.json`，两个步骤读同一份。配音落地后只需重跑这一个脚本。

`tools/check_frames.py` 现在会硬断言：单扩展名、内容与名字相符、
编号连续、IR 声明帧数 == 目录帧数、每个 clip 的 `src_out` <= 素材帧数。

## 9. 本轮三项新增（2026-10-02 凌晨）

### 9.1 题目原文上屏（此前完全缺失）

三个赛段各自 session 的**第一条用户消息**逐字取回并核对：

| 赛段 | 来源 | 差异 |
|---|---|---|
| DeepSeek | `dsh-session/jsonl/session-a0db1e6b-*.jsonl` record 12 | `./worktrees/dsf` |
| M3.1 | `~/.minimax/v2/sessions/2026/10/01/14-18-07-410-.../snapshots/g000000000000--ctx_a49fc131-*.jsonl` record 0（**压缩前的 snapshot**，`messages.jsonl` 里没有） | `./worktrees/m3.1` |
| K3 | `~/.kimi-code/sessions/wd_whiting_.../session_7d900f29-.../agents/main/wire.jsonl` record 9 | `./worktrees/k3` |

**三份逐字相同，只差 worktree 路径那一个词。** 这就是全片赛制的全部，
所以拆成两张卡：`o02-prompt`（逐字原文，路径用琥珀色占位 `./worktrees/???`）
+ `o04-prompt-diff`（三个路径并排 + 模型名）。

`o02-premise`（转述版「同一道题 / 以…为题」）和 `o04-smoke-dsf`
（"于是每个赛段一个独立 worktree"）被这两张替换——后者的话正是
`o04-prompt-diff` 用证据讲的那句。

> M3.1 的 session 不在 `~/.minimax/v2/sessions/` 的常规位置，
> 是靠素材包 `analysis/00-素材包说明.md` 里记的路径找到 **snapshots/** 段的。
> 它的 `messages.jsonl` 只有压缩后的后半段，题目在压缩前。

### 9.2 去掉 K3 的 403 配额墙叙事

用户判断：那 1 小时 56 分的停顿**不需要让观众知道**，算时间时扣掉即可。
那是 harness 怎么跑的，不是 AI 做了什么。

- 删 `k07-quota`（整张 403 卡）、`k08-resume`（"跨 403·记忆完好"）
- K3 分段卡删掉「墙钟 3 小时 16 分，其中 1 小时 56 分是空白」那行
  （保留的「81 分钟」本来就是扣掉停顿后的净工时 55m06s + 25m48s）
- 全部 22 张卡片复查过，无 403 / 配额 / turn 0 残留

**代价**：原「两种中断（上下文压缩 vs 配额墙）」的对照没了。
K3 的独特性改由**唯一一次改了框架**（STEP 150 现算 2400m × 0.00028）承担，
这条不受影响，反而更干净。

### 9.3 配音实装

用 MiniMax 套餐权益走 `connector__matrix__batch_text_to_audio`，
17 条旁白全部生成（分 2 批，各 ≤10）。

**只给本片的分析配音，14 条原话仍然只上屏不进语音**——
这是用户早先定的分工，机器用中文念另一个机器的英文句子，
是全片最没劲的一种声音。

#### 计时从「估算」改为「测量」

原来 `timing.py` 按 4.5 字/秒估。实测**17 条全部比自己的语音短**，
最狠的 `k04-bamboo` 差 71 帧（3 秒），`m05-seam` 差 49 帧。
估算偏快了近 0.7 秒/句。

`resolve_timing.py` 现在**优先读真实音频时长**：
`frames = max(plan, round(audio_secs × 24) + 0.6s × 24)`，没有音频才回落到估算。
这正是用户最初那句「字幕时间估计着对应其生成的语音」的意思——
现在有真音频了，估算就该让位。

时长因此从 4:08 涨到 **4:18**。

#### 语音专用的改写表

TTS 会把术语读歪，显式改写而不是堆正则（`tts_prep.py` 的 `OVERRIDES`）：
`bit-for-bit` → 「一个像素都没动」；`camera3` → 「第 4 号机位」；
`GPU` → 「显卡」；`bug` → 「这个毛病」；`SSIM 0.555` → 「结构相似度 0.555」。
**字幕上仍是原词**——卡片和口播说各自该说的，不互相迁就。

### 9.4 背景音乐

用户指定《世上哪见树缠藤》（谭炎健 / 缪晓铮 / 陈焕明），3:28，44.1kHz 立体声 vorbis。

**只放在前导与收尾两段，三个赛段不放。** 原因不是风格偏好，是框架限制：
IR 的 `Filter` 只有 `Volume`（恒定增益）和 `AudioFade`，**没有任何时变自动化**，
`sidechaincompress` 在 IR 层根本够不着。所以唯一不需要 ducking 的放法就是
唯一可行的放法——放在本来就没有人声的地方。

- `bgm-open`：帧 0→999（41.6s），歌曲开头
- `bgm-close`：帧 5473→，歌曲 177.0→207.75s，**用它自己的自然淡出**收尾，
  片子是 resolve 掉的，不是被切掉的
- 两者 -4 dB，2s 淡入 / 3s 淡出

资产的 rights 如实记为第三方商业录音（本片其它素材都是这里生成的，
只有这一条不是）。发布前授权需自行确认。

### 9.5 框架：音频轨终于被渲染器消费了

`graph.rs` 此前**只从视频轨的每个 segment 取音**，独立的 `TrackKind::Audio` 轨
从头到尾没被读过——而 SPEC 第 81 行明确写了 `Track —— Video / Audio / Caption`。
IR 能表达、validate 也认（E018 专门查音频资产有没有音轨），渲染器静默丢弃。
和之前修的「per-caption 字幕样式全失效」是同一类病：契约里有、成品零影响。

subagent 补上了混音块（`adelay=delays=..:all=1` + `amix`），262 tests 通过，
无音频轨的片子 A/B **逐字节不变**。

#### 音量爬升：我判断错了，subagent 是对的

我看到成片电平随时间爬升（44s **-51dB** → 190s **-24dB**，差 27 dB），
诊断为单遍 `loudnorm` 动态归一化在稀疏片子上收敛慢，建议改两遍。
**这个诊断是错的。** subagent 用四种链实测证伪：

| 链 | 漂移 |
|---|---|
| 现状（amix 默认 + 单遍 loudnorm） | **+37.9 dB** |
| 仅 amix（旁路 loudnorm） | +20.8 dB |
| `normalize=0` + 单遍 loudnorm | **+0.2 dB** |
| `normalize=0` + 两遍 linear | +0.2 dB |

真凶是 **`amix` 默认 `normalize=1`**：它按**当前活跃**输入数做除法，
而 `adelay` 恰好让活跃数随时间递减（N→1），每条幸存的床被越除越小。
修法是 `amix=…:normalize=0`（求和不求平均）。旁白跨度 37.4 dB → **2.9 dB**。

我看到的 `input_lra: 19.40` 是**症状不是病因**——斜坡来自混音，
loudnorm 只是忠实地归一化了一条本身在爬的信号。

**两遍 loudnorm 没做**，且不是默默降级：数据说它只值 0.2 dB，代价是跑两次
ffmpeg、让 `plan()` 变成临时性函数、还要多维护一条独立的音频测量图。

## 10. 当前状态

- **57 镜 / 5775 帧 / 4:00**，`validate` **0 error**
- 9 镜带动画（117 帧）、48 镜纯静帧
- 32 条字幕 = 17 条口播 + 15 条上屏原话；25 个静默卡片镜
- K3 赛段已接入：14 镜 `k01`–`k14`、3 张新卡（`k01-act-card`/`k07-quota`/`k11-proposal`）、
  `x05-grid-k3`（K3 六张成品并置）替换了 `x05-k3-hold` 占位卡
- **渲染 56 秒**（`film-lang render`，1920×1080 / 24fps / h264_qsv / crf 18）
- 质量门：62 error / 33 warning

### 质量门结果（**唯一阻塞项是 freeze_frame，如实报告**）

| 门 | 级别 | 数 | 归因 |
|---|---|---|---|
| freeze_frame | error | **62** | 全片 **204.8s / 240.6s = 85%** 是静帧。最短 1.00s、中位 3.29s、最长 5.62s |
| ir | warning | 32 | W003 字幕留白（卡片镜本就无语音）+ E022 首镜无前序可混合 |
| loudness | warning | 1 | 配音未生成 |

`freeze_min_secs: 1.00` **不可通过 CLI 配置**（`gates.rs:92,108`，只有 `--only` 可选门），
且 `span_findings` 无条件产出 `Severity::Error`。

**决定：不静默跳过、不关门。** 逐条核对过：门报的每一段静帧时长都精确等于
对应静镜长度减去 dissolve 重叠——**检测器测得完全正确，冻结就是设计**。
这属于"静帧纪录片这一媒介本身"，不是管线缺陷。由用户决定是否接受。

## 10. 未决

- 旁白语音暂不生成（用户明确要求），字幕时间按"对应其生成的语音"估算——
  配音落地后重跑 `tools/resolve_timing.py` 即可全片重算。
- BGM 暂不需要。
- 时长 4:00，用户已确认接受（原目标 3 分）。
- 片子加进第三个赛段后，片名卡与 smoke 对比卡仍写着"两个 AI"，
  已改为"三个"；`o06` 由两联排改为三联排（`row_up()` 取代 `two_up()`）。
  **再加赛段时记得再查一遍所有计数词。**

## 11. 文件地图

**本项目产出** `out\contest\`：
- `plan.json` — 57 镜创意计划表
- `shots.json` → `shots_timed.json`（算时后）→ `shots_final.json`（上时间线后）
- `project.film` — IR，57 素材 + 57 clip + 32 caption，**无 BOM UTF-8**（BOM 会炸 validate）
- `narration.json` — v4，43+14 cue，`style` = still/narration/quote
- `cards/` — 22 张卡片 ｜ `stills/` — 57 个帧序列目录
- `out/contest.mp4` — 成片 ｜ `peek/` — 57 张抽帧 ｜ `gate.json` — 门结果
- **管线顺序**：`make_cards.py` → `resolve_timing.py` → `build_project.py shots_timed.json`
  → `build_timeline.py` → `check_frames.py` → `render` → `run_gate.py`

**工具** `out\contest\tools\`：
`make_cards.py` / `resolve_plan.py` / `resolve_timing.py` / `build_project.py` /
`build_timeline.py`（动画规则在 `MOVING`）/ `timing.py` / `audit.py` /
`check_frames.py` / `anim_report.py` / `peek_frames.py` / `run_gate.py` / `gate_report.py` / `budget.py`

**环境陷阱**：
- `film-lang init` 不存在，用 `skeleton`
- `project.film` 必须无 BOM
- drawtext 路径转义 `C\:/`，必须 `expansion=none`，无 `spacing` 选项
- PowerShell 永久删除被拦截，走 `rm --`（mavis-trash）
- PowerShell 内联多行 Python 与 `$defs` 变量展开有坑，**写临时脚本文件**
