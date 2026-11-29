# 静帧应当可以声明保持 N 帧

> 状态：提案（未实现）。由一个真实的片子驱动：`out/bench-roll`——一部纯文字滚动的
> 4 分钟影片，滚动画面只能以 `FrameSequence` 素材进入 IR，因为内核拒绝把一张静帧拉长。

## 现象

一张 PNG 注册成素材后，`kind` 探针给出 `image`，而 `src_out` 一旦超过 1 帧，渲染在
任何子进程启动前就拒绝：

```
asset `a1` ended after 0 frame(s) but clip `c1` needs source frame 1;
the source is shorter than the IR says
  the source is shorter than the IR says; lower `src_out` or re-add the asset
```

拒绝本身是对的——静默把 1 帧素材当成冻结帧，就是"IR 说的和渲出来的不是一回事"。
问题在于**没有任何写法能表达"这张图保持 240 帧"**，于是所有静帧镜头都必须先在
外面烘成视频或帧序列。

## 代价（实测）

`out/bench-roll` 的文字长卷：1920×15452 的卷，滚动由生成器逐帧裁切，
**7,381 张 PNG / 1.9 GB**，滚动速度、卡点、时长全部烘死在素材里。改一次滚动速度 =
重跑生成器 + 重渲。若静帧可保持，则卷是一张素材、滚动是一条 `motion` 曲线、时长是一个
`src_out`——改速度只是改 IR 里的一对键。

## 建议形态

`MediaKind::Image` 的素材，其 `src_out` 不再受"文件里有几帧"约束，而是由
**声明**决定：画面保持（hold）。

两种落点，彼此不冲突：

1. **只放宽校验**：`validate` 对 `kind: image` 跳过源帧数上界；`plan` 把它标成
   `hold`；`decode` 解码一次、整条 clip 复用同一帧。这足以让静帧片段（片头卡、
   标题卡、此处整条长卷）写进 IR。
2. **加一个旋钮**（可选）：`Clip.hold` 或 `MediaKind::Image` 自带的 `hold_frames`，
   让"保持多久"是文档里的一句话而不是 `src_out` 的副作用。

## 强制它的测试

- 一张 PNG、`src_out = 240`，渲染出 240 帧且每帧逐字节相同（"保持"是像素事实）。
- 同一素材两条 clip、各自不同的 `src_out`，渲染结果与它们的长度一致（长度来自声明）。
- 变异验证：把 hold 路径去掉（回到"源打完就停"），上面两条必须变红。
- 一个**反例**测试：`kind: video` 的素材 `src_out` 超过真实帧数时**仍然报错**——
  放宽的必须是声明式静帧，而不是所有素材的边界检查。

## 与冻结门的关系

`freeze_frame` 门默认 1 秒，对"静帧保持"是天然误报。落地这个提案时，门需要在
"这一段本来就说好是静止的"上闭嘴，而不是让作者每次把阈值调高：
`Plan::notes` 已经有点名机制，把 hold 段按 clip 点名一次即可。
