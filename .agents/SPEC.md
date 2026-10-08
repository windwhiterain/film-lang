# film-exec:帧级合成内核

> 这是重写的**设计契约**。旧提案 `.agents/proposals/exec-frame-compositor.md` 已被本文取代
> (它成文于决策之前,保留作为决策演化的记录)。
>
> 本文档取代 `.agents/SPEC.md` 作为唯一事实来源。旧 SPEC 中关于执行模型的
> C10(动画降级成整数帧分段 trim)与 §5.4(分段渲染与接缝代价)**描述的机制不再存在**,
> 其中的实测结论转入 `docs/decisions/`。

---

## 0. 定位

**film-lang 是剪辑执行内核。** agent 决定剪什么,film-lang 决定剪得对不对、可不可复现。

不做 NLE、不做视频生成模型、不做 LLM 编排、不内置 VLM。
film-lang 负责把素材以 agent 能"看"的形式交出(`look`),以及把一份可校验的 IR
确定性地编译成像素。

---

## 1. 执行模型

```
Film IR(时间线,agent 写)
      │
      ▼  编译
RenderGraph(节点图,执行表示)
      │
      ▼  拉取式求值:只为请求的帧分配内存
render(frames: Range<Frame>) -> impl Iterator<Item = Frame>
```

**一条求值路径,所有输出形态。**

| 形态 | 调用 |
|---|---|
| 成片 | `render(0..total)` @ 1.0× |
| 预览 contact sheet | `render(a..b)` @ 0.25× |
| 切点三帧对照 | `render(a-1..b+1)` @ 0.5× |
| 低分辨率 draft | `render(a..b)` @ 0.5× |

这不是约定,是架构上无法违反的事实(C13)。

---

## 2. 不可动摇的约束

| # | 约束 | 由什么强制 |
|---|---|---|
| **C1** | 时间单位是整数帧,不是浮点秒 | `ledger.rs` 只有整数路径;`Fps` 是精确有理数 |
| **C2** | IR 是 agent 与执行层之间唯一的契约 | IR 无字符串逃生舱;效果是封闭枚举 |
| **C3** | 同一 IR + 同一素材 + 同一 film-exec = 同一输出 | bitexact 编码标志 + 无浮点时间戳 |
| **C4** | 质量门用可计算指标 | `film-gate`,不依赖 LLM |
| **C5** | 零 key 可跑 | 只依赖本地 ffmpeg |
| **C6** | MIT | |
| **C7** | agent 审计友好优先于人机界面 | 每条命令 `--json`,`Issue{field, suggestion}` |
| **C8** | **转场消耗时间**:d 帧 dissolve 意味着重叠恰好 d 帧 | 校验器 + 带牙齿的回归测试 |
| **C11** | 帧序列编号完整性由 film-lang 保证 | `sequence.rs` |
| **C13** | 预览与成片走同一条代码路径 | 单一 `render()` 入口 |
| **C14** | 重采样质量由 film-lang 自负 | `colour/` + `geom/` 的解析解参考帧测试 |
| **C15** | 色度二次采样永不进入合成器 | 解码边界一次性转全色度,合成器只见 RGB |
| **C16** | 音频在 f64 采样域完成全部混合 | `audio/mix.rs`,编码前完成 |

**已作废**:C10(动画分段降级)、C12(靠分进程达常数内存)。新模型的峰值天然是 O(1)。

### 2.1 C12 的替代

峰值 = `O(层数 × 单帧)`。原因:拉取式求值,第 f 帧只有当前活跃的层存在。
与片长、镜数、关键帧数**完全无关**。一个 2400 关键帧的动画镜与一个静帧占用相同。

**实测(2026-10-07,Phase 2 落地)**

子进程渲染一部影片并读操作系统自己的高水位线(`PeakWorkingSet64` / `VmHWM`),
160×90 画布、ffmpeg 9.0.2:

| 片长 | 峰值工作集 |
|---|---|
| 200 帧 | **5.6 MB** |
| 3200 帧 | **5.6 MB**(多 0.1 MB) |

16 倍片长,内存差 0.1 MB。对照:旧渲染器在一部真实影片上实测 **7813 MB**,
且单个超长动画镜**无法分段**——切它就等于切镜头。

**测试形状是被实测改写的。** 去掉解码队列的界之后,峰值涨到 **297 MB(52 倍)**,
但**长短片的差值几乎没动**——无界队列是常数因子缓冲,不是每帧成本。
只看斜率的测试会放行这个回归。因此测试同时断言**斜率**(24 MB)
与**绝对上限**(64 MB),并把两个数字都打印出来。

读不到高水位线时 panic 而非返回 0:一个静默测不到东西的内存测试,比没有内存测试更糟。

---

## 3. 工作色彩空间

**声明在 IR 里,不是环境变量。** 否则同一份 IR 在两台机器上渲出不同像素,C3 即破。

```jsonc
{
  "colour": {
    "working_space": "linear",   // linear | gamma_srgb
    "transfer": "bt709",         // 输出传输函数
    "primaries": "bt709"
  }
}
```

| 值 | 语义 |
|---|---|
| `linear` | 线性光,scene-referred。混合数学正确 |
| `gamma_srgb` | gamma 编码。dissolve 会比两端都暗(结构性缺陷,保留是因为有人要它) |

**默认 `linear`。** 这是 Resolve / Fusion / ACES 的做法。

无论哪种,合成器内部**只存在一种色彩空间**。`gamma_srgb` 意味着"从伽马空间读入、
在伽马空间混合、写出前再编码回去"——它不引入第二种内部空间。

---

## 4. IR 形态

**时间线优先 + 有类型的节点逃生舱。** 现代 NLE 的做法(Premiere Lumetri / Resolve Fusion clip)。

```jsonc
{
  "tracks": [ { "id": "V1", "kind": "video", "order": 0, "clips": [...] } ],
  "clip": {
    "id": "c1", "asset": "a1", "src_in": 0, "src_out": 48, "at": 0,
    "opacity": 1.0,
    "blend": "normal",                              // 15 种,见 blend.rs
    "grade": {                                     // 可选,六个旋钮
      "exposure":   { "value": 0.0 },              //   或 { "curve": {...} }
      "temperature": { "value": 5500 }
    },
    "pivot": { "x": 0.5, "y": 0.5 },                // 可选,归一化
    "filters": [ { "op": "motion", "x": {...}, "scale": {...} } ]
  }
}
```

- **时间线**是 agent 的创作契约,保留可审计的 diff(C2)。
- **`filters` 就是那个逃生舱**,而它是**封闭枚举**:`Filter` 的七个变体
  (`crop` / `scale` / `rotate` / `motion` / `color_adjust` / `volume` / `audio_fade`)
  是效果的全部词汇。没有接受任意 ffmpeg 滤镜字符串的口子——那会是一条
  穿过 C2 的洞。表达力的上限来自 `motion` 的曲线与 `grade` 的六个旋钮,
  不来自"什么都能塞"。
- **轨道有显式 `order`**,z序由它决定,不再是"选第一个视频轨"。

### 4.1 新增字段的裁决

| 字段 | 形状 | 中性值 | 校验 |
|---|---|---|---|
| `Track.order` | `usize`,`#[serde(default)]` | `0` | **E034** 视频轨之间不可重复——重复的 z序是一份没说清自己意思的文档 |
| `Clip.opacity` | `f64`,`#[serde(default = 1.0)]` | `1.0` | **E035** 必须在 `0..=1`。注意它与 join 权重是**两个**旋钮,后者相乘 |
| `Clip.blend` | `film_ir::BlendMode` | `normal` | — |
| `Clip.grade` | `Option<Grade>`,六个 `Knob`,每个 `{value \| curve}` | 缺省 | **E036** 同一旋钮不可同时给 value 和 curve;**E037** 不可与 `color_adjust` 滤镜重复命名同一参数;**E038** 色温必须在 CIE 日光轨迹范围内 |
| `Clip.pivot` | `Option<Pivot>`,归一化 `{x, y}` | 窗口中心 | **E039** 声明了 pivot 却没有缩放或旋转,是错误不是静默空转 |

**`BlendMode` 住在 `film-ir`。** 词汇属于线上格式,公式属于执行层:
`separable()` 仍是同一文件里的同一批函数体,只是从固有方法变成了 trait 方法
(外来类型上无法写固有 impl)。15 种混合模式的测试一行没动。

**`Property` 没有上 IR。** 它带游标、带 interval、带 rewind 计数、字段
`#[serde(skip)]`。那是执行状态,一份文档不该携带游标,JSON Schema 也不该描述它。
IR 给出声明式的「常量或曲线」,由 `film-exec` 翻译成 `Property`。

**`SCHEMA_VERSION` 是 `film-lang/3`。** 旧二进制读 `/3` 文档会静默忽略
未知字段、渲出不同影片、退出码 0——所以这次升版是承重的,不是装饰。
`crates/film-exec/tests/ir_surface.rs` 钉住了**改动前**的渲染摘要,
好让「中性情形逐字节未变」这句话是被证明的而不是被声称的。

---

## 5. crate 布局

```
crates/
  film-ir      IR 类型 + 校验 + schema
  film-media   probe / decode / sequence / detect
  film-exec    合成内核(本设计的实现)
  film-gate    确定性质量门
  film-cli     命令面
```

依赖方向:`cli -> {exec, gate, media} -> ir`。单向。

### 5.1 film-exec 内部

```
numeric.rs  纯数值内核(唯一所在):rational / even_pixel / timebase
colour/     色彩科学(唯一所在):transfer / matrix / range / resample
property.rs 单个可动画标量 + 游标(几何与分级共用同一个答案)
plan.rs     IR -> 渲染计划(层、z序、时序、几何、分级、join、字幕、音频床)
schedule.rs 帧 -> 活跃层集(事件驱动,O(1) 摊还)
ledger.rs   精确整数时间算术
geom.rs     仿射、pivot、footprint/preimage、逐行光栅
grade.rs    六参数分级:brightness/contrast/saturation/gamma/exposure/temperature
blend.rs    15 种可分离混合模式
audio/      mix / loudness(EBU R128) / automation / stretch(WSOLA) / codec
captions/   mod(编译为 cues)+ rasteriser(用 ffmpeg ass 滤镜光栅化)
decode.rs   解码子进程 + 背压
encode.rs   编码子进程
sequence.rs 帧序列洞检测(在任何子进程启动前)
parallel.rs 按行带分割,compositor 与 encoder 共用同一套分带
render.rs   主循环
preview.rs  预览四形态
```

**注意本表与实现的偏差是刻意被记录的。** 原设计列了 `graph.rs` 与
`captions.rs` 两个文件,并且写 `stretch(rubato)`。三者都不成立:
没有独立的节点图类型(计划本身就是执行表示),字幕拆成了编译与光栅化两半,
而 `rubato` 是**重采样**库不是**变速**库——SPEC 早年的措辞才是错的那个,
自研 WSOLA 才是对的。见 `docs/decisions/0003-audio-in-the-f64-sample-domain.md`。

---

## 6. 复杂度契约

| 操作 | 复杂度 | 机制 |
|---|---|---|
| 求第 f 帧的活跃层集合 | **O(1) 摊还** | 事件驱动游标,事件表按起始帧排序 |
| 曲线求值(`linear` / `discrete`) | **O(1) 摊还** | 帧单调前进,游标不回退 |
| 曲线求值(`b_spline`) | **O(键数)** | 见下 |
| 找 asset | **O(1)** | 建索引,不线性扫 |
| 峰值内存 | **O(层数)** | 拉取式 |

**`b_spline` 尚未游标化,这一条是已知缺口不是设计。** 原因具体:`Curve::evaluate`
在 B-spline 路径上先做区间搜索,而该搜索只喂给一个"重复键"守卫
(`k1.at == k0.at`),对通过 E028 校验的键不可能触发;Cox-de Boor 基函数本身是
`film-ir` 私有的。`film-exec` 在此处老实退回 `Curve::evaluate`,不假装做到 O(1)。
要真正游标化,`film-ir` 需要公开样条求值——属于后续 IR 升级的范围。

一旦公开,这张表应该重新验证,而不是假定。

---

## 7. 文档系统

| 位置 | 内容 | 原则 |
|---|---|---|
| 本文 | 设计契约 | 每条不变量**指名强制它的测试** |
| `docs/decisions/` | ADR,带驱动它的实测 | 「我们从不要求 FFmpeg 逐帧求值几何」+ 探针表 |
| `crates/*/tests/` | 不变量的真实住所 | 文档引用测试,测试不引用文档 |

**散文化的不变量没有价值。** 散文说"必须帧精确",测试才算数。

### 7.0 ADR 索引

| # | 决策 | 驱动它的实测 |
|---|---|---|
| [0001](../docs/decisions/0001-self-written-compositor.md) | 画面由我们合成,FFmpeg 不求值几何 | `scale` 里 `n` 与 `t` 都冻结;image2 空洞静默截断,退出码 0 |
| [0002](../docs/decisions/0002-pull-based-constant-memory.md) | 拉取式内核,内存与片长无关 | 旧路径 7813 MB;200 帧与 3200 帧都是 5.6 MB |
| [0003](../docs/decisions/0003-audio-in-the-f64-sample-domain.md) | 音频在 f64 采样域混音 | `amix` 归一化造成 +37.9 dB 斜坡;11 ms 漂移 → 0 样本 |
| [0004](../docs/decisions/0004-ffmpeg-as-codec.md) | FFmpeg 只做编解码与色彩转换 | 格式重协商静默丢 alpha;`auto` siting 不可依赖 |
| [0005](../docs/decisions/0005-libass-rasterises-captions.md) | libass 光栅化,合成仍归我们 | libass 静态链入无法 FFI;三个选项各自静默丢字幕 |
| [0006](../docs/decisions/0006-source-colour-is-stated-in-the-document.md) | 素材色彩要么在文档里声明,要么被点名为猜测 | 一个 `compile_with` 参数表达不了 SD 插片接 HD 母版 |

**每条实测都指向一份 ADR,而不是停在本文里。** 只活在提交信息里的探针结果,
在跑它的人离开之后就不存在了。

### 7.1 必须从旧文档抢救的实测数据

这些是用痛苦换来的,已全部转入 `docs/decisions/`;此处只留索引。

| 数据 | ADR |
|---|---|
| `peak ≈ 300MB + 5MB × chains`;预算施加在虚构链数上,错了 3 倍 | 0002 |
| 200 帧 5.6 MB = 3200 帧 5.6 MB;旧渲染器真实影片 7813 MB | 0002 |
| 去掉队列界后 297 MB(52×)而长短片差值不动 → 内存测试必须同时断言斜率与上限 | 0002 |
| `scale` 表达式里 `n` / `t` 全冻结;嵌套 98 层、平铺 ~110 节点、无 `smoothstep` | 0001 |
| `sendcmd` 偏移无规律,退出码 0,文件合法 | 0001 |
| image2 遇编号空洞静默截断(19 文件 → 10 帧,退出码 0) | 0001 |
| push-in 必须 crop:1.0→1.5 条纹从 160 变 200 | 0001 |
| 92,818 字符撞上 `CreateProcess` 32K;时间线 sheet 因此走 `-filter_complex<file>` | 0001 |
| `amix normalize=0` 修掉 +37.9 dB 的四组对照(258 s 片、19 床) | 0003 |
| 158 个 JPEG 顶着 `.png` 名字进解码器 | 0004 |
| libass 主色 alpha 不可观测(`&H00`/`&H7F`/`&HFF` 亮像素 1255/1255/1180) | 0005 |
| ffmpeg `ass` 滤镜三个承重选项:`format=rgba` 在输入图内、`alpha=1`、路径冒号转义 | 0005 |
| BT.240 的合成器系数不是 BT.709 的别名:按 Kr 0.240 / Kb 0.110 推导,红通道往返失败当场暴露了先前六个编造的数字 | 0006 |

**仍然只存在于代码注释里、没有 ADR 的已知缺陷**(合并前必须带走):
`numeric::atempo_stages` 在 `speed <= 0` 不终止(其 doc 公开承认)。
(原第二条「`SourceColour::DEFAULT` 是声明式猜测」已随 §8.6 关闭。)

---

## 8. 缺陷台账

每条**指名强制它的测试**(SPEC §7)。"已修"必须有测试名,否则按未修计。

### 8.1 新内核天然修掉的

| 缺陷 | 强制它的测试 |
|---|---|
| `Motion.x` / `Motion.y` 接了链但什么都不做,退出码 0 | `tests/motion.rs::a_pan_moves_the_picture_in_a_real_render` |
| 静态与动画变换合成顺序不统一 | `tests/motion.rs::the_grade_order_is_the_one_that_is_stated` |
| 静态 `Rotate` 不发输出尺寸,FFmpeg 填角 | `tests/geometry.rs`(显式输出尺寸与空角不绘制) |
| `Speed::mean()` 梯形估算,变速镜长度全是近似 | `tests/ledger.rs`(精确整数积分) |
| `av_drift` 用 `output.fps` 而其余门用 `meta.fps` | 单一时间来源,`src/encode.rs` |

### 8.2 已修(已合入 `rewrite/frame-compositor`)

| 缺陷 | 强制它的测试 |
|---|---|
| W003 缺 `field` | `crates/film-ir/tests/schema_conventions.rs` + `validate.rs` |
| E033 的 `field` 格式不一致(点分隔 vs 方括号) | 同上 |
| schema conventions 块手工维护 | 从 `Interp::ALL` / `Timebase::ALL` / `Transition::all()` / `Filter::all()` 派生,漏一个变体即编译错误 |
| 区间渲染让门的时间码静默全错 | `crates/film-gate/tests/gate_window.rs`:窗口 `12..60` 在 `frame_origin = Frame(12)` 下报 24,`Frame(0)` 下报 12,**平移量正好等于原点** |
| `cut_pop` 用时间线帧去 seek 窗口文件 | 同上:窗口起于 36 时,`Frame(36)` 只查 36 与 48,`Frame(0)` 查 35/36/48 |
| `caption_gate` 报告窗口外的字幕 | 同上:cue `0..24` 在 `frame_origin = Frame(24)` 下不再出现 |
| `Profile.target_lufs` 是死字段,换 profile 不改响度判定 | `crates/film-gate/tests/loudness_targets.rs`:文档目标与平台目标分别可辨 |
| 响度门指向不存在的 `--tolerance` | `every_fix_names_a_command_that_exists`;改为 `clip filter <id> --op audio_fade_out --value` |
| 质量门阈值完全不可配置 | `crates/film-gate/tests/gate_config.rs`;`config.rs` 未知键报错,取值域有限且非负 |
| 渲染失败与工具缺失在 `stage` 上无法分辨 | 渲染失败带 `stage: "run:render"` |
| 报告不说自己被什么阈值判过 | `GateLimits` 进 JSON payload |
| 变速镜的总长没有测试钉住 | `tests/ledger.rs::a_speeding_clip_declares_the_scaled_length_and_the_total_follows_it`(变异验证:改用未缩放长度时,其余 14 条仍绿) |
| 交付边界不声明输出像素格式 | `tests/codec_args.rs::the_write_boundary_conforms_the_delivery_to_4_2_0`(变异验证:删掉 `format=yuv420p` 时,其余 13 条仍绿) |
| 静音判定逐床做而非对整条混音 | `tests/audio_mix.rs::the_silence_decision_is_over_the_whole_mix_and_not_over_each_bed` |
| ASS 文档不声明画布 `PlayResX/Y`,libass 退回 384×288 | `tests/captions.rs::the_document_declares_the_canvas_as_its_play_resolution` |

### 8.3 已修:IR 写作面

| 缺陷 | 强制它的测试 |
|---|---|
| `Track` 无 `order`,z序由数组位置推导 | `crates/film-ir/tests/authoring_surface.rs`;`crates/film-exec/tests/ir_surface.rs` 用**渲染摘要**证明交换两轨会交换合成结果,并反证「栈序不是按 track id 排的」 |
| IR 无法指名 `opacity` / `blend` | 同上。执行侧 `plan::Layer` 本来就有这两个字段,IR 只是够不着 |
| 曝光与色温无法由 JSON 指名(只有四个原始旋钮在 `color_adjust` 里) | `authoring_surface.rs`,含 E037(不可与 `color_adjust` 重复命名同一参数)与 E038(色温越界) |
| 六个分级旋钮全部无法做动画 | `Knob = {value \| curve}`,与 `Clip.speed` 的标量+曲线先例同形 |
| `transform` 无 pivot | E039:**声明了 pivot 却没有缩放或旋转是错误**,不是静默空转 |
| `Motion::curves()` 与类型脱节 → 属性逃过校验且 issue 无字段名 | `crates/film-ir/tests/motion_curves.rs`,期望集**从生成的 schema 派生**而非手写;突变验证:从 `curves()` 删一条即变红,并报 `expected E028, got 0: no issues`——正是那个静默逃逸 |
| 旧的 `plan` / `render` 命令删除后,新增轨道的 `order` 无处可依 | `track add` 追加在当前最高 `order` 之后,而不是 0 |

### 8.4 未决:`Drawn::bbox` 与覆盖掩码

退役 `film-render` 时发现,`film-exec` 侧确认了根因,证据记在
`crates/film-exec/src/geom.rs` 的 `Placement::bbox` 文档上。

**现象**:4×2 画面放进 8×4 画布、缩放 1.0,`bbox` 报 `{x:2, y:1, w:4, h:2}`(正确居中),
而实际写入的掩码是 `rows 0..1 columns 1..3`,画面被画在**角上**。

**根因**:`bbox` 把**缩放后的内容**在画布上居中,而 `Placement::preimage` 以
**pivot** 为锚缩放,并把 pivot 自身的源坐标当作它的画布坐标。两者相差
`(1 - s) * pivot`——在 `s = 1` 且画面等于画布时正好是 0,所以树里几乎每一个
几何 fixture 都看不见它。`region` 上那一像素 halo 不是成因,它是有意的。

**为什么没有顺手改掉**:两个模型的分歧不是笔误。`numeric::Finish` 说小于画布的
画面应当居中(那是 bbox 模型),而 `tests/geometry.rs` 在同一批测试体里钉着
另一个。改哪边都会移动五条**刻意推导**出来的期望值,并影响 push-in 配方。
已加 `crates/film-exec/tests/geom_coverage.rs`,只钉无争议的部分:`region`
确实包住被写入的像素、计数与 run 一致、控制组(画面等于画布)仍等于它的 box。

**裁决与落地(已裁决:居中)**:采纳 `bbox` 模型。落地的形态不是「把 pivot 的像
锚到 box 中心」——那版只在默认 pivot 下满足裁决,且对具名 pivot 会把 400 宽画面放到
`200..1000` 而 box 仍报 `-200..600`,`region` 由 box 导出,画循环在第 600 列停止,
**静默裁掉右侧 40%**。最终形态是:**pivot 是变换的不动点,钉在画布中心加 pan;
box 由内容反推**。

```
left = round(centre.x - pivot.x * scale.x)                   // 缩放,无旋转
left = centred_offset(canvas.0, bbox_width) + round(pan.x)   // 旋转
```

默认 pivot(内容自身中心)给出 `centred_offset`,于是画面居中——**居中是「没特别说」
的结果,不是压过你所说之人的规则**;具名 pivot 则移动内容,且 box 跟着移动。

`centre` 是字段而非从 `bbox` 反算:box 是整数矩形,锚在它上面会把每个 pan 量化到整
输出像素,`a_half_pixel_pan_lands_between_two_pixels` 从 0.0625 掉到 0.0。

**落地时挖出的两个真缺陷**(不在原表里):

| 缺陷 | 强制它的测试 |
|---|---|
| `Sampler` 用窗口宽当平面行步长,而平面按**整幅画面**分配与填充 → 窗口窄于画面时每个采样都读错行。`sample` 与 `sample_rgb` 各有一份拷贝,双线性快路径与通用路径因此长期不一致 | `a_crop_window_is_the_first_thing_that_happens`;提取成唯一的 `Sampler::row` |
| `the_composition_order_is_crop_then_rotate` 的 fixture 点亮了 `(0,1)` 而注释写 `(3,1)`(`4 * 3` 在 4 宽画面上是第 1 行首像素)。它与上面的步长缺陷**互相掩盖**:步长错让 `(1,1)` 读错行而漏掉第二个亮点,fixture 错让断言两种写法都过 | 同上,改用按坐标点亮的 `light()` 后,正确代码 + 正确 fixture 得 `[(0,1)]`,即测试一直断言的值 |

`bbox` 与覆盖掩码在任何缩放下都**不可互换**:box 被 `even_pixel` 偶数化(6×3 内容报
6×2),且是整数的(半像素 pan 让内容落在两列之间)。每个缩放都成立的不变量是**对称性**,
不是「掩码 == box」。

### 8.5 仍未修(必须带走)

| 缺陷 | 为什么没修 |
|---|---|
| ~~素材色彩属性不在 IR~~ **已修** | 见 §8.6 |
| `numeric::atempo_stages` 在 `speed <= 0` 不终止 | E029 已要求 `speed_curve` 每键 > 0,validate 后不可达;但它现在是 `film-exec` 的公开 API |
| libass 无视字幕主色的 alpha 字节(`#FFFFFF00` == `#FFFFFFFF`) | libass 行为,绕它就得让字幕对自己的样式撒谎;已报告,见 ADR 0005 |
| `look draft` 标 `"gateable": false` 但无人强制 | `gate` 是独立调用,两者之间无状态传递;做跨调用状态是更大的设计问题,不在本轮 |
| `Transform::place` 里「窗口不含任何像素则返回 `None`」的零尺寸早退无测试 | 变异验证发现:跳过它,30 条测试无一变红。但它当前**不可达**——`numeric::even_pixel` 最小返回 2,窗口宽高不会为 0。属于未测而非测错 |

### 8.6 素材色彩属性已在 IR(已修)

`SourceColour` 从 `film-exec` 移入 `film-ir`,`MediaInfo::colour` 携带它。
`SCHEMA_VERSION` → `film-lang/4`。

**为什么类型要搬家**:只要它住在 `film-exec` 且只是 `Plan::compile_with` 的一个
参数,「一份片子里的每个素材都被读成同一个信念」就**无法表达**,而不只是不安全。
SD 插片接 HD 母版是常规剪辑,而一个参数表达不了它。

**三个刻意的选择**:

1. **`Option`,不是带 serde 默认的字段。** 未声明 = 键根本不出现在 JSON 里。
   否则下一个读者分不清「声明过」和「默认值」——而这正是这个字段要消除的
   那种不可见性。强制它的测试:`an_asset_that_declares_no_colour_writes_no_colour_key`。
2. **探测要么给全,要么不给。** 只报 `color_space` 而不报 range 的流不是「知道一半」,
   是有人填了一个字段其余留默认。补全它就是合成器替作者猜。
   强制它的测试:`a_partially_described_stream_declares_nothing`。
3. **只带三项,不带 `primaries` / `transfer`。** 合成器做的是 YUV↔线性工作光的转换,
   它需要的是 matrix / range / siting;primaries 与 transfer 是**外观**变换的性质,
   本合成器不做那个变换。带上它们等于声称会遵守它们。
   强制它的测试:`the_colour_enums_are_closed_at_exactly_the_three_the_compositor_honours`。

**BT.240 是真的矩阵,不是 BT.709 的别名**。IR 能写 `smpte240`,而把它映射到
BT.709 会让一个真的 BT.240 素材解码成另一个颜色、plan 还报告着作者要的 matrix。
所以 `film_exec::colour::YuvMatrix::Bt240` 按 Kr 0.240 / Kb 0.110 推导了自己的系数
(`2(1-Kr)`、`2(1-Kb)`、`-0.5K/(1-Kother)`,与另外两个同式)。
ffmpeg 的 `in_color_matrix` 不接受裸 `smpte240m`,故用 `fcc`;
**plan report 打印声明名而非 ffmpeg 名**,所以这个替换看得见。

**fallback 仍存在,但被命名**。解码总得相信点什么,所以空缺仍读作
`SourceColour::DEFAULT`;不同之处是 `Layer::colour_is_declared` 把它与声明分开,
且每个空缺素材在 `Plan::notes` 里**按 id 点名一次**(`O(assets)`,不是每 clip 一次)。

### 8.7 SPEC 自身的一条已作废条目

原表列了「`stage` 缺 `plan:`」。**该条不再成立**:CLI 重接时独立的 `plan` 与
`render` 命令已被删除,`run --plan-only` 取代了前者。没有 `plan` 命令,就没有
需要标记的 `plan:` 阶段。`run:check` / `run:render` / `run:gate` 三个阶段构成
当前的完整词汇表,记录在 `crates/film-cli/src/out.rs` 的 `stage()` 上。

---

## 9. 实施阶段

| Phase | 内容 | 验收 |
|---|---|---|
| 0 | 抽出数值内核(纯抽取,零行为变更) | `cargo test` 全绿,输出不变 |
| 1 | `colour/` + `geom/`,解析解参考帧套件 | **硬闸门:测试有牙齿** |
| 2 | `plan` + `graph` + `schedule` + `ledger` + 解码/编码 | 峰值与片长无关(实测) |
| 3 | 混合与转场 | C8 带牙齿 |
| 4 | 仿射、动画、色彩分级 | 平移真的生效 |
| 5 | 音频全做 | 响度门通过 |
| 6 | 字幕 | 样式真的生效 |
| 7 | 预览四形态 + `frame_origin` | 预览 < 1 秒,同帧逐字节一致 |
| 8 | 门接线、阈值可配置、删旧路径 | 旧 crate 不存在 |

Phase 1 不通过,整个重写不成立。它验证的是本项目唯一无法用旧测量兜底的东西。
