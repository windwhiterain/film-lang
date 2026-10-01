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
  film-render  IR -> filter_complex 编译；plan（不渲染，只出参数）
  film-gate    确定性质量门
  film-cli     clap 命令面，全部支持 --json
```

依赖方向单向：`cli -> {render, gate, media} -> ir`。

## 测试

```bash
cargo test
```

223 个测试。设计原则：每个曾经出过的 bug 都要有一个回归测试钉住它
（NTSC 时码基数、`speed: 1.0` JSON 往返归零、转场重叠语义、`-encoders` 列偏移、
编码器质量参数串族、`blackdetect` 像素阈值误入比例槽、`Clip.speed` 声明但未生效、
`setpts` 必须早于 `fps`、B 样条塌成阶梯、帧序列模式丢前缀、不补零序列被窄化成固定宽度）。

## 设计文档

`.agents/SPEC.md` 是唯一事实来源：不可动摇约束 C1–C11、质量门判据、动画与帧序列规格、验收标准与实测状态。
`AGENTS.md` 记录 agent 协作约定。

## License

MIT
