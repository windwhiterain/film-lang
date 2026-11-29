# cut_pop 需要一个绝对下限：数字静音处的 ±1 LSB 不是爆音

> 状态：提案（未实现）。发现于 `out/bench-video` 全文朗读版，实拍复现见 §2。

## 1. 现象

一部 481 段旁白、逐段首尾对接的片子，`film-lang gate` 在每个句子边界报：

```
cut_pop error  at 00:00:06:12  measured 1.0  limit 0.35
  waveform jumps 100% of peak amplitude at the cut (20.1ms window at the boundary)
```

`measured 1.0` 精确等于 1：这不是"几乎满幅跳变"，是**判据在静音处被定义成 1**。

## 2. 复现（门自己的取样方式）

```bash
ffmpeg -hide_banner -nostats -ss 6.480000 -i smoke.mp4 -t 0.040000 \
       -vn -ac 1 -ar 48000 -f s16le -
```

同一窗口、s16 单位：

| 位置 | peak | worst_jump | ratio |
|---|---|---|---|
| 切点（两句之间，两侧均为静音） | **1** | **1** | **1.000** |
| 切点后 1.5s（句子中间，有语音） | 11194 | 1513 | 0.135 |

窗口内 1920 个样本，761 个非零，全部为 ±1 LSB。`-90 dBFS` 上的 1 个量化步进
除以"局部峰值"（也就是那 1 个量化步进）必然是 1.0。

## 3. 根因

`crates/film-gate/src/gates.rs` 的 `analyse_pcm`：

```rust
if peak == 0 { return None; }            // 只豁免"全 0"窗口
ratio = worst as f64 / peak as f64;      // 没有绝对下限
```

`peak == 0` 的豁免在**有损编码之后**几乎不可能命中：AAC 走一遍，一段长静音里总会有
±1 LSB 的残留，于是"比值 1.0"在每个对接点上必然成立。文档注释写的是
"a pop is a near-full-scale step between two adjacent samples"——**实现缺的正是
"near-full-scale" 这个绝对判据**。

当前实例：旁白每段 30ms 淡入 / 50ms 淡出（落在 TTS 自带的 140–210ms 头静音、
200–290ms 尾静音里），切点已是逐样本为零；仍然全报错。

## 4. 建议的修法（最小）

窗口的**绝对水平**低于一个下限时，本窗口不构成爆音——比较的对象应当是满幅，
而不是窗口自身的峰值：

```rust
/// Below this the window is codec noise, not programme: a step of a few LSB
/// cannot be heard, so the ratio has no meaning there.
const POP_FLOOR_DBFS: f64 = -60.0;

if peak == 0 { return None; }
// 新增：绝对下限
if 20.0 * (peak as f64 / 32768.0).log10() < POP_FLOOR_DBFS { return None; }
```

代价与边界：

* 一段真静音里的**真**爆音（例如剪辑把 -90 dBFS 的脉冲拼进来）不再报——但那种
  电平本来就听不见，"听不见的爆音"不在这个门要保护的范围内；
* 阈值应进 `GateLimits`（与 `pop_warn` / `pop_error` 同处），这样 `--gate-config`
  能调、报告能说出自己被什么阈值判过（SPEC §8.2 已经确立的形态）。

## 5. 回归测试的形状

测试要**在门自己的域里**构造，而不是只调 `analyse_pcm` 的纯函数：

| 用例 | 期望 |
|---|---|
| 一段真静音、其中 1 个样本跳到 1 LSB | 无 finding |
| 同样窗口里 1 个样本跳到 60% 满幅 | `pop`（error） |
| 窗口峰值 -90 dBFS、跳变亦为 1 LSB（本例） | 无 finding |
| 现有"两段不同 take 对接"的用例 | 不变 |

变异验证：把绝对下限去掉，第 1、3 条必须变红——否则测试只是在复述实现。

## 6. 立即可用的绕行（不改内核）

`film-lang run <ir> --only black_frame,freeze_frame,caption_safe,av_drift,loudness`
或先 `--skip-gate` 渲染、再 `film-lang gate --only ...`。本次交付采用这条，
并在审计表里写明 cut_pop 是已知误报（附本提案的测量）。
