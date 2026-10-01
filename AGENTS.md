## Spec

- [SPEC](.agents/SPEC.md): the only source of truth, human editable only.
- [SPEC.align](.agents/SPEC.align.md): agents' understanding and amends, never merged, can be altered.

## Proposals

if you have some ideas: new feature, fix, refactor, create a `<name>.md` under [proposals](.agents/proposals/).

## Handsoffs

- when start to implementation, create or follow a handsoff under [handsoffs](.agents/handsoffs/).
- during implementation, keep the handsoff synced so other session can follow-up your implementation.
- after an implementation is finished, delete the handsoff.

## This project

`film-lang` 是**剪辑执行内核**，不是 NLE，不是 agent 编排器。

它只做一件事：把一份可校验的剪辑 IR，确定性地编译成 FFmpeg 调用，并把结果**机器可验证**。

Agent 是决策方（负责"剪什么"），film-lang 是执行与验证方（负责"剪得对不对、能不能复现"）。

**不要**在 film-lang 里塞 VLM 调用、LLM prompt 编排、provider 打分。视觉理解由 agent 自己做 —— film-lang 只负责把素材以 agent 能"看"的形式交给它（`contact-sheet` / `frame grab`）。
