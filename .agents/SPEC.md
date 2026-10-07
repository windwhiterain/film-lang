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

**时间线优先 + 节点图逃生舱。** 现代 NLE 的做法(Premiere Lumetri / Resolve Fusion clip)。

```jsonc
{
  "tracks": [ { "kind": "video", "order": 0, "clips": [...] } ],
  "clip": {
    "id": "c1", "asset": "a1", "src_in": 0, "src_out": 48, "at": 0,
    "transform": { "matrix": [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], "pivot": [0.5, 0.5] },
    "grade": { "exposure": { "at": 0, "value": 0.0 }, "temperature": 5500 },
    "opacity": 1.0,
    "blend": "normal",
    "graph": { /* 可选:逃生舱节点子图 */ }
  }
}
```

- **时间线**是 agent 的创作契约,保留可审计的 diff(C2)。
- **节点子图**是逃生舱,让表达力没有上限。
- 轨道有显式 `order`,z序由它决定,不再是"选第一个视频轨"。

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
colour/    色彩科学(唯一所在):transfer / matrix / range
geom/      仿射与重采样:affine / kernel / sample
plan.rs    IR -> RenderGraph
graph.rs   节点图类型
schedule.rs 帧 -> 活跃节点集(事件驱动,O(1))
ledger.rs  精确整数时间算术
blend.rs   混合模式 + opacity
captions.rs 字幕合成
audio/     mix / loudness(EBU R128) / stretch(rubato)
decode.rs  解码子进程 + 背压
encode.rs  编码子进程
render.rs  主循环
preview.rs 预览
```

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

### 7.1 必须从旧文档抢救的实测数据

这些是用痛苦换来的,重写时必须带走:

| 数据 | 出处 |
|---|---|
| `peak ≈ 300MB + 5MB × chains` 拟合表;预算施加在虚构链数上,错了 3 倍 | `SPEC.md` §5.4 |
| `scale` 表达式里 `n` 和 `t` 都冻结(20 帧全 105,`t*24` 全 100) | `SPEC.md` §4.5 |
| 表达式嵌套 98 层 / 平铺节点 ~110 / 无 `smoothstep` | 同上 |
| `sendcmd` 偏移无规律,退出码 0,文件合法 | 同上 |
| `amix normalize=0` 修掉 +37.9 dB 的四组对照 | handoff §9.5 |
| 158 个 JPEG 顶着 `.png` 名字进解码器 | handoff §8.1 |
| 92,818 字符撞上 `CreateProcess` 32K | handoff §7.3 |
| image2 遇编号空洞静默截断(19 文件 → 10 帧) | `SPEC.md` §4.6 |
| push-in 必须 crop:1.0→1.5 条纹从 160 变 200 | `SPEC.md` §4.5 |

---

## 8. 已知活缺陷(本轮修复)

新内核天然修掉的:

| 缺陷 | 现在 | 新内核 |
|---|---|---|
| `Motion.x` / `Motion.y` 接了链但什么都不做 | 静默空转,退出码 0 | 平移是几何的一行 |
| 静态与动画变换合成顺序不统一 | 两条路径顺序相反 | 单一显式顺序 |
| 静态 `Rotate` 不发输出尺寸 | FFmpeg 填角,未验证 | 显式输出尺寸与填充 |
| `Speed::mean()` 是梯形估算 | 变速 clip 长度全是近似 | 精确整数积分 |
| `av_drift` 用错 fps 字段 | `output.fps` vs `meta.fps` | 单一时间来源 |

显式修掉的:

| 缺陷 | 位置 |
|---|---|
| 素材色彩属性不在 IR | `MediaInfo` 新增 matrix/range/primaries/transfer |
| 区间渲染让门的时间码静默全错 | `GateOptions` 新增 `frame_origin` |
| W003 缺 `field` | `validate.rs` |
| E033 的 `field` 格式不一致 | `validate.rs` |
| 响度门指向不存在的 `--tolerance` | `gates.rs` |
| `Profile.target_lufs` 是死的 | 响度门真的读它 |
| 质量门阈值完全不可配置 | `GateOptions` 可配置 |
| schema conventions 块手工维护 | 改为从枚举生成 + 真值断言 |
| `stage` 缺 `plan:` / `render:` | agent 能分辨渲染失败与门失败 |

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