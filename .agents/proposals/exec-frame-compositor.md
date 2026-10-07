# 自研帧级合成器,替换 FFmpeg filtergraph 执行模型

> 状态:待批准。重写计划,尚未实现任何代码。
>
> 上位决策(2026-10-07,whiting):
> 1. **不做与旧结果的差值验证**。旧渲染路径直接抛弃,不作为 oracle。
> 2. 旧 `film-render` 在重写分支上删除;`master` 不动,重写期间仍可交付。
> 3. 音频全做:f64 采样域混音 + EBU R128 + rubato 保音高变速 + 时变增益自动化。
> 4. 预览四形态全做:时间线 contact sheet / 切点三帧对照 / 低分辨率 draft / 纯 IR 投影。
>
> 本文已并入三份只读探查(film-render 路径 / film-ir 接口 / CLI-gate-media 契约)的结论。
> 凡标注 **[探查]** 的段落有 `file:line` 支撑。

---

## 0. 一句话

把执行模型从「编译成 filtergraph 字符串交给 FFmpeg」换成「渲染计划交给自研 Rust 合成器,
FFmpeg 降为编解码子进程」。三个问题同时消失,且不牺牲编码器能力。

---

## 1. 结论:三个问题同一根因

现在的模型:

```
IR ──编译──> filter_complex 字符串 ──交给──> FFmpeg 执行引擎
                                                  (帧池分配 / 表达式求值 / 调度都在这)
```

| 症状 | 机制 | 证据 |
|---|---|---|
| 内存线性增长 | FFmpeg 在**建图时**给每条 filter link 开帧池,峰值 O(链数),链数 ∝ span 数 | 实测 `peak ≈ 300MB + 5MB × chains`;`sub8.film` 单进程 **7813 MB** |
| CLI 受限 | Windows argv 32K(实测撞到 92,818 字符)、表达式嵌套 98 层、平铺节点 ~110、无 `smoothstep`、`sendcmd` 不帧精确 | **[探查]** `graph.rs:1876-1894`;`-filter_complex_script` 在 ffmpeg 9 已删除,故改用 `-/filter_complex <file>` |
| agent 无法预览 | `look` 五个子命令全部只按 asset id 解析文件,**没有任何代码路径能读时间线** | **[探查]** `cmd.rs:2137/2188/2208/2231/2257` 五处 `f.asset(&id)`,无一处读 `film.tracks` 或 `Clip` |

第三条最致命:想看结果只能 `run` 整片(contest 片实测 **56 秒**)。handoff 里 13 个 Python
脚本全是绕开这个缺失的手工旁路。

---

## 2. 换了什么

```
IR ──编译──> 帧级渲染计划(纯数据结构)
                  │
                  ├──> 解码:FFmpeg 子进程 → rawvideo 管道(只解码)
                  ├──> 合成:Rust,一次一帧(几何 / 混合 / 字幕)
                  └──> 编码:rawvideo → FFmpeg 子进程(只编码)
```

**编码器能力完全保留** —— QSV / NVENC / AMF 仍是 FFmpeg 子进程,`doctor` 的实测可用性探测
(`encoder.rs:176-196`)原样保留,编码器质量参数族(`quality_args`,`graph.rs:1952-1972`)
原样保留。

### 2.1 内存契约(取代 C12)

峰值 **O(1)**:一个活动的片段一个解码进程,顺序消费,画布常驻。
与片长 / 镜数 / 关键帧数**完全无关**。

以下概念**整体消失,无需迁移**:

`chains_per_pass` / `filter_chains` / `predicted_peak_mb` / `PEAK_BUDGET_MB` /
`FILM_LANG_PEAK_BUDGET_MB` / `build_passes` 二分切分 / `join_passes` /
`tail_given_up` / `Pass` / 两条接缝告警 / `filter_complex` 脚本文件 /
`escaped_filter_path` / argv 长度规避。

**[探查]** `graph.rs:2133-2150` 的注释记录了这个预算的历史:上一版拟合是 `750MB + 13MB/链`,
取自本 crate 已不再产出的图形状,**错了 3 倍**;预算施加在 `2 + 2×(spans-1)` 这个虚构数字上,
而真实图里那个 pass 有 **1540 个 filter 实例**却自称 264 链。整个「按链数设预算」的思路
是在对一个自己控制不了的执行模型做资源管理。自研合成器让这个问题从根上不存在。

### 2.2 随执行模型一起作废的 SPEC 条款

| 条款 | 处置 |
|---|---|
| **C10**(动画降级成整数帧分段 trim) | **作废**。新模型每帧直接 `Curve::evaluate`,不存在降级 |
| **C12**(峰值常数靠分进程) | **重写**为:峰值天然 O(1),无需分段 |
| SPEC §4.5 整节(表达式上限实测) | 移入历史文档。**实测结论本身必须保留**(见 §6 R1) |
| SPEC §5.4 整节(接缝代价披露) | 删除。接缝不存在 |

### 2.3 新增约束

| # | 约束 | 理由 |
|---|---|---|
| **C13** | **预览与成片走同一条代码路径** | 预览 = 同一渲染循环取更小的帧窗口与更小的缩放 |
| **C14** | **重采样质量由 film-lang 自负** | 失去 FFmpeg scaler 的交叉验证,必须自建参考帧套件 |
| **C15** | **内部以 RGB f32 平面运算,只在编码边界转 YUV** | 几何数学只在一种色彩空间里发生(见 §3.1 的前置条件) |
| **C16** | **音频在 f64 采样域完成全部混合** | 混音 / 变速 / 增益 / 响度在编码前全部完成 |

---

## 3. 探查推翻的四点

这一节是本提案最重要的地方。四条都是只看 SPEC 和 README 得不出的结论。

### 3.1 素材的色彩属性**完全不在 IR 里** —— 这是硬阻塞

**[探查]** `MediaInfo`(`model.rs:50-76`)只有 `duration / kind / width / height / fps /
video_codec / pix_fmt / has_audio / audio_codec / audio_channels / sample_rate / size_bytes`。

**没有 `color_range`、`color_space`、`matrix`、`primaries`、`transfer`。**
全仓库 grep 这五个名字,零命中。数据在 ffprobe 的 wire 上(`probe.rs:13-34` 拿的是完整
`-show_streams` JSON),只是没映射进 IR。

**后果:C15 无法落地。** 没有 matrix(BT.709 还是 BT.601)和 range(limited 还是 full),
YUV→RGB 的换算矩阵就是猜的。而 limited/full 搞错会让整片**偏色半个亮度阶**,
`black_frame` 门(判据是"绝对零",`pix_th=0.001`)会跟着整个失准。

**必须先做**:IR 新增色彩字段,`probe.rs` 填,`film-exec` 消费。这是 IR 改动,不是 film-media 改动。

### 3.2 预览会**静默**让质量门的时间码全错 —— 最隐蔽的破坏

**[探查]** `span_findings`(`gates.rs:285`)把检测器报的秒数映射回时间线帧:

```rust
Frame(fps.seconds_to_frames(s.start))
```

它假设 **输出帧 0 == 时间线帧 0**。

预览渲染的是 `[a, b)` 区间。区间渲染出来的文件,黑帧 / 冻结帧的每一处 finding
都会报在**错误的时间码**上,而且**看起来完全正常**——数字合法、格式正确、退出码 0。

这正是 SPEC §4.7「工具报成功但活没干对」那一类,而且是新引入的。

**必须做**:质量门接受一个 `frame_origin`,`run` 传时间线起点,预览传区间起点。
`cut_points`(`contact.rs:335-350`)要同样按窗口重新推导。

### 3.3 `Motion.x` / `Motion.y` 现在是**接了链但什么都不做**的静默空转

**[探查]** `Motion` 有五个字段(`model.rs:294-313`):`x`、`y`、`scale`、`rotate`、`crop`。

`Motion::curves()`(`model.rs:342-367`)把 `"x"` 和 `"y"` 也登记进去,
`motion_plan`(`graph.rs:443-447`)因此**按它们的边界切 span** —— 每条 x/y 曲线都真实地
切出了 span、消耗了 filter chain。但 `motion_expression`(`graph.rs:751-842`)和
`motion_chain_expr`(`graph.rs:906-977`)**从头到尾没有读过这两个字段**。

校验器检查了曲线本身(E026/E027/E028),E032 禁止 Motion 与静态变换共存,
**但没有任何一条规则禁止一个平移**。

结果:一份要求动画平移的 IR 渲染出来**等同于没要求**,而且按满额付出逐帧分段的代价,
**退出码 0**。这是活的 C2 违反 —— 和 handoff 记录过的「per-caption 样式全失效」
(样式名硬编码 `Default`,`cmd.rs` 修掉了)和「音频轨被渲染器静默丢弃」同一类。

**自研合成器里 x/y 是两行平移代码,顺手就是修复。** 这是重写的一个具体收益,不只是等价迁移。

### 3.4 这不是 greenfield,是**抽取**

**[探查]** `graph.rs` 生产代码 ~2505 行(测试另计 2317 行)。拆分:

| 部分 | 行数 | 处置 |
|---|---|---|
| 真实领域逻辑 | **~1100–1300** | **存活**。span 降级与切表纪律(`graph.rs:425-505`、`626-689`、`999-1050`)、pass 分区与内存模型、尾部让帧(`1092-1123`)、规范化规则(`550-602`)、`sequence_input` 的校验逻辑、`captions.rs` 的全部语义 |
| 字符串装配 | **~600–800** | **不存活**。所有 `format!` 体、`assemble` 的 argv、`join_passes`、表达式死代码 |
| 今天的纯死重 | — | `Lowering::Expression` 及仅经它可达的部分;`animate::sample_on` / `keys_in` / `is_exact_in_span` 只被自己的测试用 |

**领域逻辑之所以是产品,是因为它在回答「每一帧拿到哪个数字」,而不是「FFmpeg 怎么写」。**
好消息。坏消息是这些逻辑当前**用 FFmpeg 散文表达**——fit/crop/pad 的选择、SAR 参数、
时基参数——所以移植 = 从滤镜散文里把数字**抠出来**,每抠一次就是一次差一位舍入的机会。

---

## 4. 顺带发现:本次重写范围内应当修掉的既有缺陷

AGENTS.md 要求「工作中发现的明显坏掉的东西在同一范围内修掉」。以下都在重写要碰的文件里:

| # | 缺陷 | 位置 | 严重度 |
|---|---|---|---|
| D1 | **W003 缺 `field`** —— 空隙告警从不设置 `field`,只把路径塞进 `suggestion` 文本。所有按 `field` 分支的消费方(SPEC 5.2)看到的是 `None` | `validate.rs:745-761` | 中 |
| D2 | **E033 的 `field` 格式不一致** —— 用点分隔 + asset id(`assets.{id}.media.duration`),其余全部用方括号索引(`tracks[{i}].clips[{j}]`)。一行里两个缺陷 | `validate.rs:786-819` | 中 |
| D3 | **`av_drift` 用 `film.output.fps`,其余门全用 `film.meta.fps`** —— 两者一旦独立设置,漂移量的单位就是错的 | `gates.rs:459` | 低(今天靠构造相等) |
| D4 | **响度门叫用户去设一个不存在的 `--tolerance`** | `gates.rs:436-437` | 中(agent 会照做然后失败) |
| D5 | **`Profile.target_lufs` 是死的** —— 六个 profile 都声明,没有门读它。改 `--profile` 不改变响度判定 | `profile.rs:39-80` | 中 |
| D6 | **静态变换在画布归一化之后应用且从不重新适配,动画版本却总是重新适配** —— 两条路径的合成顺序不统一,SPEC 没写 | `graph.rs:1524-1535` vs `962-975` | 高 |
| D7 | **静态 `Rotate` 不发 `ow`/`oh`/`fillcolor`** —— 任何非零旋转都保持画幅尺寸,FFmpeg 填角。是否视觉正确**未验证** | `graph.rs:285` | 中 |
| D8 | **`schema.rs` 的 conventions 块手工维护,无任何测试对照枚举** —— `transitions_implemented` / `animation` 字段列表都会随新增能力静默腐坏。唯一测试只断言八个 key **存在**,不断言它们**为真** | `schema.rs:23-70` | 高 |
| D9 | **质量门阈值完全不可配置** —— `pop_warn` / `pop_error` / `black_min_secs` / `freeze_min_secs` / `loudness_tolerance_lu` 五个数字只出现在 `gates.rs` 内部。无配置文件、无环境变量、无 IR 字段。handoff 的 62 个 freeze error 就是因为 `freeze_min_secs: 1.00` 改不了 | `gates.rs:87-114` | 高 |
| D10 | **`stage` 没有 `plan:` / `render:`** —— agent 无法区分「渲染时 FFmpeg 失败」与「门检测失败」,两者都是 `kind: external / stage: null` | `out.rs:49-54` | 中 |
| D11 | **`Speed::mean()` 是梯形估算**,于是变速 clip 的 `timeline_frames` / `total_frames` / 重叠检查**全是近似的** | `model.rs:384-413` | 中 |
| D12 | **三处 frames→seconds→frames 往返**,且 `Film::total_frames` 是 `Clip::timeline_frames` 的独立重写,会漂移 | `model.rs:131 / 544 / 723` | 中 |
| D13 | `RenderReport.filter_script` 报了一个 `render` 从未创建的文件 | `graph.rs:2503` vs `1896` | 低(随旧路径一起消失) |
| D14 | SPEC 5.1 说 `look` 有 `cuts` 子命令——不存在;`silence`/`loudness` 未记载。SPEC 说 `init` 已删,`project.rs:24` 仍在让用户用它 | `SPEC.md:243,245` vs `cmd.rs` | 低 |

---

## 5. 架构

### 5.1 crate 布局

```
crates/
  film-ir      保留 + 加法式扩展(§6.2)
  film-media   保留 + 补色彩字段(§3.1)
  film-exec    新。帧级渲染内核
  film-gate    保留 + frame_origin(§3.2)+ 阈值可配置(D9)
  film-cli     保留。run 走新路径;look 新增时间线形态;修 D1/D4/D10
  film-render  删除
```

依赖方向不变:`cli -> {exec, gate, media} -> ir`。

### 5.2 film-exec 模块

```
plan.rs       IR -> 渲染计划(纯数据,可序列化,可 --plan-only 导出)
timeline.rs   正向状态机:活动 clip 集合随帧推进
ledger.rs     帧账本:每帧的精确参数(长度/速率/变换),整数优先
colour.rs     YUV <-> RGB、limited/full、BT.709/601   <- 唯一色彩科学所在
geom.rs       仿射求值:平移 / 各向同性缩放 / 旋转 / crop 窗口
sample.rs     重采样核(放大 bilinear / 缩小 area,单一坐标映射代码)
blend.rs      dissolve / fade / opacity / blend mode
captions.rs   逐帧字幕合成
audio.rs      f64 采样域:混音 / 增益自动化 / 变速 / 响度
decode.rs     解码子进程与背压
encode.rs     编码子进程
render.rs     主循环
preview.rs    四形态预览(与 render 共用主循环)
```

`sample.rs` 遵守「统一反对特判」:一套坐标映射代码按缩放比选核,而不是放大一条路、缩小另一路。

---

## 6. 实施阶段

每阶段结束项目都能编译、能跑测试、能交付成片。

### Phase 0 · 抽出数值内核 **[纯抽取,零行为变更]**

**[探查建议,采纳]** 先把 `Finish::of_scaled` / `even_pixel` / `canvas` / `delay_millis` /
`atempo_chain` / `frame_timebase` 从 `graph.rs` 抽到一个不含 FFmpeg 的数值模块,
**用现有测试的既有期望钉住**。

理由:这是「差一位舍入就静默改变每一个像素」的部分,而且**不会**在重写时被重新推导。
抽取后 `cargo test` 必须全绿且输出不变。

顺带在这一阶段修 D11 / D12:clip 长度改为精确整数算术
`timeline = round(source_frames × film.num × asset.den / (asset.num × film.den × speed))`,
把 `f64` 往返从所有长度决策里拿掉,wire 格式与现有行为完全不变。

### Phase 1 · 色彩与重采样 **[硬闸门]**

**前置**:先做 §3.1 的 IR 色彩字段,否则 `colour.rs` 只能猜矩阵。

- `colour.rs`:YUV↔RGB,limited/full,BT.709/601
- `sample.rs`:bilinear / bicubic / area
- **参考帧测试套件,用解析解当 oracle,不用 FFmpeg 当 oracle:**
  - 2px 亮度棋盘 → area 核不产生 moiré
  - 单像素白点在黑底上 → 双线性边缘行为的精确期望
  - 水平/垂直色度阶跃 → **色度 siting 的精确期望**(MPEG-2 vs JPEG,本项目最大风险)
  - 线性渐变 → YUV 往返误差在声明阈值内

**测试必须有牙齿:故意注入一个 siting bug,测试必须变红。** 做不到就说明它测不出东西。

**Phase 1 不通过,整个重写不成立。这是唯一硬性前置。**

### Phase 2 · 帧账本与静态时间线

- `plan.rs` + `timeline.rs` + `ledger.rs`
- 解码子进程 + 有界通道背压;编码子进程
- 静态 clip 直通,硬切
- 顺带实现 `Motion.x`/`Motion.y` 平移(修 §3.3 的活缺陷)

验收:多段静态素材 → 成片;**实测峰值内存与片长无关**;解码管道在背压下不缓冲全片。

### Phase 3 · 转场

- dissolve / fade_to_black / fade_from_black,逐像素
- **C8 带牙齿的回归**:`240 + 240 - 24 = 456`,关掉修法必须变红

### Phase 4 · 几何与动画

- `geom.rs` + `sample.rs` 接入
- 曲线每帧 `Curve::evaluate`,三种 interp 语义**逐帧对齐现有实现**
- **统一静态与动画的合成顺序**(修 D6),并把顺序写进 SPEC
- push-in 必须 crop 溢出,**不得**用等比重新适配(恒等变换会精确抵消缩放)
- 旋转显式给输出尺寸与填充色(修 D7)

### Phase 5 · 音频

f64 采样域混音 → 时变增益自动化(ducking)→ EBU R128 → rubato 保音高变速。
顺带删掉 `amix normalize=0` 那个坑:混音是求和,不再按活跃输入数做除法。

### Phase 6 · 字幕

复用 `captions.rs` 的全部语义(样式表、alpha 反相、`BorderStyle 3` 规则、转义、时间码),
只换掉 ASS 文件格式这一层。libass 逐帧驱动。

### Phase 7 · 预览四形态 + 质量门对齐

- `look` 扩展到时间线:contact sheet / 切点三帧对照 / 低分辨率 draft / 纯 IR 投影
- **质量门 `frame_origin`**(修 §3.2);`cut_points` 按窗口重推导
- 修 D1 / D4 / D10

验收:**任意区间预览 < 1 秒**,且预览帧与成片同帧**逐字节一致**(C13)。

### Phase 8 · 质量门接线、阈值可配置、删旧

- 门对新产物运行;`GateOptions` 可配置(D9)
- `film-render` crate 删除
- `schema.rs` conventions 块改为**从枚举生成**,加真值断言(修 D8)
- SPEC C10/C12 重写、README 架构段更新
- `cargo test` 全绿

---

## 7. 验收标准

| # | 标准 | 怎么测 |
|---|---|---|
| A1 | 峰值内存与片长无关 | 100 镜 vs 500 镜,峰值差 < 20% |
| A2 | 单个超长动画 clip 不受关键帧数限制 | 2400 关键帧动画镜,峰值 < A1 的 1.5 倍 |
| A3 | 预览与成片一致 | 同帧分别走 preview 与 render,逐字节相同 |
| A4 | 预览快 | 任意区间 < 1 秒(1080p 源 / 24fps / 1 秒区间) |
| A5 | 转场消耗时间 | `240+240-24=456`,带牙齿 |
| A6 | 可复现 | 同一 IR 渲两次,输出哈希一致 |
| A7 | 曲线语义不变 | 三种 interp 逐帧值与现有 `Curve::evaluate` 一致 |
| A8 | 平移真的生效 | x/y 曲线渲染出可见位移(现有实现做不到,见 §3.3) |
| A9 | 区间渲染的门时间码正确 | 渲染 `[a,b)`,门的 finding 报在 `a + 相对帧` |
| A10 | 旧路径已删 | `crates/film-render` 不存在,`cargo build` 通过 |

---

## 8. 风险登记

| # | 风险 | 影响 | 缓解 |
|---|---|---|---|
| **R1** | **失去 FFmpeg scaler 交叉验证** | **最高** | Phase 1 用**解析解**当 oracle,不用 FFmpeg。测试必须能抓错(注入 bug 必须变红) |
| **R2** | **色度二次采样 siting**(MPEG-2 vs JPEG) | **最高** | C15 内部只做 RGB;`colour.rs` 单点实现;Phase 1 的阶跃测试专门盯这个 |
| **R3** | 色彩属性不在 IR(§3.1) | **高** | Phase 1 前置补齐,否则只能猜矩阵 |
| **R4** | 区间渲染让门的时间码静默全错(§3.2) | **高** | Phase 7 的 `frame_origin`;A9 专门验收 |
| **R5** | `rubato` 变速与画面对齐 | 中 | Phase 5,先测漂移再接主循环 |
| **R6** | 字幕逐帧合成性能 | 中 | 缓存静态字幕窗口,只有跨帧变化的才重绘 |
| **R7** | 解码管道背压与 seek 开销 | 中 | 每素材一个常驻解码进程顺序消费;重复引用时重启管道 |
| **R8** | 从滤镜散文抠数字时的舍入偏差 | 中 | Phase 0 的存在就是为了这个:先抽出来,再谈其它 |
| **R9** | 新旧画面**不**一致 | 已接受 | 上位决策:不做与旧结果的差值验证 |

---

## 9. 需要 superior 裁决的三件事

这三件都是语义裁决,不是工程判断,且都会改变后续代码的形状。

### Q1 · `SCHEMA_VERSION` 是否升到 `film-lang/2`

**[探查]** `SCHEMA_VERSION` 固定 `"film-lang/1"`(`model.rs:12`),E001(`validate.rs:254-265`)
见到别的值直接拒。新增字段全部带 `#[serde(default)]` 时**旧文件照读**,所以技术上不必升。

- **升 /2**:迁移信号唯一且诚实;代价是每一个现存 `.film` 和 `a_well_formed_film_passes`
  一起失效,contest 片要迁移。
- **不升**:`/1` 静默同时意味着「主版本」和「向后兼容扩展」,语义变模糊。

**倾向升 /2**,因为版本号是系统里唯一的迁移信号,让它撒谎的代价会在第三次扩展时显现。

### Q2 · 仿射变换是**取代**还是**补充** `Motion`,E032 是否放松

**[探查]** `Motion` 现在是**五个独立标量曲线**(`x`/`y`/单个各向同性 `scale`/`rotate`/`crop`),
不是 2×3 矩阵:没有各向异性缩放、没有斜切、没有声明的旋转中心,**连合成顺序都没声明**。

一个真正的仿射需要 6 自由度 + 显式原点,必须新增类型。问题是它与 `Motion` 的关系:

- **补充**(`Motion` 加 `matrix: Option<Affine>`):现有动画文档逐像素不变,C3 安全。
  但 `matrix` 与 `Motion.crop` 不交换,需要一条新的互斥规则(不是 E032 复用)。
- **取代**:IR 更干净,但每一个现有动画文档的画面都会变,等于放弃 C3。

E032 今天禁止 `Motion` 与静态 `Crop`/`Scale`/`Rotate` 共存,理由是「它们会按什么顺序合成是猜测
而不是决定」(`model.rs:290-293`)。有了矩阵,顺序变成**可定义的**,E032 可以从「禁止」
变成「已定义顺序」。

**倾向:补充 + E032 改为定义顺序**,并把合成顺序写进 SPEC(顺带修 D6)。

### Q3 · opacity / blend mode 需要先有**合成模型**吗

**[探查]** IR 里 `opacity` 和 `blend` 零命中。今天一个影片是若干 `TrackKind::Video` 轨,
**没有 z 序、没有基底层、没有合成规则**;SPEC §7 明确把多轨叠加排除在 v0.1 之外,
E023 还主动禁止同轨重叠。

所以只加 `Filter::Opacity` 会造出一个**降低到任何输出都看不见的东西**的滤镜 ——
正是 handoff 记录过两次的「契约里有、成品零影响」缺陷族。

- **先做合成模型**(哪些轨是基底、上层如何叠、什么 z 序):范围显著变大,但 opacity /
  blend mode / 画中画 才真正有意义。
- **本轮不做**,先交 C13 预览 + 三问题解决:范围可控,opacity 作为 v2 议题。

**倾向本轮不做**,把它记成明确的后续项,而不是悄悄塞一个不生效的字段进去。

---

## 10. 附:与上位决策的关系

上位决策 1「不做与旧结果的差值验证」与 Phase 0「用现有测试的既有期望钉住抽取出的数值函数」
**不冲突**:后者是把代码搬到新位置并锁住它当前的行为,不是拿 FFmpeg 的像素当 oracle。
R9 已把「不要求逐字节一致」记为已接受。

上位决策 2「旧路径直接删」在 git 层面零成本:删除只发生在 `./.worktrees/` 的特性分支,
`master` 上的 `film-render` 一个字节不动。