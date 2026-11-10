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

**当前：CodeGen M1**（W9–W12，ddl 2026-12-06）。

**M0 已完成**：driver 的 `codegen` / `optimization` 分派、`config.mk` 的重定向（`> {output}`）、空后端发 `.text`；harness 能走到后端并产出 `program.s`。

**M1 骨架已落**：

| 文件 | 已有什么 |
|---|---|
| `src/backend/mach.rs` | MIR 数据结构 + `MOp::for_each_use_def` / `for_each_reg_mut` |
| `src/backend/abi.rs` | 物理寄存器表与调用约定常量 |
| `src/backend/mod.rs` | `select → phi → regalloc → frame → emit` 流水线 |
| `src/backend/select.rs` | `Selector` 的字段（六张预处理表 + 选择状态）；`impl` 待写 |
| `phi.rs` / `regalloc.rs` / `frame.rs` / `emit.rs` | 函数签名与 `todo!` 占位 |

**`Selector` 的数据结构**（建法见 [`spec-mapping.md`](spec-mapping.md) §8.1）：

| 字段 | 类型 | 服务什么 |
|---|---|---|
| `block_index` | `HashMap<BlockId, MBlockId>` | IR 块 → MIR 块号 |
| `def_block` | `Vec<Option<BlockId>>` | 按 `ValueId` 的定义块，参数记 entry |
| `use_count` / `phi_used` / `outside` | `Vec<u32>` / `Vec<bool>` / `Vec<bool>` | 树切分的三条边界 |
| `outgoing` | `u32` | 调用者栈实参区字节数 |
| `out` | `MFunction` | 正在构建的 MIR |
| `materialized` | `Vec<bool>` | 定义已发出的 IR 值 |

**M1 待写**（按 §4.2 分工由你实现，我 debug / review）：

1. `select.rs`：直线代码**急切下降** + 直接调用（`get_i32` / `println_i32` 这类外部符号）；只需 `block_index` 与 `outgoing` 两项预处理，折叠与其余四张表留到 M2；常量操作数统一走 `operand` / `reg_of` + `emit_alu`（交换律、`Sub` 取负、越界 `Li`）
2. `regalloc.rs`：每个 vreg 一个栈槽的基线分配（`Frame.spill`）
3. `frame.rs`：最终 `frame.size`、`callee_saved`、`save_ra`
4. `emit.rs`：汇编文本、prologue / epilogue、伪指令展开、全局数据

**M1 出口判据**：一段手写程序（算术 + 局部变量 + 分支 + `get_i32` / `println_i32`，无 phi、无用户自定义函数、无 >8 参数）经 `--stage=codegen` 产出 `.s`，REIMU 跑出的 stdout 与预期逐字节相符；`cargo build` 不新增告警。

**紧接着**：M2–M6 见 §1.3。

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
| M1 | `Selector` 直线下降 + 直接调用 + MIR + 发射器 + 全局数据 + 栈槽基线 | 手写小程序走 REIMU（stdout 逐字节） | 进行中 |
| M2 | 六张预处理表 + 折叠 + 剩余 IR 形状 + 栈实参 / Memcpy / ABI 边角 | `integer-arithmetic`、`calls-recursion-and-abi` | |
| M3 | phi 消除 + 临界边 + 并行复制（边拆分块、复制临时 vreg） | `loops-and-jumps`、`loop-state-merges` + 单测 | |
| M4 | 活跃性 + 图着色 + spill（`Liveness`、干涉图、溢出表；替换栈槽基线） | 全量 `STAGE=codegen` 不回退 | |
| M5 | coalescing + 大偏移 / 分支范围合法化 | 全量 + `comprehensive-large-frame` | |
| M6 | 全量回归 + 文档收尾 | 60/60 × 115 io | |

- 数据布局：标量 4 字节 4 对齐，`bool` 1 字节，`()` 0 字节，`&[T; N]` 一个 word。
- 内建 `get_i32` / `print_i32` / `println_i32` 与 `__rx_alloc` 已在 IR 里发成函数体，后端按普通调用照译。
- 全量回归脚本 + CI（每次 push 自动跑）。

### 1.4 Optimize 顺序

按依赖顺序推进，每完成一项跑一遍全量周期数统计：

1. 常量传播 + 死代码消除
2. CFG + 活跃性分析 → 寄存器分配（图着色 + 溢出；M4 已有基线）
3. 内联（配合内联后的常量传播收益最大）
4. 尾递归优化
5. 除法/模数优化（2 的幂 → 移位；常量除数 → 魔数乘法）
6. 增益项按周期数取舍：GVN/CSE、循环不变量外提、强度削减、窥孔、分支布局

每周记录周期数并做本地排名预估；排名冲刺期保留可回退的 tag。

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
| **Optimize 排名** | 13 个 workload 按 cycle 几何平均计分；每周记周期数，避免最后一周才发现差距 | W13–W16 |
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
