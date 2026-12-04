# 编译器项目计划

> **依据**：课程安排 [`tasks.md`](tasks.md)（只由你手改）、语言定义 [`../../rx-compiler-specification`](../../rx-compiler-specification)（[在线版](https://acmclasscourse-2025.github.io/rx-compiler-specification/)）、判分 oracle [`tests/official/`](../tests/official/)。
> **本文只写四块**：阶段任务安排（§1）、目前任务安排（§0）、遗留问题与难点（§3）、工程规范（§4）；§2 是判分口径与工具链参考。
> **架构与运行流程**在 [`arch.md`](arch.md)；**施工图**（解析算法、产生式→函数、UB 边界、定型规则、后端映射）在 [`spec-mapping.md`](spec-mapping.md)；**决策推导**按阶段归档在 [`arch-phase1.md`](arch-phase1.md) / [`arch-phase2.md`](arch-phase2.md) / [`arch-phase3.md`](arch-phase3.md)。

| 项 | 内容 |
|---|---|
| 源语言 | **Rx**——Rust 2021 的子集，规格自足；121 条产生式（28 词法 + 93 语法） |
| 前端 | **手写 lexer + 递归下降 parser**（Rust，edition 2024），不用 ANTLR |
| 中间表示 | **LLVM IR**（强制）：内存 IR + 可被 Clang/LLVM 22 接受的 `.ll` |
| 后端 | **自写**：从内存 IR 生成 RV32IM / ILP32 汇编；Clang 只用于验证 |
| 运行环境 | little-endian RV32IM，REIMU 模拟器，`--memory=256M --stack=1M` |
| 测试点 | 98 个 manifest：`lexer` 53 · `parser` 442 · `semantic` 236 · `ir` 60 · `codegen` 60 · `optimization` 13 |
| 必做优化 | 寄存器分配、内联、死代码消除、常量传播、尾递归优化、除法/模数优化（依据 `tasks.md`） |
| 协作约束 | AI 只辅助设计与 debug；单次端到端生成不超过 300 行（测试程序不计），见 §4.2 |

---

## 0. 目前任务安排

**当前：CodeGen M1 出口验收已通过，继续 M2–M6**（W9–W12，ddl 2026-12-06）。

**M0 已完成**：driver 的 `codegen` / `optimization` 分派、`config.mk` 的重定向（`> {output}`）、空后端发 `.text`；harness 能走到后端并产出 `program.s`。

**M1 基线（`a1f8f64`）**：

| 文件 | 当前职责与状态 |
|---|---|
| `mach.rs` / `abi.rs` | MIR、独立终结指令、寄存器访问接口与调用约定 |
| `select.rs` | 急切下降；常量与全局地址材料化；调用实参／返回值；GEP、布尔和 CFG |
| `phi.rs` | 按边拆分与并行复制顺序化，已有 5 项局部单测 |
| `regalloc.rs` | 仅为本函数实际 vreg 分配栈槽；插入加载／写回，包含终结指令；大偏移用 `t6` 算地址 |
| `frame.rs` | 汇总槽位边界，最终 `size` 向上取整到 16；固定 52 字节保存区已包含 `ra` |
| `emit.rs` | 全部 `MOp` / `MTerm`、序言／尾声、大偏移栈操作、局部标签与 `.rodata` 格式串发射已接通 |

**MIR 调用约定**：调用使用 `MOp::Call { callee, reg_args }`，隐式 use 实际使用的前 0–8 个参数寄存器、def 全部 caller-saved；普通调用按 IR 实参数计数（含 sret），`memcpy` 固定为 3。返回使用 `MTerm::Ret { has_value }`，仅有值返回隐式 use `a0`，void／sret 返回不读取；隐式操作数只由只读接口枚举。汇编 `jalr` 由 Call／Ret 展开，不单独设置 MIR 变体。

**布局约定**：保留 alloca 相对偏移方案。`StackSlot.offset` 从 alloca 区的 0 开始；实际地址为 `sp + frame.outgoing + 52 + offset`。`Frame.spill` 直接记录相对 `sp` 的偏移。选择阶段用 `frame.size` 累计 alloca 大小，结束时加调用区与保存区；分配阶段先补齐到 4，再追加 spill；定帧阶段补齐到 16。不再保留可由 `has_calls` 推导的 `save_ra`。

**选择器状态**：`block_index` 在建块时填写；全局值的 `La` 在入口参数复制之后统一生成；`out.frame.outgoing` 随调用下降取最大值。`def_block` / `use_count` / `phi_used` / `outside` / `materialized` 暂留给 M2 折叠，当前急切下降不依赖这些表。

**本次修补与回归点**（官方目录用于标明覆盖范围，不代表 REIMU 已通过）：

| 修补内容 | 回归测试／对应官方测试点 |
|---|---|
| Call 缺少参数寄存器 use、Ret 缺少返回值 a0 use，影响后续活跃性分析 | mach 的调用／返回 use-def 测试；select 的 `calls_record_only_register_arguments`、`aggregate_calls_count_sret_and_memcpy_arguments_but_return_void`；对应 `calls-recursion-and-abi` / `structs-and-fields` |
| 全局字节串缺少行尾换行，后续标签拼入 `.byte`；删除不稳定且未使用的 `Pattern` 导入 | `multiple_runtime_globals_keep_labels_and_terminators_separate`；`builtin-io` 两份官方用例与手写 M1 程序 |
| Call 返回值复制位置错误、void 结果被 unwrap、常量栈实参与全局格式串未材料化 | `calls_preserve_live_values_and_pass_twelve_arguments`；`calls-recursion-and-abi` / `builtin-io` |
| GEP 首下标、字段填充、动态下标和大立即数计算错误 | `padded_fields_and_aggregate_copies_keep_their_addresses`、`nested_array_dynamic_indices_update_the_address`、`vec_fields_growth_and_dynamic_data_offsets_are_correct`；`structs-and-fields` / `vec-operations` |
| 分配器只登记槽、分配整个模块编号空间、终结指令未改写 | `allocator_uses_only_local_vregs_and_preserves_slot_keys`、`loop_phi_copies_survive_stack_allocation`；`loop-state-merges` |
| 紧凑 bool 槽导致 spill 未对齐、大偏移访存越界、最终帧未 16 对齐 | `compact_bool_alloca_does_not_misalign_spills`、`large_alloca_and_spills_use_legal_offsets`；`comprehensive-large-frame` |
| bool 加载宽度／取反掩码错误，常量取反无定义 | select 的 `load_width_follows_result_type`、`boolean_not_flips_zero_and_one`、`integer_not_flips_all_bits`、`constant_not_materializes_operand` |

**验证范围**：行为测试在 mem2reg 关闭／开启两条路径解释分配后的 MIR，检查输出、调用破坏寄存器和栈指针恢复；全部 60 份官方 codegen 源码另检查定帧不变式，并通过默认后端路径生成自足汇编，在 REIMU 逐字节核对 stdout。

**发射回归**：7 项指令单测覆盖立即数、栈操作、保存槽、分支、调用与非法 MIR；新增 3 项全局测试覆盖多对象分隔与 NUL、全部 256 种字节和可见性、空全局表。手写 `/tmp/rxcheck/global/m1.rx` 包含算术、局部变量、分支和三个 I/O 内建，自写汇编在 REIMU 的两个分支输入均输出正确；同一汇编通过 Clang 23.1.1 汇编检查，LLVM 22 尚未本机验证。

**M1 验证结果**：`cargo test --quiet` 为 **143/143**；`make test STAGE=codegen`（含重新构建）为 **60/60，115/115 组 io**。官方运行产物在 `target/tests/run-1z2wefsk/`，汇总日志为 `/tmp/rxcheck/global/codegen.log`。构建仍有现存前端／IR 告警，测试解释器还有删除旧变体后遗留的不可达通配分支告警。

**Call/Ret 补充验证**：隔离副本的 mach／select／phi／emit 测试 **47/47**，覆盖参数寄存器计数、sret、memcpy 和返回值 use。

**M4 当前进度**：后端用 23 色着色一次。普通指令和条件分支的 spill 源用 `t0/t1` 加载，同值共享一次加载，spill 目标用 `t2` 写回。其余虚拟寄存器按着色结果写回，再统计 callee-saved。栈槽按 4 字节对齐，大偏移在定帧阶段展开。回归点包括 `spill_reloads_both_conditional_branch_operands`（`loop-state-merges`）和 `spill_slots_align_and_large_offsets_expand_at_frame_finish`（`comprehensive-large-frame`）。全量单测 152/152，官方 CodeGen 60/60、115/115 组 io。

**DCE 已接入中端。** 在 `mem2reg`、常量折叠和 CFG 清理之后，从函数仍持有的块收集起点并清扫死指令。`scalar-optimization` 和 `pruned_call_and_return_do_not_keep_computations_alive` 覆盖死块残留导致的漏删。修正版单测 159/159，官方 CodeGen 60/60、115/115 组 io。

**单基本块叶子函数内联已接入。** 调用点复制被调函数的指令并重映射操作数。返回计算结果时复用原调用的 `ValueId`，返回常量时把该值登记为常量，转发实参时统一替换调用方用点。`integer-mixing` 中的 `call @__rx.mix` 已从优化 IR 消失。单测 162/162，官方 CodeGen 60/60、115/115 组 io。

**直接尾递归已接入。** 同一函数的所有 `call + ret` 尾位置共用一个循环头，参数 `phi` 区分外部入口与各条回边。专项回归覆盖多个回边、参数交换、丢弃自调用结果和保留栈槽。手写程序在 REIMU 的 1 MiB 栈下执行 150,001 次递归迭代。单测 164/164，官方 CodeGen 60/60、115/115 组 io。73 份优化后的官方 `.ll` 通过 LLVM 23 verifier，本机 LLVM 22 待验。

**常量除法和取模已接入指令选择。** 边界回归 `constant_division_and_remainder_match_integer_arithmetic` 覆盖除数 `0x8000_0001u32` 和 `0xffff_ffffu32`，防止无符号位模式被取绝对值。单测 166/166，官方 CodeGen 60/60、115/115 组 io。

**当前性能基线**为 31,178,246,201 个 REIMU 周期，官方 Optimization 13/13、39/39 组 io。各次优化的变化见 §1.4。

**M1 出口判据**：一段手写程序（算术 + 局部变量 + 分支 + `get_i32` / `println_i32`，无 phi、无用户自定义函数、无 >8 参数）经 `--stage=codegen` 产出 `.s`，REIMU 跑出的 stdout 与预期逐字节相符；`cargo build` 不新增告警。

**CodeGen 收尾**：M2–M6 见 §1.3。

**最近一次全绿基线**（M1 出口时重跑，量数前先 `cargo build`）：`lex` 53/53 · `parser` 442/442 · `semantic` 236/236 · `ir` 60/60（115 组 io）。

---

## 1. 阶段任务安排

### 1.1 里程碑

假设第 1 周为 9/14–9/20。

| 周 | 截止（周日 23:59） | 交付 | 要清的测试点 | 权重 | 本机状态 |
|---|---|---|---|---|---|
| 4 | 2026-10-11 | AST 验收 | `lexer` 53 + `parser` 442 = **495** | 15% | 已达标 |
| 8 | 2026-11-08 | IR 验收 | `semantic` **236** + `ir` **60**（× 115 组 io） | 15% | 已达标 |
| 12 | 2026-12-06 | CodeGen 验收 | `codegen` **60** × 115 组 io 全对 | 20% | **进行中** |
| 16 | 2027-01-03 | Optimize 验收 | `optimization` **13** × 39 组 io 全对 | 通过 35% + 排名 15% | 未开始 |

「要清的测试点」是验收判据，不是加分项；manifest 的 `compilation_success` 就是通过/不通过的定义（§2.1）。每个阶段另含 Code Review 分，Review 失败 = 该阶段未完成。

### 1.2 各阶段验收判据

| 阶段 | 判据 |
|---|---|
| AST | `lexer` 53/53、`parser` 442/442；负例正常拒绝（退出码 1，不崩溃、不超时） |
| IR | `semantic` 236/236；`ir` 60/60——`.ll` 被 **clang -O0** 收下，且 115 组 io 的 stdout 逐字节相符 |
| CodeGen | `codegen` 60/60，115 组 io 的 stdout 逐字节相符（不是"能跑起来"） |
| Optimize | `optimization` 13/13 × 39 组 io 全对；六项必做优化齐全；周期数进排名 |

### 1.3 CodeGen 里程碑

| 里程碑 | 内容 | 验证 | 状态 |
|---|---|---|---|
| M0 | driver 分派、`config.mk` 的 `> {output}`、空后端发 `.text` | harness 走到后端并产出 `program.s` | ✅ |
| M1 | `Selector` 直线下降 + 直接调用 + MIR + 发射器 + 全局数据 + 栈槽基线 | 手写小程序走 REIMU（stdout 逐字节） | ✅；官方 CodeGen 同时通过 60/60 × 115 io |
| M2 | 六张预处理表 + 折叠 + 剩余 IR 形状 + 栈实参 / Memcpy / ABI 边角 | `integer-arithmetic`、`calls-recursion-and-abi` | |
| M3 | phi 消除 + 临界边 + 并行复制（边拆分块、复制临时 vreg） | `loops-and-jumps`、`loop-state-merges` + 单测 | phi 单测完成；REIMU 回归待后续模块落地 |
| M4 | 活跃性 + 图着色 + spill（替换栈槽基线） | 全量 `STAGE=codegen` 不回退 | 23 色单轮版通过 60/60 用例和 115/115 组 io |
| M5 | 大偏移 / 分支范围合法化 | 全量 + `comprehensive-large-frame` | |
| M6 | 全量回归 + 文档收尾 | 60/60 × 115 io | |

- 数据布局：标量 4 字节 4 对齐，`bool` 1 字节，`()` 0 字节，`&[T; N]` 一个 word。
- 内建 `get_i32` / `print_i32` / `println_i32` 与 `__rx_alloc` 已在 IR 里发成函数体，后端按普通调用照译。
- 全量回归脚本 + CI（每次 push 自动跑）。

### 1.4 Optimize 顺序

按依赖顺序推进，每完成一项跑一遍全量周期数统计：

1. 常量传播 + 死代码消除（先做折叠，再处理常量分支与死代码）
2. CFG + 活跃性分析 → 寄存器分配（图着色 + 溢出；M4 已有基线）
3. 内联（配合内联后的常量传播收益最大）
4. 尾递归优化（已覆盖同块直接返回。下一版处理通过汇合块 `phi` 转发调用结果的尾位置）
5. 除法/模数优化（已接入指令选择：2 的幂用移位或掩码，一般常量用乘积高位。用 `jacobi-stencil`、`merge-sort` 和 `recursive-heap-tree` 检查汇编及周期）
6. 按周期数选择可选优化，包括 GVN/CSE、循环不变量外提、强度削减、窥孔、分支布局和复制偏好着色。复制偏好着色优先看 `loop-state-merges` 的收益，并用 `live-state-calls` 检查 spill 回归。

排名冲刺期保留可回退的 tag。

#### 性能记录

每次完成优化后运行 `make test STAGE=optimization`。同一套 13 个 workload、39 组输入全部通过后，保存每组的 REIMU `Total cycles` 到 [optimization-cycles.json](optimization-cycles.json)，并追加一行。总周期是 39 组之和。几何平均变化先将每个 workload 的三组周期相加，再取 13 个「本次 ÷ 上次」比值的几何平均并减一。负数表示周期下降。

2026-12-01 使用同一个 REIMU 版本 `66dcdbd` 重测栈槽后端、23 色版本和当前版本。中间两个开发快照采用当时留存的报告，各阶段均通过 39 组 Optimization 输入。

| 版本或改动 | 总周期 | 总周期变化 | 几何平均变化 | 周期发生变化的输入 |
|---|---:|---:|---:|---:|
| 栈槽后端 `a1f8f64`，关闭中端优化 | 505,469,966,461 | — | — | — |
| 同一版本开启 mem2reg | 348,724,436,875 | −31.0099% | −32.8481% | 39/39 |
| 23 色图着色寄存器分配 `2ef592a` | 32,478,827,650 | −90.6864% | −91.4991% | 39/39 |
| 初版常量折叠与常量分支折叠 | 32,394,641,377 | −0.2592% | −0.7059% | 30/39 |
| CFG 与 `phi` 清理、移位和布尔取反修正 | 32,394,641,377 | 0% | 0% | 0/39 |
| 整数回绕与除法、取模边界修正 `6f1d62d` | 32,394,641,377 | 0% | 0% | 0/39 |
| 初版 DCE（遍历整个 arena） | 32,332,972,020 | −0.1904% | −0.4585% | 30/39 |
| DCE 沿函数块列表遍历 | 32,159,170,440 | −0.5375% | −0.3078% | 3/39 |
| 单基本块叶子函数内联 | 31,271,461,717 | −2.7604% | −12.6143% | 3/39 |
| 直接尾递归与 `Module` 接口复用 | 31,271,461,717 | 0% | 0% | 0/39 |
| 常量除法与取模 | 31,178,246,201 | −0.2981% | −0.1760% | 18/39 |

初版常量折叠合计节省 84,186,273 个周期。按 workload 看，`large-control-flow` 下降 4.1967%，`integer-mixing` 下降 2.9817%，`scalar-optimization` 下降 0.8871%。前两次常量折叠相关快照的 CodeGen 分别为 55/60 和 59/60，整数边界修正后为 60/60。

2026-12-03 用 REIMU `66dcdbd` 对比关闭 DCE、初版 DCE 和修正版，三组均通过 39 组输入。关闭 DCE 的逐输入周期与 `6f1d62d` 一致。修正版相对关闭 DCE 总周期下降 0.7269%，13 个 workload 的周期几何平均下降 0.7649%。`graph-bfs` 上升 0.1607%，变化已出现在初版 DCE。

修正遍历后，`scalar-optimization` 的 `unused` 两条乘法从优化后的 `.ll` 消失，三组周期合计从 4,424,255,885 降到 4,250,454,305（−3.9284%），其余 workload 的周期与初版 DCE 一致。另测 100,000 次循环，每轮计算仅供常量死分支使用的 `i * 12345 + 7`，三版均输出 `350000`。关闭 DCE、初版和修正版分别为 2,701,588、2,701,587、2,001,587 个周期，修正版相比关闭 DCE 下降 25.91%。

2026-12-03 用 REIMU `66dcdbd` 重测 `1372e5e` 作为内联基线，39 组周期与上次 DCE 记录一致。内联使 `integer-mixing` 三组周期合计从 1,073,758,854 降到 186,050,131（−82.6730%），其余 36 组周期相同。将 `mix` 内联到循环后，每轮省掉一次调用和 `mix` 中保存、恢复 `s0`、`s1` 的四条访存指令。

2026-12-04 用 REIMU `66dcdbd` 验证常量除法与取模。`jacobi-stencil` 的三组周期合计下降 1.7604%，`recursive-heap-tree` 下降 0.3625%，`merge-sort` 下降 0.0967%。18 组输入的周期下降，其余 21 组相同。

---

## 2. 参考（判分口径与工具）

### 2.0 在线评测机（<https://rxoj.site>）

- **提交单位是「公开 Git 仓库 + 一个 ref」**，只认推上去的提交；本地未 push 的改动不存在。日志（`build_log` + 逐用例 verdict / cycles）在网页上看。
- **四个 suite**：Semantic / LLVM IR / Code generation / Optimization；选一个等于跑它前面所有 stage。
- **计分只认 `optimization`**：`score = 该用例 Rust 基线 cycle ÷ 我们的 cycle` 的几何平均；基线取 Rust `-O0/1/2/3/s/z` 里正确且最低的 total。1.0 = 打平 Rust。
- 判分机 **没有 `lexer` / `parser` 两个 stage**；这两段只用于课程验收。

### 2.1 测试点接入

| stage | 用例 | 正 / 负 | 在问什么 |
|---|---|---|---|
| `lexer` | 53 | 30 / 23 | 分词；负例 = 词法错误 |
| `parser` | 442 | 365 / 77 | 解析；80% 是语法碎片，靠 `metadata.entry` 指定入口 |
| `semantic` | 236 | 69 / **167** | 语义检查；负例占七成 |
| `ir` | 60 | 60 / 0 | 与 `codegen` 同源同 io，走 `IR` → clang -O0 → RUN |
| `codegen` | 60 | 60 / 0 | 编译成汇编跑 REIMU，**115 组 io** 逐字节比对 |
| `optimization` | 13 | 13 / 0 | 同上，**39 组 io**（每个 workload 三组） |

**三条判分口径**：

1. `compilation_success: true` → 必须接受；`false` → 必须**正常拒绝**（退出码 1）。崩溃、信号、超时一律算失败。
2. 不要求 AST 序列化，也不要求诊断措辞；只要求退出码 0 / 1。
3. **`ir` 不是独立语料**：`scripts/test.py` 对每个 `codegen` manifest 额外造一条 `ir` 用例，源文件与 io 完全相同。`ir` 的验收是 `.ll` 被下面这条命令收下并跑对：

   ```sh
   clang -S -x ir {output} -o program.s --target=riscv32-unknown-none-elf \
         -march=rv32im -mabi=ilp32 -O0 -mllvm -riscv-no-aliases
   ```

⚠ **官方运行器主动跳过 `lex` / `parse`**（`test.py:190`）⇒ W4 那 495 条由自写的 `scripts/stage_test.py` 补上。Make 目标：`lex-test` / `parse-test` / `sema-test` / `sema-acc`。

**driver 的两个调试开关**（拼写由我们定，官方只执行 `config.mk` 里的 shell 命令）：

| 开关 | 作用 |
|---|---|
| `--stage=<lex\|parse\|semantic\|codegen\|optimization>` | 只跑到该阶段；默认 `optimization` |
| `--entry=<crate\|expression\|typeRef\|item\|letStatement>` | `parse` 阶段选入口；不能"挨个入口试一遍"兜底 |

### 2.2 环境与工具链

**评测入口 = `config.mk` 里的五条命令**（`Makefile` 只负责 export）：

| 命令 | 当前值 / 契约 |
|---|---|
| `BUILD` | `cargo build --quiet --locked && : > {runtime}`；`{runtime}` 必须是普通文件，可空 |
| `SEMANTIC` | `--stage=semantic {source}`；**退出码 0 = 接受，1 = 拒绝** |
| `IR` | `--emit-ll {source} > {output}`；运行器自己调 clang 再 RUN |
| `CODEGEN` | `--stage=codegen {source} > {output}`；RV32IM 汇编写进 `{output}` |
| `RUN` | `xmake run -P vendor/REIMU reimu --memory=256M --stack=1M -f {output},{runtime} -o {stdout} -p {profile}` |

- **`{runtime}` 是 BUILD 与 RUN 之间的传递通道**：BUILD 写进去的字节，会在每条用例执行前铺回 `{output}` 旁边。我们的 IR / 汇编**自足**（运行时符号定义在程序里），所以 `{runtime}` 留空文件；喂 REIMU 时也不再叠 `runtime.s`。
- **判分机没有 `riscv32im-unknown-none-elf` target**（只做 `cargo fetch`，不做 `rustup target add`）⇒ 模板的参考实现不可用，`BUILD` 里那半条已删。`IR` / `CODEGEN` 只有我们自己的编译器可填。
- **本机 clang 必须用 brew LLVM**：`/opt/homebrew/opt/llvm/bin/clang`（Apple clang 不带 RISC-V 后端）。闭环命令 `make ll-run`。
- **macOS 编译 REIMU 必须用 gcc**：
  ```sh
  xmake f -y -P vendor/REIMU -m release -o target/reimu \
      --toolchain=gcc --cc=gcc-16 --cxx=g++-16 --ld=g++-16 --sh=g++-16 --ar=gcc-ar-16
  xmake -y -P vendor/REIMU
  ```
  两个坑：`--ld` / `--sh` 要一起换；`--toolchain=gcc` 不能省。配置缓存在 `vendor/REIMU/.xmake/`（已 gitignore）。
- **后端照非别名形式发指令**：`li rd, imm` → `addi rd, zero, imm`（或 `lui` + `addi`）；`ret` → `jalr zero, 0(ra)`；`mv rd, rs` → `addi rd, rs, 0`；不用 `j` / `ret` / `mv` / `call` / `la` 伪指令。`%hi` / `%lo` 是重定位语法，不是别名。
- **REIMU CLI**：`-f=` 汇编输入 · `-o=` 程序输出 · `-p=` profile · `-i=` 程序输入 · `--memory=`（默认 256MB）· `--stack=`（默认 32KB）· `--silent`（会关掉 profile）· `-t=` 指令上限 · `-w<name>=<value>` 指令权重。

---

## 3. 遗留问题与难点

### 3.1 遗留问题

| # | 问题 | 处理 |
|---|---|---|
| **Q15** | `parser` 的 323 条语法碎片，成功判据是不是"解析完且吃满输入"？ | **暂定五个入口一律消费到 `Eof`**，尾部有剩即语法错误。证据：`entry=crate` 的 `foo` 与 `entry=expression` 的 `f<X>()` 都只能靠"吃满输入 + 既有边界规则"拒掉。语料无反例，风险低；若助教答复不同再改。 |
| **验收材料** | 每阶段「验收材料」具体要交什么，课程没有定义 | 周报邮件问一次；不影响代码推进。W8 / W12 前按「测试全绿 + 文档 + Code Review 自查」准备。 |
| **判分机 RUN** | `vendor/REIMU` 是否随子模块 clone、`xmake` 是否在判分机上 | W12 前必须确认；周报问。**退路**：把 REIMU 源码或预编译二进制 vendor 进仓库，不依赖判分机预装。 |

### 3.2 已结案索引（保留编号供回查）

| # | 结论 |
|---|---|
| Q6 | 六项必做优化是**排名收益项**，不是过测试的闸门；排名公式见 §2.0。测试点里没有任何时间/体积阈值。 |
| Q10 | 泛型实参的上下文标点按 **5 个**切（含 `<<` 的前导 `<`）；`grammar.md` 的表漏了一行。 |
| Q11 | 块形式**可以**当块尾；非末尾无分号的块形式必须 `()`。规则表见 `spec-mapping.md` §2.9。 |
| Q14 | 官方不规定 driver 的 CLI；`--stage=` / `--entry=` 的拼写是我们的自由，守住退出码与 `{output}` 即可。 |
| Q17 | `break` 的条件边界按语料钉住的行为实现；规范没写、语料零命中的边角维持与 `.g4` 一致。 |
| Q18 | 语句位置块形式的后缀规则按语料钉住的行为实现；依据薄弱处见 `spec-mapping-phase1.md` §2.9。 |
| Q20 | 喂 REIMU 的文件表是 `-f {output},{runtime}`，`{runtime}` 由我们 `BUILD` 写；因此自足定义安全，留空即可。 |

### 3.3 难点与风险

| 难点 | 说明 | 何时解决 |
|---|---|---|
| **CodeGen 正确性面** | 指令选择、phi、ABI、帧布局、发射任一处错都会让 io 不符；按 M1–M5 每步用专门目录压，先保基线可跑 | W9–W12 |
| **图着色 + spill** | M4 用图着色替换栈槽基线；spill 重写必须全量不回退，栈槽基线是随时可退的对照组 | W9–W12 |
| **深递归 vs 1 MiB 栈** | `comprehensive-*`（quicksort / shortest-path / owned-tree / stack-machine / large-frame）与 `calls-recursion-and-abi` 压栈深度；帧布局每个字节都要算清 | W9–W12 |
| **大帧 / 大偏移 / 分支范围** | 超过 12 位的栈偏移、超过 ±4 KiB 的条件分支要在发光前合法化；`comprehensive-large-frame` 专门压 | M5 |
| **判分机 RUN 未知** | 见 §3.1；真不行时 vendor REIMU | W12 前 |
| **Optimize 排名** | 13 个 workload 按 cycle 几何平均计分；每项优化后记录周期数，见 §1.4 | W13–W16 |
| **单人开发，无并行冗余** | 每阶段结束打 tag，保证任何时刻都有一个可交付版本 | 全程 |

---

## 4. 每周例行与工程规范

### 4.1 每周例行

- **邮件答疑记录**：每周强制提交；没有提问也要发一封"本周无记录"。
- **线下答疑**：预计每周一次，周四晚翁老师课后。
- **考试**：W4 / W8 / W12 / W16；考试不直接给分，通过 Code Review 影响成绩。
- **Code Review**：至少 4 次（2–3 次常规 + 1–2 次抽查）；每次前跑 §4.2 自查。
- **每周记各 stage 通过率**并写进周报——这是提前发现"要交白卷"的唯一信号。

### 4.2 工程规范（为 Code Review 服务）

- 一个功能一个 commit；分支开发；每阶段结束打 tag（`ast` / `ir` / `codegen` / `optimize`）。
- **`tests/official/` 与 `scripts/stage_test.py` 是只读的**：不改官方语料与 runner 的取数范围。自造临时用例放 `/tmp/rxcheck/` 本地跑；`tests/custom/` 不被 runner 扫描，放进去是死的。
- 模块顶部写清职责与数据流；关键算法（mem2reg、支配树、图着色等）注明出处。
- 提交前跑全量测试，CI 绿了再推。
- 红线：**对数据点特判**、**参考他人代码**（抄袭判定无例外）。
- **AI 使用边界**（落实根目录 `CLAUDE.md`）：
  - ✅ 设计讨论、规范解读、代码审查、找 bug、辅助脚本、写文档。
  - ❌ **一次端到端生成超过 300 行代码**（测试程序不计）；❌ 直接粘贴 AI 产出的整文件而不理解。
  - 当前分工：后端骨架（数据结构定义、函数签名、规则表）、driver 接线、单测、文档由 AI 写；`select` / `phi` / `regalloc` / `emit` 的 `impl` 真逻辑由你写，AI 负责 debug 与 review（计划批准 ≠ 实现交办，按模块指定）。
  - 每次 Code Review 前自查：能否独立讲清每一行为什么这么写。
