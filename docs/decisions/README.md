# Architecture decision records

Each record states a decision, the **measurement** that drove it, and what it
cost. SPEC §7 requires the evidence to live here rather than in the commit
history: a probe result that only exists in a commit message is gone the moment
the people who ran it move on.

| # | Decision | Driven by |
|---|---|---|
| [0001](0001-self-written-compositor.md) | We composite the picture ourselves; FFmpeg never evaluates geometry | `n` and `t` frozen inside `scale`; image2 truncation with exit code 0 |
| [0002](0002-pull-based-constant-memory.md) | The kernel pulls frames, so memory is independent of film length | 7813 MB for a 4-minute film; 5.6 MB at 200 frames *and* at 3200 |
| [0003](0003-audio-in-the-f64-sample-domain.md) | Audio is mixed in the f64 sample domain, not in a filtergraph | `amix` normalisation ramp of +37.9 dB; 11 ms A/V drift |
| [0004](0004-ffmpeg-as-codec.md) | FFmpeg is a codec and a colour converter, and nothing else | silent format re-negotiation dropping alpha; `auto` siting |
| [0005](0005-libass-rasterises-captions.md) | libass rasterises our captions; we composite the result | libass statically linked, not FFI-able; three silent caption failures |
| [0006](0006-source-colour-is-stated-in-the-document.md) | A source's colour is stated in the document, or it is named as a guess | one `compile_with` parameter could not express an SD insert cut against an HD master |

## How to read these

The numbers are measurements on the ffmpeg build this project supports
(9.0.2, static, on `PATH`). They are not quoted from documentation, and several
contradict what the documentation implies. Where a number is machine-specific —
wall-clock throughput, peak working set under contention — the record says so.

Records that depend on a live defect are marked in their Consequences section,
so that when the defect is fixed the record is the thing that needs updating
rather than the thing that quietly goes stale.
