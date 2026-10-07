# 退役 `film-render`:测试覆盖审计

`crates/film-render` 被删除前,它的 115 个测试逐个归类。目的只有一个:
确认删除不带走任何**还能回归的东西**。

判定分三桶:

| 桶 | 含义 | 判据 |
|---|---|---|
| **COVERED** | 性质已由别处一个具名测试钉住 | 必须读过那个测试的断言体并指名;名字相似不算证据 |
| **GAP** | 性质在新系统里仍然可达,但没有测试 | 这一桶才需要搬运 |
| **DEAD** | 性质只因为旧执行模型才存在 | ffmpeg 表达式、`-filter_complex` 文本、节点顺序与链预算、预测峰值内存 |

**计数:COVERED 56 / GAP 8 / DEAD 51。**

---

## 1. `src/animate.rs` — 15 个

曲线降级成整数帧分段(`Span`)是这个 crate 自己的机制。`film-exec` 逐帧求值,
`lower_curve` / `union_spans` / `sample_on` / `is_exact_in_span` 都没有后继者。

| # | 测试 | 桶 | 依据 |
|---|---|---|---|
| 1 | `a_constant_curve_costs_one_span` | DEAD | `Span` 不再存在 |
| 2 | `a_linear_ramp_splits_every_frame_because_every_frame_differs` | DEAD | 同上;注释自陈这是「诚实代价」,代价已随分段模型一起消失 |
| 3 | `a_discrete_curve_splits_only_at_its_keys` | DEAD | 同上 |
| 4 | `a_key_on_the_clip_boundary_does_not_create_an_empty_span` | DEAD | 空 span 会让 `concat` 错位;`film-exec` 没有 `concat` |
| 5 | `spans_tile_the_clip_with_no_gap_or_overlap` | DEAD | span 平铺是 `concat` 正确性的前提 |
| 6 | `a_curve_never_runs_past_the_clip_length` | DEAD | clip 长度由 ledger 定,不由 span 定 |
| 7 | `a_zero_length_clip_produces_nothing` | DEAD | 同上 |
| 8 | `union_merges_boundaries_from_every_property` | DEAD | 多属性共用一张切分表是分段模型独有 |
| 9 | `union_of_a_single_property_is_its_own_partition` | DEAD | 同上 |
| 10 | `sampling_a_curve_onto_the_union_reproduces_its_values` | DEAD | 同上 |
| 11 | `source_timebase_is_anchored_to_the_footage` | COVERED | `tests/motion.rs::a_source_clock_is_localised_by_the_in_point` — 断言 `local.keys == [k(0,…), k(24,…)]` 并另断言同一组键挂在 timeline 时钟上是 `[k(-50,…), k(-26,…)]`;`film-render` 版本只测了搬移后的结果,`film-exec` 版本多测了「忽略时基」这一侧 |
| 12 | `timeline_timebase_is_anchored_to_the_programme` | COVERED | `tests/motion.rs::a_timeline_clock_is_localised_by_where_the_clip_sits` — 断言键平移到 `0` 与 `24`,并断言 `Property::at` 在 0/12/24 帧取到 0.0/20.0/40.0 |
| 13 | `motion_reports_every_curve_it_carries` | **GAP** | `film_ir::Motion::curves()` 无人测;见 §2 G5 |
| 14 | `an_empty_motion_reports_no_curves` | **GAP** | `is_empty()` 无人测;与 #13 同一个根因,见 §2 G5 |
| 15 | `linear_and_discrete_are_exact_within_a_span_but_a_spline_is_sampled` | DEAD | 描述的是「在一个 span 内」的精确性 |

## 2. `src/captions.rs` — 15 个

这一整个文件在 `film-exec` 有一份逐条扩写过的移植,断言只多不少。

| # | 测试 | 桶 | 依据 |
|---|---|---|---|
| 1 | `colour_is_bgr_with_inverted_alpha` | COVERED | `tests/captions.rs::ass_colour_is_bgr_with_its_alpha_inverted` — 同三条断言,另加绿/蓝两例 |
| 2 | `alpha_is_inverted_the_way_ass_expects` | COVERED | `tests/captions.rs::the_alpha_byte_is_inverted_the_way_ass_expects` — 同两条,另加半透明与「每个通道槽都反」两例 |
| 3 | `an_unparseable_colour_falls_back_to_the_default` | COVERED | `tests/captions.rs::an_unparseable_colour_falls_back_to_the_default` — 逐字相同,另加空串与 `parse_rgba` |
| 4 | `timecode_is_centiseconds_within_an_hour` | COVERED | `tests/captions.rs::the_offset_is_applied_in_frames_before_the_centisecond_conversion` — 同样四条 `@25fps` 断言,另加 24fps 取整与文档回读 |
| 5 | `braces_in_caption_text_are_escaped` | COVERED | `tests/captions.rs::braces_and_backslashes_are_escaped_so_a_caption_does_not_eat_itself` — 同两条,另加反斜杠、CRLF、CJK+花括号,以及写进文档后的回读 |
| 6 | `alignment_maps_to_ass_codes` | COVERED | `tests/captions.rs::alignment_maps_to_ass_codes` |
| 7 | `font_size_scales_with_frame_height` | COVERED | `tests/captions.rs::font_size_scales_with_the_frame_height` |
| 8 | `every_caption_wears_the_style_it_asked_for` | COVERED | `tests/captions.rs::every_caption_wears_the_style_it_asked_for` — 同一夹具、同一断言集 |
| 9 | `distinct_styles_never_share_a_name` | COVERED | `tests/captions.rs::distinct_styles_never_share_a_name_and_none_is_called_default` — 同六条 cue、同四行、同「复用样式是同一行」 |
| 10 | `a_caption_with_no_style_lands_on_the_default_row` | COVERED | `tests/captions.rs::a_caption_with_no_style_lands_on_the_same_row_as_an_explicit_default` — 同三 cue、同两行、同名断言 |
| 11 | `border_style_is_a_box_only_when_a_back_colour_is_visible` | COVERED | `tests/captions.rs::a_back_colour_with_alpha_draws_a_box_and_one_without_does_not` + `the_border_style_follows_the_alpha_byte_and_nothing_else` — 后者把三个 alpha 边界逐个列出来,比原测试更宽 |
| 12 | `writes_a_well_formed_ass` | **GAP** | 分节与 `Dialogue` 前缀由 #8/#9/#10 的解析隐式覆盖;`PlayResX` / `PlayResY` 无任何断言;见 §2 G4 |
| 13 | `every_generated_name_is_legal_for_ass` | COVERED | `tests/captions.rs::a_comma_in_a_font_name_would_break_the_row…` 覆盖逗号,`distinct_styles_never_share_a_name…` 覆盖「两个不同样式不会同名」与「不叫 Default」,`a_style_table_with_no_cue_still_names_a_row_rather_than_saying_default` 覆盖 `style_name(0) != "Default"` |
| 14 | `a_style_table_never_repeats_a_name_or_a_row` | COVERED | `tests/captions.rs::a_caption_with_no_style_lands_on_the_same_row_as_an_explicit_default`(同义合并)+ `every_caption_wears_the_style_it_asked_for`(行数) |
| 15 | `a_film_with_no_captions_still_declares_one_style` | COVERED | `tests/captions.rs::a_style_table_with_no_cue_still_names_a_row_rather_than_saying_default` — 同样三条断言 |

## 3. `src/sequence_input.rs` — 10 个

C11 的全部实现都在,`film-exec` 一份不差,而且多了端到端那一条。

| # | 测试 | 桶 | 依据 |
|---|---|---|---|
| 1 | `a_pattern_is_split_into_prefix_and_suffix` | COVERED | `tests/sequences.rs::a_pattern_is_split_into_prefix_and_suffix` |
| 2 | `a_zero_fill_flag_is_not_part_of_the_width` | COVERED | `tests/sequences.rs::a_padded_zero_is_a_fill_flag_and_not_part_of_the_width` — 覆盖 `%05d` / `%4d`,并解释「读 `05` 会得到 2」 |
| 3 | `an_unbounded_pattern_leaves_the_width_to_the_files` | COVERED | 同上,断言 `declared_width("frame_%d.png") == None` |
| 4 | `a_complete_sequence_passes_the_preflight` | COVERED | `tests/sequences.rs::an_out_point_is_exclusive_so_a_complete_clip_does_not_demand_one_frame_too_many`(4 文件配 0..4 通过)+ `a_hole_outside_the_used_range_is_not_an_error` |
| 5 | `a_hole_in_the_used_range_stops_the_render_and_names_the_frame` | COVERED | `tests/sequences.rs::a_hole_in_the_used_range_is_refused_by_name` — 同夹具(1..=10 与 12..=20),并多断言 `"1..=19"` |
| 6 | `a_hole_outside_the_used_range_is_not_an_error` | COVERED | `tests/sequences.rs::a_hole_outside_the_used_range_is_not_an_error` |
| 7 | `a_pattern_matching_nothing_is_an_error_not_an_empty_render` | COVERED | `tests/sequences.rs::a_pattern_matching_nothing_is_an_error_not_an_empty_render` |
| 8 | `a_path_that_is_not_a_pattern_is_rejected_by_name` | COVERED | `tests/sequences.rs::a_path_that_is_not_a_pattern_is_refused_by_name` |
| 9 | `the_emitted_input_carries_the_rate_start_and_corrected_pattern` | COVERED | `tests/sequences.rs::the_input_options_precede_the_input_they_belong_to` — 断言 `-framerate 24` / `-start_number 100` 且两者都在 `-i` 之前 |
| 10 | `the_corrected_width_reaches_the_input_not_just_the_start_number` | COVERED | `tests/sequences.rs::the_corrected_width_reaches_the_input_not_just_the_start_number` |

## 4. `src/graph.rs` — 75 个

| # | 测试 | 桶 | 依据 |
|---|---|---|---|
| 1 | `constant_speed_scales_timestamps_before_the_rate_conversion` | DEAD | `setpts` 必须排在 `fps` 前,是 ffmpeg 过滤链的次序 |
| 2 | `the_rate_conversion_survives_a_speed_change` | DEAD | 同上(`fps=` 前缀丢失的回归) |
| 3 | `speed_scales_the_declared_timeline_length` | **GAP** | 见 §2 G1 |
| 4 | `atempo_is_chained_when_the_rate_exceeds_the_filter_range` | DEAD | `atempo` 合法区间与分级;`film-exec` 用 rubato,`tests/audio_speed.rs::no_tempo_staging_is_needed_where_atempo_would_have_needed_two_stages` 是它的继任者 |
| 5 | `speed_of_one_emits_no_scaling_at_all` | DEAD | 「1x 必须产生 v0.1 那条一模一样的链」——v0.1 已不存在 |
| 6 | `a_discrete_motion_emits_one_window_per_key` | DEAD | 每键一个 `trim` 窗口 + `concat=n=3` |
| 7 | `span_trim_boundaries_land_on_whole_frames` | DEAD | `trim=start_frame=…` 窗口平铺 |
| 8 | `a_constant_motion_costs_a_single_segment` | DEAD | 数 `:v]trim=` |
| 9 | `an_animated_clip_keeps_the_standard_output_labels` | DEAD | `[v0]` / `[a0]` 标签命名 |
| 10 | `a_motion_clip_still_reports_its_declared_length` | COVERED | `tests/motion.rs::a_clip_with_an_animation_declares_the_same_length_as_one_without` — 动画镜(x/scale/rotate 三条曲线,含 B-spline)与静镜断言同一 `total_frames()` |
| 11 | `crop_dimensions_are_rounded_to_even_numbers` | COVERED | `tests/numeric.rs::even_pixel_rounds_to_the_nearest_even_number` + `canvas_even_izes_by_truncation_and_never_below_two`(覆盖 `even_pixel(0.0) == 2`) |
| 12 | `an_animated_scale_gives_every_span_the_same_geometry` | **GAP** | 它断言的是各 span 交给 `concat` 的尾串逐字相同(DEAD),但背后的性质——所有层合成到同一张画布——在 `film-exec` 里没有正面断言;见 §2 G6 |
| 13 | `a_push_in_scale_crops_its_overflow_instead_of_refitting` | COVERED | `tests/geometry.rs::a_push_in_crops_its_overflow_instead_of_refitting` — 同样的条形图测量(80/240 → 间距 160×1.25) |
| 14 | `a_pull_back_scale_is_centred_on_black` | COVERED | `tests/geometry.rs::a_pull_back_centres_instead_of_magnifying` |
| 15 | `an_animated_crop_is_refitted_onto_the_output_canvas` | COVERED | `tests/geometry.rs::a_crop_window_is_the_first_thing_that_happens` |
| 16 | `a_motion_scale_never_leaves_a_span_at_its_own_size` | DEAD | `setsar=1` 与「必须点名画布」,都是为 `concat` 服务的 |
| 17 | `the_canvas_fit_is_the_last_filter_whatever_the_transform_is` | COVERED | `tests/geometry.rs::the_composition_order_is_crop_then_rotate` — 声明的合成次序就是被钉住的那一条 |
| 18 | `a_clip_with_no_motion_keeps_the_original_picture_tail` | DEAD | 逐字比对 v0.1 的链尾 |
| 19 | `a_clip_without_motion_is_untouched_by_the_lowering` | DEAD | 「不含 `concat=n=1`、不含 `mv0_`」 |
| 20 | `the_budget_bounds_a_film_and_says_so_when_one_clip_cannot_fit` | DEAD | 链数预算;新模型峰值天然 O(1) |
| 21 | `a_split_render_discloses_the_seam_it_costs` | DEAD | 分趟渲染的接缝披露 |
| 22 | `a_film_that_fits_is_rendered_in_one_pass` | DEAD | 同上 |
| 23 | `the_budget_is_derived_from_the_memory_ceiling` | DEAD | `predicted_peak_mb` / `PEAK_BUDGET_MB` 拟合 |
| 24 | `splitting_a_film_does_not_change_its_length` | DEAD | 分趟之和 = 一次成片;接替者 `tests/range_identity.rs::a_range_render_writes_only_the_frames_it_was_asked_for` + `overlapping_ranges_produce_byte_identical_frames` |
| 25 | `a_pass_gives_up_the_frames_the_next_one_blends_over` | COVERED | `tests/transitions.rs::a_chain_of_43_dissolves_is_43_times_240_minus_42_times_24` — 42 个接缝各被计一次,正是「重叠只被算一次」这条;`a_twenty_four_frame_dissolve…` 另断言 `consumed_by_joins() == Frame(24)` |
| 26 | `a_continuous_zoom_costs_one_chain_per_frame_and_that_is_the_known_cost` | DEAD | 每帧一条链的成本;接替者是 `tests/memory.rs::peak_memory_does_not_grow_with_film_length`(斜率 + 绝对上限两个断言) |
| 27 | `the_expression_lowering_is_off_because_ffmpeg_freezes_n` | DEAD | `eval=frame` 的实测与关闭理由 |
| 28 | `an_animated_rate_keeps_a_chain_of_its_own_per_span` | DEAD | 数 `force_original_aspect_ratio` 与 `split=outputs=` |
| 29 | `an_animated_speed_cuts_the_clip_at_each_rate_change` | DEAD | 数 `:v]trim=`、查 `atempo=2` |
| 30 | `a_constant_speed_curve_costs_one_segment` | COVERED | `tests/ledger.rs::a_speed_curve_whose_keys_all_agree_is_a_constant_rate` — 断言 `SpeedSpec::Constant`,即「平坦曲线就是常速」 |
| 31 | `a_linear_speed_ramp_splits_by_frame_because_the_rate_moves_every_frame` | DEAD | 分段成本 |
| 32 | `a_speed_curve_and_a_motion_share_one_cut_list` | DEAD | 两个属性共用一张切分表 |
| 33 | `a_fully_silent_film_skips_loudness_normalisation` | COVERED | `tests/audio_wiring.rs::a_silent_film_normalises_to_nothing_rather_than_to_nan` — 同一 NaN 缺陷,断言在 `normalise` 返回 `applied == false` 上 |
| 34 | `a_film_with_sound_is_still_normalised` | COVERED | `tests/audio_roundtrip.rs::the_rendered_file_passes_the_loudness_gate` — 真实文件测得在目标 0.1 LU 以内 |
| 35 | `one_silent_clip_among_loud_ones_still_gets_normalised` | **GAP** | 见 §2 G2 |
| 36 | `a_frame_sequence_gets_its_demuxer_and_rate_on_the_input` | COVERED | `tests/sequences.rs::the_input_options_precede_the_input_they_belong_to` |
| 37 | `an_ordinary_file_gets_no_input_options` | COVERED | `tests/sequences.rs::an_ordinary_asset_is_not_a_sequence_and_gets_no_input_options` |
| 38 | `concat_inputs_are_interleaved_video_audio` | DEAD | `concat` 垫片的读取次序 |
| 39 | `source_timebase_keys_shift_with_the_clips_in_point` | COVERED | `tests/motion.rs::a_source_clock_is_localised_by_the_in_point` — 见 §1 #11 |
| 40 | `the_encoder_families_do_not_share_a_quality_vocabulary` | DEAD | NVENC `pN` / QSV `global_quality` / AMF `cqp` 三套词汇;`film-exec` 无条件发 `-crf`(`src/encode.rs:462`) |
| 41 | `the_quality_flags_actually_reach_the_command_line` | DEAD | 同上,断言的是旧编码器分支 |
| 42 | `a_repeated_asset_shares_one_input` | DEAD | `-i` 列表与 `[0:v]/[1:v]` 索引;`film-exec` 每层各自解码,没有共享输入表。长度算术另有 `tests/plan.rs::the_total_is_the_furthest_point_any_layer_reaches` |
| 43 | `the_delivered_streams_are_conformed_to_4_2_0_and_48k` | **GAP** | 48 kHz 一侧已由 `tests/audio_mix.rs::a_bed_in_another_format_is_refused_rather_than_resampled` 钉住;4:2:0 一侧无断言;见 §2 G3 |
| 44 | `a_two_clip_cut_plans_a_single_concat` | COVERED | `tests/transitions.rs::a_hard_cut_consumes_no_frames_and_blends_nothing` — 同样断言 `total_frames() == 48` 且 `joins()` 为空 |
| 45 | `a_dissolve_costs_time_and_the_plan_says_so` | COVERED | `tests/transitions.rs::a_twenty_four_frame_dissolve_between_two_240_frame_clips_is_456_frames` — 456 的算术、IR 自身长度、`consumed_by_joins()`、ledger 计数,四样都断言 |
| 46 | `a_transition_whose_overlap_does_not_match_its_length_is_refused` | COVERED | `tests/transitions.rs::an_overlap_that_disagrees_with_the_declared_transition_is_refused` — 同一种错法,列了三种(不重叠 / 短 / 长) |
| 47 | `a_mixed_chain_blends_only_where_asked` | COVERED | `tests/transitions.rs::a_three_shot_chain_renders_the_frame_count_the_arithmetic_claims`(3 镜 2 接缝渲染出 56 帧,并断言不是 72)+ `a_hard_cut_consumes_no_frames_and_blends_nothing` |
| 48 | `a_dissolve_between_two_plain_clips_settles_both_inputs` | DEAD | `settb=1/24` |
| 49 | `a_dissolve_from_a_plain_clip_into_an_animated_one_settles_both_inputs` | DEAD | 同上,四种配对之一 |
| 50 | `a_dissolve_from_an_animated_clip_into_a_plain_one_settles_both_inputs` | DEAD | 同上 |
| 51 | `a_dissolve_between_two_animated_clips_settles_both_inputs` | DEAD | 同上 |
| 52 | `a_dissolve_after_a_hard_cut_settles_the_concat_it_inherits` | DEAD | 同上 |
| 53 | `an_ntsc_film_settles_to_its_own_rational_timebase` | DEAD | `settb=1001/24000`。**幸存的对应物已被覆盖**:`tests/numeric.rs::frame_timebase_is_the_exact_rational_and_never_a_decimal` |
| 54 | `the_audio_fade_is_not_settled_and_needs_no_settling` | DEAD | `asettb=` 的缺席 |
| 55 | `a_silent_asset_still_gets_an_audio_stream` | DEAD | 画面镜自身贡献节目音,这个模型没了:音轨只来自 `AudioTrack` 床。幸存的形状是「没有床也得到等长静音」,由 `tests/audio_mix.rs::an_empty_bed_list_still_produces_a_full_length_silent_mix` 钉住 |
| 56 | `an_audio_fade_out_starts_where_the_clip_ends` | COVERED | `tests/audio_automation.rs::a_fade_and_a_volume_are_one_curve_rather_than_two_filters` + `a_fade_longer_than_its_clip_is_clamped_rather_than_running_past_the_programme` |
| 57 | `an_invalid_film_never_reaches_ffmpeg` | COVERED | `src_out 999999` 由 `film_ir::validate` 拒绝(`src/validate.rs:464`),而 `tests/plan.rs::an_unknown_asset_is_named_in_the_error` 证明 `Plan::compile` 会跑校验并把问题指到具体 clip |
| 58 | `bitexact_flags_are_present_or_reproducibility_is_a_lie` | COVERED | `tests/codec_args.rs::the_encode_arguments_carry_the_bitexact_flags` — `-fflags +bitexact`、`-map_metadata -1`,另加 `-flags:v`、`-flags:a` |
| 59 | `planning_twice_gives_identical_arguments` | COVERED | `tests/range_identity.rs::two_renders_of_one_ir_are_byte_identical_files` — 比「参数串相同」更强(文件逐字节相同) |
| 60 | `a_transition_on_the_first_clip_is_warned_about_not_guessed` | COVERED | `tests/transitions.rs::a_transition_with_nothing_to_transition_from_is_refused` — 从「警告」升级成 `JoinWithoutPartner` 错误,更强 |
| 61 | `an_unimplemented_transition_never_reaches_ffmpeg` | COVERED | `tests/plan.rs::a_dissolve_compiles_and_a_wipe_is_still_refused` |
| 62 | `captions_become_an_ass_sidecar_and_a_subtitles_filter` | COVERED | `tests/captions.rs::a_cue_reaches_the_plan_from_a_caption_track_and_from_nowhere_else` + `the_command_line_asks_for_an_overlay_and_not_for_a_picture` |
| 63 | `window_paths_survive_filter_escaping` | DEAD | `-filter_complex` 的路径转义 |
| 64 | `the_filter_graph_travels_as_a_file_that_argv_only_names` | DEAD | `-/filter_complex` 与暂存脚本文件 |
| 65 | `a_long_animated_film_still_compiles_a_spawnable_command_line` | DEAD | 32,767 字符 `CreateProcess` 上限;`film-exec` 不再把图放进 argv |
| 66 | `the_scratch_graph_is_the_callers_to_drop` | DEAD | 暂存图的生存期与 `to_json` 里的 `filter_complex` 字段 |
| 67 | `a_sound_only_track_reaches_the_graph_instead_of_being_dropped` | COVERED | `tests/audio_wiring.rs::an_audio_track_becomes_beds_rather_than_a_note_saying_it_was_ignored` — 断言 `plan.beds.len() == 2` 且旧那句「不会被混合」的话没了 |
| 68 | `the_mix_counts_every_bed_and_not_just_the_first` | COVERED | `tests/audio_mix.rs::two_beds_mix_to_their_sum` + `a_third_bed_does_not_change_the_first_two` |
| 69 | `a_beds_position_is_exact_and_comes_from_its_own_at` | COVERED | `tests/audio_automation.rs::the_curve_is_read_at_the_frames_the_bed_is_placed_on`(床放在 600 就必须按 600 读)+ `tests/numeric.rs::delay_millis_*` 六条(含 NTSC 落点) |
| 70 | `a_bed_brings_its_own_rate_gain_and_fades` | COVERED | `tests/audio_automation.rs::a_fade_and_a_volume_are_one_curve_rather_than_two_filters` + `tests/audio_speed.rs::twice_as_fast_halves_the_length` |
| 71 | `a_bed_alone_is_enough_to_make_the_film_not_silent` | **GAP** | 与 #35 同一个根因;见 §2 G2 |
| 72 | `an_animated_rate_on_a_bed_is_refused_rather_than_guessed` | COVERED | `tests/audio_wiring.rs::a_speed_curved_bed_is_refused_rather_than_played_unchanged` |
| 73 | `a_late_bed_is_not_turned_up_because_the_early_ones_ended` | COVERED | `tests/audio_mix.rs::a_beds_level_does_not_depend_on_how_many_beds_are_active`(19 条床,首床在两点逐位相同)+ `tests/audio_roundtrip.rs::nineteen_beds_mix_and_the_result_is_their_sum_not_their_mean`(手算求和) |
| 74 | `no_bed_is_scaled_by_a_count_that_changes_during_the_programme` | COVERED | 同 #73 |
| 75 | `a_film_with_no_bed_compiles_to_the_graph_it_always_did` | DEAD | 逐字比对整张图。「空轨/静音轨不改变任何东西」那半边另有归属:`tests/audio_wiring.rs::a_muted_audio_track_contributes_no_bed_and_says_so_by_omission` + `tests/plan.rs::a_muted_track_contributes_nothing` |

---

## 2. Gaps worth porting

按价值排序。

### G1 — 变速镜的声明长度按速度缩放,影片总长随之改变
- **性质**:240 源帧 @ 2x 声明 120 个时间线帧;影片总长随之改变,之后每一个转场偏移都从这个长度算出来。
- **归属**:`film-exec`(`Plan::compile` → `LayerTiming`,`src/plan.rs:36`)
- **来源测试**:`graph.rs::speed_scales_the_declared_timeline_length`
- **搬运为**:`tests/ledger.rs::a_speeding_clip_declares_the_scaled_length_and_the_total_follows_it`
- **能抓住什么**:`Plan::compile` 若退回用 `src_out - src_in` 当层长,总长翻倍;`ledger` 层自己的测试查不出来,因为 `constant_speed_matches_the_old_path…` 只在「精确解是整数」时才比对,而它比对的是 `t.len()` 而不是 `plan.total_frames()`。整个 film-exec 测试套件目前**没有任何一条**用 speed ≠ 1.0 的 clip 断言过 `total_frames()`。

### G2 — 静音的判定是对整条混音做的,不是对每条床
- **性质**:一条静音插片夹在有声素材里,影片仍要归一化;反过来,无声画面上铺了一条解说,影片也不是静音的,必须归一化。
- **归属**:`film-exec`(`loudness::normalise` 经 `integrated_lufs`,`src/audio/loudness.rs`)
- **来源测试**:`graph.rs::one_silent_clip_among_loud_ones_still_gets_normalised`、`graph.rs::a_bed_alone_is_enough_to_make_the_film_not_silent`
- **搬运为**:`tests/audio_mix.rs::the_silence_decision_is_over_the_whole_mix_and_not_over_each_bed`
- **能抓住什么**:`a_silent_bed_on_its_own_is_still_a_stream_of_zeros` 与 `a_silent_film_normalises_to_nothing_rather_than_to_nan` 都只钉了「全静音」这一个方向。判定若改成逐床求和,一个夹了静音插片的影片会整体绕过响度门,而报告仍然宣称达到了目标——这正是 `film-render` 那个缺陷的名字换了个说法。

### G3 — 交付边界的色度收敛到 4:2:0
- **性质**:`output_filter` 必须把 4:4:4 降到 4:2:0,写出的文件才可交付。
- **归属**:`film-exec`(`encode::output_filter`,`src/encode.rs:488`)
- **来源测试**:`graph.rs::the_delivered_streams_are_conformed_to_4_2_0_and_48k`
- **搬运为**:`tests/codec_args.rs::the_write_boundary_conforms_the_delivery_to_4_2_0`
- **能抓住什么**:`the_encode_arguments_carry_the_bitexact_flags` 断言了 `flags=area`(说明这是盒式平均)和输入侧的 `yuv444p16le`,**但没有断言输出像素格式**。从 `output_filter` 里删掉 `format=yuv420p`,测试套件全绿而交付文件变成编码器默认的 4:4:4。这是 SPEC C15 写边界的唯一下游断言。

### G4 — ASS 文档以画布尺寸声明 PlayRes
- **性质**:`PlayResX` / `PlayResY` 取自画布,libass 靠它缩放;文档另需四个分节。
- **归属**:`film-exec`(`captions::document`,`src/captions/mod.rs:260`)
- **来源测试**:`captions.rs::writes_a_well_formed_ass`
- **搬运为**:`tests/captions.rs::the_document_declares_the_canvas_as_its_play_resolution`
- **能抓住什么**:`[V4+ Styles]` 与 `[Events]` 由 #8/#9/#10 的行解析隐式钉住;`[Script Info]` 与 `PlayResX` 一条都没有。少写 PlayRes 时 libass 退回 384×288 缩放,每条字幕都错位,而现有的字幕测试都不检查位置数值。

### G5 — `Motion` 报告它携带的每一条曲线
- **性质**:`Motion::curves()` 逐一列出 `x`、`y`、`crop.w`、`crop.h`、`crop.x`、`scale`、`rotate`;`Motion::is_empty()` 决定校验器会不会看它。
- **归属**:**`film-ir`**,不是 `film-exec`(`src/validate.rs:641` 遍历 `m.curves()` 来给 issue 指名字段)
- **来源测试**:`animate.rs::motion_reports_every_curve_it_carries`、`animate.rs::an_empty_motion_reports_no_curves`
- **搬运为**:`crates/film-ir` 的测试,**不在本次授权范围内**
- **能抓住什么**:`curves()` 少列一条,那条属性就不再被校验,issue 也报不出它的字段名;`is_empty()` 若恒为真,`src/validate.rs:628` 会把整段 motion 校验跳过。**没有动 `film-ir`**,这一条留给上级指派。

### G6 — 所有层合成到同一张画布(未搬运,附实测证据)
- **性质**:一层的落点由**画布**决定,不是由它自己的原点决定;它没盖住的像素留给下面那层。
- **归属**:`film-exec`(`geom::Transform::place` / `Placed` / `render.rs` 里的按 run 合成)
- **来源测试**:`graph.rs::an_animated_scale_gives_every_span_the_same_geometry`
- **为什么不搬运**:按建议写出来的测试**当前是红的**,而且红得有道理。实测如下(`crates/film-exec/tests/geometry.rs`,纯数值、无 ffmpeg):

  | 量 | 值 |
  |---|---|
  | 画布 / 图层 | 画布 `8x4`,图层 `4x2` |
  | `Drawn::bbox` | `Rect { x: 2, y: 1, w: 4, h: 2 }` — 居中,正确 |
  | `Drawn::region` | `Rect { x: 1, y: -1, w: 6, h: 6 }` — 外扩一圈的重采样halo |
  | `Drawn::covered` | **12**(3 列 × 4 行),而 bbox 说的是 16 |
  | 实际覆盖掩码 | 第 1、2、3 列;bbox 说第 2..6 列 |
  | 画布加宽到 `12x4` | 覆盖区间只右移 **1** 列,居中应当右移 2 |

  也就是说 `Drawn::bbox` 报告的位置与 `covered` 掩码实际写入的位置**不一致**,
  且掩码比 bbox 窄一列、偏左一列。把画布加宽 4 列,落点只跟着走 1 列。

- **这不是本次退役造成的**,也不是我能修的:`crates/film-exec/src/**` 不在我的授权内,
  `geom` 归合成内核那条线。**写一条断言现有行为的测试等于把这个疑似缺陷钉成正确的**,
  写一条断言应有行为的测试则是一条我修不掉的红色。因此**没有搬运**,在此记录实测证据。
- **需要谁决定**:`geom` 的归属方。若 `covered` 掩码是对的,`Drawn::bbox` 就是错的
  (它在报告一个没有被写到的框);若 bbox 是对的,重采样边缘的处理少了一列。
  定下来之后,G6 是一条五行就能写完的测试。

---

## 3. Coverage the deletion actually removes

| 桶 | 数量 | 说明 |
|---|---|---|
| COVERED | 56 | 逐条读断言体确认,已指名继任测试 |
| GAP | 8 | 落在 6 个根因上;4 个已搬运,G5 归 `film-ir`、G6 因当前是红的而未搬运 |
| DEAD | 51 | 全部属于 `-filter_complex` 文本、链预算与分段降级 |

按文件的分布:

| 文件 | 测试 | COVERED | GAP | DEAD |
|---|---|---|---|---|
| `animate.rs` | 15 | 2 | 2 | 11 |
| `captions.rs` | 15 | 14 | 1 | 0 |
| `sequence_input.rs` | 10 | 10 | 0 | 0 |
| `graph.rs` | 75 | 30 | 5 | 40 |

**51 条 DEAD 里,没有一条对应一个还能回归的行为。** 逐类清点:

- 曲线分段降级(11 条,`animate.rs` + `graph.rs` 的 span/cut-list 相关):`Span` 概念在 `film-exec` 里不存在,无继任者。
- 过滤器链次序与文本(约 20 条):`setpts`/`fps` 先后、`eval=frame`、`settb`、`acrossfade` 免settle、`scale=w=..:h=..` 写法、滤镜路径转义。
- 链预算与分趟(约 10 条):`chains_per_pass`、`predicted_peak_mb`、`build_passes`、接缝披露。SPEC §2.1 已用实测取代:峰值 200 帧与 3200 帧都是 5.6 MB。
- 编码器家族词汇(2 条):`film-exec` 无条件发 `-crf`(`src/encode.rs:462`),NVENC/QSV/AMF 分支不在。
- 暂存图与 argv(4 条):`-/filter_complex`、32,767 上限、`remove_script` 生存期。

### 我最没把握的几条

1. **#25 `a_pass_gives_up_the_frames_the_next_one_blends_over`** — 我判 COVERED,靠 `a_chain_of_43_dissolves…`(42 个接缝各计一次)加 `consumed_by_joins()`。原测试另有一条「位于影片末尾的区间不给出任何帧」的尾巴(`tail_given_up(&[clip], 1, FPS) == 0.0`),`film-exec` 侧没有逐字对应。**这一条是我 56 条 COVERED 里最薄的一处。**
2. **#47 `a_mixed_chain_blends_only_where_asked`** — 判 COVERED,靠「三镜两接缝」与「硬切不耗帧」两条的组合。原测试是**同一个影片里一处溶解 + 一处硬切**,`film-exec` 的 `dissolve_chain` 夹具两条接缝都是溶解。组合性质我认为成立,但没有被逐字构造过。
3. **#57 `an_invalid_film_never_reaches_ffmpeg`** — 判 COVERED,靠 `film_ir::validate`(`src/validate.rs:464` 拒绝 `src_out` 越界)加 `plan::an_unknown_asset_is_named_in_the_error`(证明 `Plan::compile` 确实跑校验)。**我读的是 film-ir 的校验代码,不是一条断言 `src_out = 999999` 的测试。**
4. **#12 `an_animated_scale_gives_every_span_the_same_geometry`** — 最初判 DEAD,后改判 **GAP**:`concat` 的尾串比对确实是死的,但「所有层合成到同一张画布」在 `film-exec` 里没有正面断言。按建议写出来的测试是红的,实测见 §2 G6,故未搬运。**这是本次审计里唯一改了判定的。**
5. **#55 `a_silent_asset_still_gets_an_audio_stream`** — 判 DEAD,理由是画面镜不再贡献节目音。若将来 `film-exec` 恢复从画面镜取音,这条会立刻变成 GAP。

---

## 4. 搬运清单

本次授权内(只有 `crates/film-exec/tests/**`)落地 4 条:

| 落地测试 | 来源 |
|---|---|
| `tests/ledger.rs::a_speeding_clip_declares_the_scaled_length_and_the_total_follows_it` | G1 |
| `tests/audio_mix.rs::the_silence_decision_is_over_the_whole_mix_and_not_over_each_bed` | G2 |
| `tests/codec_args.rs::the_write_boundary_conforms_the_delivery_to_4_2_0` | G3 |
| `tests/captions.rs::the_document_declares_the_canvas_as_its_play_resolution` | G4 |

G5 落在 `film-ir`,未搬运,理由见 §2。
G6 写出来是红的,未搬运,实测证据见 §2。

**四条搬运的测试都做过变异验证**:逐条把生产代码里它命名的那个性质改坏,
确认该测试转红、而同一 target 里的其他测试仍然全绿。
`format=yuv420p` 从 `encode::output_filter` 删掉之后,`codec_args` 的另外 13 条测试
全部照常通过——这正是这个缺口存在过的证据。
