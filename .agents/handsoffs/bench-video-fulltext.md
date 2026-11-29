# bench-video 全文朗读版 · 剪辑 handsoff

> 状态：进行中。本文件是本次剪辑决策的活文档，别的 session 接手时先读它。
> 完成后删除本文件（按 AGENTS.md 约定）。

## 0. 一句话

`out/bench-video` 重写：不再是"金句 + 点评"的 93 秒预告，而是一部**逐字朗读三个模型原文**
的长片——开场念题目，然后 deepseek-flash / MiniMax-M3.1 / k3-256k 各交出的小传与大纲
**全文**，每段配一个镜头，**镜头时长 = 该段朗读时长**。

## 1. 素材来源（只读输入，**不可修改**）

| 内容 | 路径 |
|---|---|
| 题目（任务） | `C:\resource\literature-bench\exams\idea.md` |
| 题目（点子） | `C:\resource\literature-bench\exams\ideas\峨眉山黑水村事件.md` |
| 三个模型的原文 | `C:\resource\literature-bench\results\ideas\峨眉山黑水村事件\<model>\{biography,outline}.md` |

原文一字不改：`tools/segment.py` 只做"去掉 markdown 标记、表格按行读成 `列：值`、
ASCII 关系图读成词元"，并用**词元级差分**证明念出的词 = 该念的词（missing 0 / extra 0）。

## 2. 用户裁决（不要再问一遍）

| 决定 | 内容 |
|---|---|
| 念什么 | **全文**，不删减。只念剧情（情节大纲）与人物小传正文 |
| 不念什么 | 设计说明、伏笔与回收表、关键场景清单、写作提示、修改提示、镜像与对照设计、出场动作备忘、人物关系总览图、草稿免责声明 |
| 画面 | 全部用 **MiniMax-H3-Max** 重新生成，约束为**吉卜力/宫崎骏赛璐璐动画风格** |
| 风格 | **每个模型一套统一的风格 + 角色 prompt**（代表它写的故事整体调性），池内所有镜头共用 |
| 复用 | 可以复用/重播（"视频大不了重播，尽量减少不适"） |

## 3. 三套风格

| 池 | 调性 | 关键设定 |
|---|---|---|
| opening | 水墨与稿纸 | 题目本身：稿纸、台灯、山与那条路 |
| deepseek-flash | 暖·少年成长 | 暖金与鼠尾草绿；13 岁女孩邱雨（红头绳）+ 13 岁男孩田烨（无人机）+ 73 岁守林爷 |
| MiniMax-M3.1 | 冷·罪与沉默 | 深靛、湿石板、冷林绿；18 岁男孩邱雨（看别人的手）+ 父亲邱建军（洗手）+ 78 岁婆婆 + 同学田烨 |
| k3-256k | 克制·山记着账 | 墨灰、雪白、松绿；16 岁男孩邱雨（速写本）+ 父亲邱大山（缺半截小指）+ 68 岁爷爷邱守山（背树苗） |

## 4. 时间契约（本片唯一的硬不变量）

```
narration: mp3 量得 seconds -> units = round(seconds x 25)          # 音频资产的"自身帧率"是 25
           ledger: frames = ceil(units x 24 / 25)                   # 时间线是 24
picture:   该段的镜头恰好覆盖 frames 帧
           镜头 >= 所需  -> 裁切（speed 1）
           镜头 <  所需  -> k = round(需要/镜头长) 段等分重播，必要时整段轻微变速
```

`tools/build_ir.py` 用整数运算实现（`piece_frames` / `smallest_src` / `speed_denom_for`），
`work/test_timing.py` 是它的算例测试，`tools/audit.py` 在渲染前用 plan 逐段核对
"朗读帧数 == 画面帧数"。**不要把这个方向反过来**（旧版就是把旁白裁进写死的镜头里，
且音频按 25、旁白按 24 记帧，每条被切掉 0.12–0.52 秒）。

## 5. 流水线

| 步骤 | 命令 | 产物 |
|---|---|---|
| 切段 + 规范化 + 覆盖率自检 | `python tools/segment.py` | `segments.json`、`work/coverage.json`、`work/sections.json` |
| 出声（481 段，限流友好、可续跑） | `python tools/tts.py` | `work/audio/<id>.mp3`、`work/audio.json` |
| 生成素材（H3-Max，可续跑） | `python tools/submit_clips.py [--only id,id|--poll-only]` | `video/<id>.mp4`、`work/clip_tasks.json` |
| 编译 IR | `python tools/build_ir.py [--legacy] [--chunk i/n] [--beats N] [--only-beats ...]` | `bench2.film`、`chunk<i>.film`、`work/visuals*.json`、`work/timeline*.csv` |
| 复核时间契约 | `python tools/audit.py --film bench2.film` | `work/audit.csv` |
| 复核源帧数 | `python work/check_sources.py chunk*.film` | stdout |
| 渲染（并行，各自输出目录） | `film-lang run chunk<i>.film --output render/chunk<i>/chunk<i>.mp4 --skip-gate` | `render/chunk<i>/chunk<i>.mp4` |
| 拼接 + 分段响度对齐 | `python tools/concat_chunks.py` | `bench2.mp4` |
| 过门 | `film-lang gate --path bench2.film --output bench2.mp4 --json` | 报告 |

`clips.json` 是素材池：每条镜头带 `tags`，`build_ir.py` 按"14 段硬窗口 → 标签命中 →
速度偏差 → 已用次数"选镜，同一镜头在窗口内不会回来；重播的每一遍换一个 crop 取景（`VIEWS`）。
选镜在 `assign()` 里对**全片**一次定稿，切片渲染不影响任何选择。


## 6. 当前进度

- [x] 分段器 + 覆盖率（481 段 / 22,991 可朗读字符）
- [x] 章节取舍（12 处不念，见 `work/sections.json`）
- [~] TTS 340/481：**上游在 340 条后硬限流**（25 分钟零成功），剩余 141 段暂时"只有字幕"
- [~] 素材池 19/32（H3-Max 积分不足 402）；用户裁决：**缺口用 v1 的 13 条实拍素材补位**
- [x] 时间契约算例测试 `work/test_timing.py` 全绿
- [x] 样片 `sample.film` / `sample.mp4`（3-6 段）：`tools/audit.py --film sample.film` 报
      **picture == narration，无缝隙无重叠**
- [x] 编码器实测（同一 113 秒片段）：`h264_qsv` 105.8s / 18.7MB vs `libx264` 124.0s / 34.2MB → QSV
- [x] 正片 `bench2.film` 构建 + 审计通过：**481 段 / 158,581 帧 / 110.0 分钟**，
      每段画面帧数 == 朗读帧数，无缝隙无重叠；141 段为 caption-only
- [ ] 正片渲染（~11 MB/min → 约 1.7 小时）→ 过门 → 抽帧核对 → 交付

### 6.0 素材覆盖（回答了"能凑多少"）

| 池 | 时长 | 实拍占比 | 自有吉卜力镜头 |
|---|---|---|---|
| 题目 | 1.1 min | 0% | op1, op2 |
| deepseek-flash | 33.4 min | 0% | ds1–ds10 各约 3 分钟 |
| MiniMax-M3.1 | 57.7 min | **82%** | 只有 mm1/mm2，其余靠 13 条实拍循环 |
| k3-256k | 18.0 min | 16% | k3-03/07/08/09/10 |

MiniMax 段的开头仍是吉卜力（LRU 优先用模型自有镜头），实拍是随段落推进**逐步补位**的。

## 6.1 已知的、不阻塞交付的告警

| 告警 | 判定 | 证据 |
|---|---|---|
| `cut_pop` error ×8（每句边界） | **门误报**：窗口峰值 1 LSB（-90 dBFS），比值恒为 1 | `.agents/proposals/cut-pop-floor.md` 有复现命令与两张对照测量 |
| `W003` 1 帧缝隙 ×若干 | 校验器用 `round`、ledger 用 `ceil` 算音频 clip 长度，差 1 帧；渲染按 ledger 走，实际无缝隙 | `tools/audit.py` 对 plan 逐段核对通过 |
| `W002` 无 rights | 素材是本次生成的，未登记来源 | 交付时补 `asset set-rights` 或显式接受 |
| `loudness_platform` | 文档目标改 -14 LUFS 后与 web profile 一致；按 `master`(-23) 会报 | 用 `--profile bilibili`/`youtube` 渲染与过门 |


## 7. 已知坑（都已踩过并修掉，别再来一次）

- **`seconds_to_frames` 是四舍五入**（`film-ir/src/time.rs`），不是向上取整：音频
  `src_out` 最大只能写 `round(seconds x 25)`，多写 1 帧就是 E017。代价是每条旁白末尾
  最多 20 ms 不被读取（半帧音频，比一帧画面还短）。
- **容器时长比实际帧数长 1 帧**：`round(media.duration x fps)` 会越读源尾，渲染跑到一半
  才炸（`asset ended after N frames but clip needs N+1`）。`tools/build_ir.py` 现在取
  `min(declared, ffprobe nb_frames)`；`work/check_sources.py` 是渲染前的定点检查。
- **`Filter` 是带 `op` 标签的枚举**：`{"op": "motion", ...}`，不要再包一层 `{"motion": {...}}`。
- **运动曲线的 `source_frame` 计时基不计变速**：慢放（speed < 1）的片段上，曲线会提前
  跑完、剩余帧原地不动，`freeze_frame` 门会报 1.7 秒冻结。作者要用 `timeline` 计时基，
  键写在 `[clip.at, clip.at + 帧数 - 1]`。
- **`SPEED_DEN = 1 << 20`**（`film-exec/src/ledger.rs`），不是 1e6：按 1e6 算变速会把
  片段长度算错 1 帧。
- **并行渲染不能共用输出目录**：混音中间文件固定在**输出文件同级**、名字恒为
  `mixdown.f32le`（`film-exec/src/render.rs:733`），两个渲染写同一目录就互相截断
  （症状：成片音频只有几秒）。每片输出到自己的目录，顺带 I/O 争用消失、渲染快约 8 倍。
- **`Filter::Motion` 与静态 crop/scale/rotate 互斥**（E032）；转场帧数算重叠（C8）。
- 生成/连接器会偶发 `ECONNRESET` 与视频端 `task_id: null` 的限流；脚本靠"重试 + 续跑"兜。
- **PowerShell 的 `| Select-Object -First N` 会掐断上游进程**（长任务会因此半途而死）；
  用 `-Last N` 或写文件。
