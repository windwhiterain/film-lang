# film-lang

**把可校验的剪辑 IR，确定性地编译成 FFmpeg，并让剪辑决策可回归测试。**

An agent decides *what* to cut. film-lang decides whether that cut is correct, reproducible, and safe to ship.

---

## 为什么存在

开源生态里已经有很好的「agent 怎么剪」：编排层、skill 库、多 agent 协作都有。
但几乎所有项目的底层是**一次性 FFmpeg 脚本**——参数散落在 Python 字符串里，没有可编程的执行内核，
因此剪辑决策**无法回归测试**：改了内核之后，谁也不知道有没有剪坏。

film-lang 只做 L1.5 层：**剪辑执行内核 + 确定性质量门**。
它不跟编排层竞争，它让编排层的结果**可验证**。

## 核心主张

1. **时间单位是帧，不是浮点秒。** 24 / 25 / 23.976 混用时浮点秒必然漂移。IR 里只存整数帧。
2. **IR 是 agent 与执行层之间唯一的契约。** agent 永远不写 FFmpeg 参数。每个决策都留下可审计的 diff。
3. **同一 IR + 同一素材 + 同一 ffmpeg = 同一输出。** 没有这条就没有回归测试。
4. **质量门用可计算指标。** 不依赖 LLM 主观判断，因此可写测试、可进 CI。
5. **零 key 可跑。** 本地 ffmpeg 就够。语义层由 agent 自己提供。
6. **CLI 只运行 IR。** 命令面收敛成三条主动词，新语法一律进 IR，不进 CLI。
7. **工具报成功不等于活干对了。** image2 遇编号空洞静默截断、模式写错静默产出 0 帧、
   `sendcmd` 偏移无规律 —— 这些**退出码都是 0**。凡是不能被证伪的，film-lang 自己拦下来。

## 安装

```bash
cargo build --release
```

需要 `ffmpeg` / `ffprobe` 在 PATH 上。先确认环境：

```bash
film-lang doctor
```

`doctor` 会**实际开一帧**验证每个编码器，而不只是读 `-encoders` 列表——
驱动过旧的硬件编码器仍然会被列出来，但根本用不了。报告里给的是**实测可用**集合。

`skeleton` 的 `--encoder` 默认是 `auto`：它挑本机第一个实测可用的 H.264 编码器，
所以生成的 IR 在这台机器上直接能渲染。

## agent 的工作循环

```bash
# 1. 这份 IR 长什么样
film-lang schema --out schema.json

# 2. 起手：生成一份已 probe、已通过校验的 IR
film-lang skeleton --name reel --asset media/shot1.mp4 --id a1 --out reel.film

# 3. 先「看」素材。contact-sheet 是 agent 读画面的唯一入口
film-lang look sheet a1 --mode uniform --count 24 --cols 6 --out sheet.png
film-lang look strip a1 --from 00:00:05:00 --to 00:00:08:00 --out strip.png
film-lang look frame a1 --at 00:00:03:00 --out frame.png
film-lang look silence  a1
film-lang look loudness a1

# 4. 按看到的东西写 IR（人或 agent 手写/生成整个 .film）
# 5. 校验。不落盘，带可直接用的建议值
film-lang check reel.film

# 6. 改一处而不是重写 200 行。原子：非法 patch 明确输出 nothing was written
film-lang patch cut.json --ir reel.film

# 7. 跑：check -> plan -> render -> gate
film-lang run reel.film --output out.mp4 --profile douyin
film-lang run reel.film --plan-only          # 只看将要执行的 FFmpeg 参数
```

每条命令都支持 `--json`，stdout 机器可读。

## 动画与帧序列

```bash
# 帧序列：目录和 printf 模式都收，写进 IR 的宽度以磁盘为准
film-lang asset add render/ --id plates --sequence --fps 24
film-lang asset add render/frame_%05d.png --id plates --sequence --fps 24   # 等价
```

`path` 存的是**模式**（`render/frame_%05d.png`），不是目录 —— 一份 IR 就完整描述了素材。

```jsonc
{
  "id": "c1", "asset": "a1", "src_in": 0, "src_out": 48, "at": 0,
  "speed_curve": { "curve": { "timebase": "timeline", "interp": "linear",
                              "keys": [{ "frame": 0, "value": 1.0 },
                                       { "frame": 48, "value": 2.0 }] } },
  "filters": [{ "motion": { "crop": { "w": { "curve": { "interp": "discrete",
                                                         "keys": [ /* 可非均匀 */ ] } } } } }]
}
```

- **两种坐标系**：`timeline`（片子时间线帧号）/ `source_frame`（素材内帧位置，随 `src_in` 走）
- **三种插值**：`linear` / `b_spline`（Cox-de Boor，永不越出控制点凸包）/ `discrete`（阶梯，时间点可非均匀）
- **变速动画**：`speed_curve` 与 `speed` 互斥（`E030`）

曲线在 **Rust 侧求值**再降级成整数帧的分段 `trim`，不是编译成 ffmpeg 表达式 —— 实测 ffmpeg 表达式嵌套上限
98 层、平铺节点约 110 个，240 帧的离散序列根本装不下。详见 `.agents/SPEC.md` 4.5。

## 三条主动词

| 动词 | 作用 | 落盘 |
|---|---|---|
| `schema` / `skeleton` | IR 怎么写 / 生成已合法的起手 IR | skeleton 落盘 |
| `check` | 校验 + 投影 | **不** |
| `run` | check → plan → render → gate | 成片 |

外加 `patch`（按 id 增删改）与 `look` 一族（测量本质是命令式的，写不进 IR）。
`asset` / `track` / `clip` / `caption` / `audio` 是便利层，不是主路径。

## 错误要可执行

每条 `Issue` 携带**点路径**和**建议值**：

```
E025  tracks[0].clips[1].at
      declares a 24-frame transition but the clips overlap by 0 frames
      suggestion: tracks[0].clips[1].at = 216
```

手写 IR 才可能成立——只说「非法」，agent 没法自己收敛。

## 转场消耗时间

影视剪辑最常见的计数错误。d 帧 dissolve 意味着两个 clip 重叠**恰好 d 帧**，
成片比各自长度之和小 d：

```
240 + 240 + 24 帧的 dissolve  =  456 帧，不是 480
```

这由校验器强制（`E025`），不靠 agent 自觉。

## 退出码

| 码 | 含义 |
|---|---|
| `0` | 成功 |
| `1` | 校验或质量门不通过 —— **这是结果，不是崩溃** |
| `2` | 参数错误 |
| `3` | 外部工具（ffmpeg / ffprobe / 编码器）失败 |

失败时 JSON 带 `stage` 字段（如 `run:gate`），让 agent 分辨「IR 非法」与
「渲染成功但质量门不通过」这两种需要相反应对的失败。

## 质量门

| 门 | 判据 | 实现 |
|---|---|---|
| `ir` | 结构合法性 | 纯计算 |
| `cut_pop` | 切点处 PCM 波形跳变 / 峰值比 | 波形，不响度 |
| `black_frame` | 黑帧持续 > 阈值 | ffmpeg `blackdetect` |
| `freeze_frame` | 冻结帧持续 > 阈值 | ffmpeg `freezedetect` |
| `caption_safe` | 字幕越出平台安全区 | 纯 IR 计算（6 个平台 profile） |
| `av_drift` | 音画时长漂移 | ffprobe 流时长比对 |
| `loudness` | 整体 LUFS 偏离目标 | ffmpeg `ebur128` |

`cut_pop` 刻意**不用**「前后响度差」：镜头切换时前后段响度本来就会不同，
用 LU 差做判据会在每一次正常剪辑上误报。真正伤耳朵的是切点处的波形不连续。

## 架构

```
crates/
  film-ir      IR 数据模型 + 帧时间 + 结构校验 + JSON Schema 导出
  film-media   ffprobe/ffmpeg 封装：媒体信息、镜头检测、音频事件、contact-sheet
  film-exec    IR -> 节点图 -> 帧级合成与渲染（自写合成器；ffmpeg 只做编解码与色彩转换）
  film-gate    确定性质量门
  film-cli     clap 命令面，全部支持 --json
```

依赖方向单向：`cli -> {exec, gate, media} -> ir`。

## 测试

```bash
cargo test
```

602 个测试。设计原则：每个曾经出过的 bug 都要有一个回归测试钉住它。
下面这些是**现行内核**真正钉住的回归，每一个都是被实测找出来的，不是看代码看出来的：

| 回归 | 现在由谁钉住 |
|---|---|
| `speed: 1.0` 在 JSON 往返里塌成零 | `plan.rs::a_plan_round_trips_through_json` |
| 转场重叠算术：240 + 240 − 24 = 456 帧，不是 480 | `transitions.rs::a_twenty_four_frame_dissolve_between_two_240_frame_clips_is_456_frames` |
| NTSC 时基是 `1001/24000` 这个有理数，不是 `1/23.976` | `numeric.rs::frame_timebase_is_the_exact_rational_and_never_a_decimal` |
| image2 编号空洞渲染出短片，退出码 0 | `sequences.rs::a_hole_in_the_used_range_is_refused_by_name` |
| push-in 不先裁掉溢出，重采样把重采样本身又做了一遍 | `geometry.rs::a_push_in_crops_its_overflow_instead_of_refitting` |
| 增益曲线按采样序号取值，而不是按采样所在的那一帧 | `audio_automation.rs::a_sample_belongs_to_the_frame_it_starts_in` |
| WSOLA 的相关搜索依赖上一帧的位置，音高偏了 46 音分 | `audio_speed.rs::pitch_is_preserved_where_a_resampler_would_have_shifted_it` |
| 写出的文件必须正好是 plan 承诺的那些帧，一帧不多一帧不少 | `range_identity.rs::a_render_writes_a_real_file_with_the_frames_the_plan_promised` |
| libass 丢掉字幕主色的 alpha 字节 | `caption_pixels.rs::an_outline_colours_alpha_is_drawn_and_a_transparent_one_is_not` |
| 内存测试只断言「差值」，于是两端都漏掉了 52 倍的回归 | `memory.rs::peak_memory_does_not_grow_with_film_length`（同时断言斜率与绝对上限） |
| 区间渲染被质量门按「文件起点」读，时间码整体平移且退出码 0 | `gate_window.rs::a_windowed_black_span_is_reported_at_the_timeline_frame_a_full_render_names` |
| 变速镜的总长没有测试钉住，删掉缩放后其余 14 条仍全绿 | `ledger.rs::a_speeding_clip_declares_the_scaled_length_and_the_total_follows_it` |
| 写边界不声明输出像素格式，删掉 `format=yuv420p` 后其余 13 条仍全绿 | `codec_args.rs::the_write_boundary_conforms_the_delivery_to_4_2_0` |
| ASS 文档不声明画布尺寸，libass 退回 384×288，每条字幕都错位 | `captions.rs::the_document_declares_the_canvas_as_its_play_resolution` |
| 带 UTF-8 BOM 的文档读不了——而 BOM 正是本机 PowerShell 写出来的 | `document_bom.rs::a_film_document_with_a_bom_loads` |
| `look draft` 用散文教 agent 手工把原点加到每个 finding 上 | `gate_frame_origin.rs::the_draft_payload_names_the_flag_instead_of_asking_the_reader_to_add_it` |
| 测试的临时目录「进入即销毁」，并行跑互相删除，结果取决于调度 | `support::scratch` 每次调用独占目录（无独立测试，改的是地雷本身） |
| 小于画布的画面被画在角上：`bbox` 说居中，掩码说角落，两者差 `(1-s)*pivot`，而缩放恰为 1 时差为 0 | `geom_coverage.rs::a_picture_smaller_than_its_canvas_is_centred_at_every_scale`；变异验证五个方向各由一条测试独力钉住 |
| 窗口窄于画面时，`Sampler` 用窗口宽当行步长，而平面按整幅画面分配——每个采样都读错行，且窗口恰为画面时不可见 | `geometry.rs::a_crop_window_is_the_first_thing_that_happens` |
| `the_composition_order_is_crop_then_rotate` 的 fixture 点亮了 `(0,1)` 而注释写 `(3,1)`，于是这个顺序测试一直在放水 | 改用按坐标点亮的 `light()`；与上一行的 stride 缺陷互相掩盖，各自修好才暴露对方 |
| 一份片子里的每个素材都被读成同一个色彩信念，SD 插片接 HD 母版**无法表达** | `film-exec/tests/source_colour.rs::each_layer_is_read_as_the_colour_its_own_asset_declared` |
| 未声明色彩的素材被静默当成 BT.709 limited 读入 | `source_colour.rs::an_asset_that_declares_nothing_is_named_in_the_notes`（按 id 点名一次，不是每 clip 一次） |
| BT.240 被映射成 BT.709，真素材解码成另一个颜色而 plan 仍报告作者要的 matrix | `source_colour.rs::smpte240_is_not_decoded_as_bt709` 与 `every_matrix_round_trips_a_saturated_red` |

## 设计文档

`.agents/SPEC.md` 是唯一事实来源：不可动摇约束 C1–C8、C11、C13–C16
（C10、C12 已作废）、质量门判据、IR 形态、复杂度契约、验收标准与实测状态。
`AGENTS.md` 记录 agent 协作约定。

`docs/decisions/` 是架构决策记录，五篇：

| # | 决策 | 驱动它的实测 |
|---|---|---|
| 0001 | 我们自己合成画面，ffmpeg 永不求值几何 | `scale` 里的 `n` 与 `t` 冻结；image2 静默截断且退出码 0 |
| 0002 | 内核拉取式求值，内存与片长无关 | 一部 4 分钟影片 7813 MB；200 帧与 3200 帧都是 5.6 MB |
| 0003 | 音频在 f64 采样域混合，不在 filtergraph 里 | `amix` 归一化造成 +37.9 dB 斜坡；11 ms 音画漂移 |
| 0004 | ffmpeg 只是编解码器与色彩转换器 | 静默的格式重协商丢掉 alpha；`auto` 色度采样位置 |
| 0005 | libass 光栅化字幕，我们合成结果 | libass 是静态链接的、无法 FFI 调用；三次静默字幕失败 |
| 0006 | 素材色彩要么在文档里声明，要么被点名为猜测 | 一个 `compile_with` 参数表达不了 SD 插片接 HD 母版 |

每一篇都记录**驱动它的实测**与它付出的代价，而不是只写下结论；
与具体机器相关的数字（墙钟吞吐、争用下的峰值工作集）在记录里会写明是哪台机器。
设计约束的所在地是 `crates/*/tests/`：文档引用测试，测试不引用文档。

## License

MIT
