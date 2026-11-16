# 三阶段（后端）细节归档

> 本文件是 [`arch.md`](arch.md) 的**三阶段细节归档**：arch.md 里只保留每条的**结论与形状（是什么 / 怎么服务）**，这里放**理由、候选方案对比与实测记录**。
> 实现后端时**不必先读本文件**；Code Review 问"为什么不用方案 a 而用方案 b"时按标题回查。
> 一阶段归档见 [`arch-phase1.md`](arch-phase1.md)，二阶段见 [`arch-phase2.md`](arch-phase2.md)。

---

## 3. 阶段三：后端（交付 CodeGen）

### 3.1 总体决策

#### 3.1.1 后端直接消费内存 IR，不落回 `.ll` 文本

**诱惑**：`printer` 已经能产出 clang 接受的 `.ll`，后端如果吃文本，看起来等于复用接口，还白拿 clang 的语法检查。

**代价**：文本往返要重新做词法 / 语法 / 符号解析；IR 里的 `ValueId`、`BlockId`、类型 arena 全部退化成字符串；一个在内存里能 `O(1)` 拿到的 use-def，变成要重扫全文。clang 的语法检查只发生在 `IR` 一路，`CODEGEN` 的汇编根本不经过 clang（`RUN` 直接喂 REIMU）。

**结论**：`backend::generate(&Module) -> String` 直接吃阶段二的 `Module`；`printer` 与 `backend` 是它的两个平级消费者。

**便宜的回头路**：没有。真要走文本，等于重写一个前端；这条只在"后端完全独立成另一个程序"时才有意义，本项目不需要。

#### 3.1.2 独立的 MIR 层

| | a. IR 直接发汇编 | b. **IR → MIR → 汇编（选定）** | c. AST → 汇编 |
|---|---|---|---|
| 寄存器分配 | 要在 SSA 值上直接分配，phi 的复制无处安放 | MIR 有虚拟寄存器、`Copy` 伪指令、块级 CFG，正好是分配器的输入 | 没有 SSA，活跃性难算 |
| phi 消除 | 得改 IR，破坏 SSA | 在 MIR 上做，IR 不动 | 不适用 |
| 指令选择 | 选择结果和 IR 混在一起，没法单独测 | `select` 的输出是独立数据结构，可单测 | 选择与语义耦合 |
| 代价 | 少一层 | 多一层转换与一份表示 | 最大 |

**结论**：MIR 是选择之后、分配之前的独立层。它保留虚拟寄存器与 `MPhi`，让 phi 消除、分配、发射三步各自只关心自己的事。

#### 3.1.3 不建显式 SelectionDAG

原始想法是"用 DAG 建依赖，注意内存依赖与副作用，再做启发式融合与局部树 DP"。实际拆开看：

- **值依赖**：IR 是 SSA，def-use 链本身就是值依赖图；再建一层 DAG 只是把同一张图抄一遍，还要与 IR 同步。
- **内存依赖**：`Load` / `Store` / `Call` / `Memcpy` 按源码序急切下降，块内顺序天然保住；不需要 alias 分析或内存边。
- **调度**：CodeGen 阶段不做指令调度；DAG 的主要收益（跨指令重排）用不上。
- **寻址模式**：RV32IM 是规整的三地址 load/store ISA，没有 x86 那种复杂寻址；值得折叠的只有常数立即数、`Gep` 地址、`icmp` 进分支三类。

**代价**：放弃全局树覆盖的最优解与调度；RV32IM 上这两项的收益很小。

**便宜的回头路**：规则表已经带 `cost`，`choose_tiling` 是单独函数。将来要接 DP 或调度，只换这个函数 / 在 `select` 与 `phi` 之间加一个 pass，MIR 与下游不变。

### 3.2 指令选择

#### 3.2.1 内存操作急切、纯值延迟

**候选**：

- a. 所有指令严格按源码序下降：简单，但纯计算会被 `store` 挡住，模式匹配折不进 `lw/sw` 的偏移。
- b. **内存操作急切、纯值延迟（选定）**：`Load` / `Store` / `Call` / `Memcpy` 按源码序发；纯值只在被读或到边界时发。
- c. 建内存 DAG 做全局调度：正确性最灵活，但需要 alias 分析，收益在本阶段为零。

**结论**：b。纯值不碰内存，跨过一条 `store` 不改变块内内存顺序；延迟让 `Gep` / `Alloca` / 常数能折进父模式。

**代价**：选择器要维护 `materialized` 集合与 `use_count` / `outside` / `phi_used` 三张表；边界判断写错会导致值在使用点不可用。

**便宜的回头路**：把纯值也改成急切下降即可退化成 a，正确性不变，只是少折几条指令。

#### 3.2.2 规则表 + maximal munch 起步，DP 留接口

**候选**：

- a. 手写每种 `InstKind` 的 `match`：最直接，但规则一多就散，无法比较代价。
- b. **规则表 + 第一条匹配（选定）**：规则按优先级排，`choose_tiling` 取第一条；每条规则带 `cost`，为 DP 留数据。
- c. 一开始就做树覆盖 DP：最优，但需要枚举所有 tiling，CodeGen 阶段时间不够。

**结论**：b。RV32IM 上规则少，第一条匹配已经能覆盖常数立即数、`Gep`、`Cmp` 三类折叠；`cost` 字段让 c 可以后补。

**便宜的回头路**：`choose_tiling` 是唯一入口，换成 `min(rule.cost + Σ best(child))` 不影响规则表与发射。

#### 3.2.3 机器值 id 复用 IR 的 `ValueId`

**候选**：

- a. MIR 自己发一套 `VReg` 编号，维护 `HashMap<ValueId, VReg>`。
- b. **`VReg(v.0)` 直接复用 IR 的 `ValueId`（选定）**，临时值从 `module.values.len()` 起编号。

**结论**：b。调试时 MIR 的寄存器名能直接对回 IR；选择器不需要映射表，只需要 `materialized: Vec<bool>`（按 `ValueId` 下标）记录"这条值的定义发没发"。

**代价**：临时值必须与 IR 值编号区间分开；被折叠掉的值不占 vreg，所以 `VReg` 编号不连续。这两点都不影响分配器（节点集合按实际出现收集）。

**类型选择**：`MBlockId` / `VReg` / `PReg` 一律 `usize`，与 IR 的 arena id 一致。2026-11-08 之前 `VReg` / `MBlockId` 是 `u32`、`PReg` 是 `u8`，每次索引 `Vec` 都要 `as usize`；统一成 `usize` 后这些转换消失。`StackSlot.offset` / `size` 与 `Frame.size` 是 `u32`，`Frame.spill` 的偏移是 `u32`——它们是目标机的字节量，不是 Rust arena 下标；当前 `StackSlot` 不保存 `align`。

**便宜的回头路**：如果将来要做压缩表示，把 newtype 的内部字段换回 `u32`，只需改 newtype 与少数边界转换。

#### 3.2.4 伪指令

`Copy` / `Li` / `La` / `AddrOfSlot` / `LoadIncomingArg` / `StoreOutgoingArg` 都是伪指令，不是最终汇编。

**候选**：

- a. 选择阶段就发真实指令：`Copy` 变 `addi`、`Li` 变 `lui` + `addi`。分配器就无法 coalesce（`addi rd, rs, 0` 与普通 ALU 混在一起），大立即数在选完就固定，`AddrOfSlot` 也拿不到最终帧大小。
- b. **保留伪指令到分配 / 发射（选定）**：分配器看到 `Copy` 可以合并；发射器知道最终帧大小，能展开 `Li` / `La` / `AddrOfSlot`。

**结论**：b。伪指令是"选择器与分配器之间的合同"，不是最终指令。

**代价**：`emit` 必须覆盖每一种伪指令，且 `MOp::for_each_use_def` 要把它们的隐式操作数算对。

#### 3.2.5 操作数改写按角色，不按编号

**候选**：

- a. 照 IR 的 `set_operand(index, value)` 按操作数编号改写。
- b. **`for_each_reg_mut(RegRole, &mut Reg)`（选定）**：按 use/def 角色暴露显式寄存器字段。

**结论**：b。MIR 的 pass 只关心"这个寄存器在 use 还是 def"（基线：use 前载入、def 后存回），没有消费者需要"第几个操作数"；角色化把 16 个变体的 match 收在 `mach.rs` 一处，M2 加变体只改这里。只读的 `for_each_use_def` 仍带隐式操作数（call clobber、`sp`），活跃性必须看见；可变遍历只碰显式字段——隐式操作数是物理寄存器，pass 不该改写。`AddrOfSlot.slot` 虽是 `VReg`，却是 `Frame.alloca` 的 key，不是运行时寄存器，不访问。

**CFG 边**：选择建块时按 IR 终结指令直接填 `preds` / `succs`（`CondBr` 同目标归一成 `Jump`），构造即满足不变式；M1/M2 没有改边的 pass，不建 `rebuild_cfg`。M3 的 `split_edge` 增量维护三边，重建最多留作调试校验。

**便宜的回头路**：真需要定位某个操作数时，再加带下标的访问器；现有角色遍历不动。

#### 3.2.6 块内指令直接存 `MOp`

**候选**：

- a. `MInst { op: MOp }`，给每条指令留一个 wrapper。
- b. **`MBlock.insts: Vec<MOp>`（选定）**。

**结论**：b。单字段 wrapper 不携带 `MOp` 之外的信息，也没有消费者需要逐条指令的元数据；IR 的 `Instruction` 有 `result` / `span`，MIR 的结果寄存器已经在 `MOp` 字段里，且暂不需要 span。

**什么时候回头**：要往每条指令挂 `span`（后端诊断 / 调试输出）、分支松弛或调度标记时，再引入 `MInst { op, span }`；改动限于 backend。

#### 3.2.7 块内联在函数里，不建模块级 arena

**候选**：

- a. 照 IR：`Module` 级 `Vec<MBlock>` + 模块级 `MBlockId`，`MFunction.blocks: Vec<MBlockId>`。
- b. **`MFunction.blocks: Vec<MBlock>`（选定）**，`MBlockId` 是函数内下标。

**结论**：b。MIR 的消费者全是逐函数的（`select → phi → regalloc → frame`），`Call` 只带符号名，`preds` / `succs` / `MPhi.incoming` 只指本函数块——没有跨函数的 MIR 引用。内联让每个 pass 只拿一个 `&mut MFunction` 就能插块、改边、加 spill 槽，`MFunction` 也能整体 move 进 `Vec<MFunction>`；arena 版要么给 `MFunction` 加生命周期，要么每次 pass 多传一个模块级 arena，只换来当前无人需要的全局块编号。

**为什么 IR 可以、MIR 不照做**：IR 的 `ValueId` 要在模块内标识形参、常量、全局和指令结果，`Inst.result ↔ ValueKind::Inst` 靠 id 互指，pass 还要按 `ValueId` 稠密索引侧表——这些引用跨函数、跨表，必须有一个模块级 arena 兜住。MIR 没有"MIR 值指向 MIR 指令"的引用，`VReg` 只是编号（定义就在写它的指令里），块和指令也就没有进 arena 的必要。

**代价**：将来若真有需要**同时读两个函数 MIR 块**的 pass（如过程间寄存器分配、全局指令调度），才要把 `MFunction.blocks` 换成 `Vec<MBlockId>` + 模块级 arena。**内联不在此列**：课程的内联是 IR pass（§4.1）；即便在 MIR 上做，也是把被调函数的块**复制**进调用者的 `MFunction.blocks`——调用者自己的 `Vec` 就是目标 arena，复制后不再引用被调函数的块。LLVM 的 `MachineFunction` 与 rustc 的 `mir::Body` 同样各自持有块表，没有模块级机器块 arena。`MBlockId` 已是 newtype，真需要时改动机械。

#### 3.2.8 常量解析留在选择器，ALU 发射不碰 `Module`

**候选**：

- a. `MBlock::emit_alu(op, lhs: ValueId, rhs: ValueId)`：发射点把 IR 值直接交给 MIR 层，由它自己查常量。
- b. `Selector::emit_alu(op, lhs: ValueId, rhs: ValueId)`：一个方法同时做常量解析与指令编码。
- c. **两层拆分（选定）**：`Selector` 的 `const_i32` / `operand` / `reg_of` 读 `&Module` 解析操作数；自由函数 `emit_alu(out: &mut MFunction, ...)` 只接收 `Operand`，负责交换律归一、立即数范围检查与临时寄存器分配。

**结论**：c。a 会让 `mach.rs` 依赖 IR 的 `ValueId`，且 `MBlock` 拿不到 `MFunction::alloc_vreg`，放不进 12 位的常量无法 `Li`；同时 `&mut out.blocks[b]` 与 `&mut out` 的借用会打架。b 能工作，但单测必须构造 `Module`，而 `Module` / `TyArena` 的构造器是 `ir` 私有的；把编码逻辑做成自由函数后，测试只需一个裸 `MFunction`。M2 的规则表也正好把 `emit_alu` 当作规则动作调用，签名不用改。

**代价**：每个使用点要自己选对 `operand`（`MPhi.incoming`）还是 `reg_of`（需要 `Reg` 字段的 `Store` / `CondBr` / `Cmp`）；非标量常量（`Aggregate` / `Bytes`）在 `operand` 里是 `unreachable!`，必须由使用点先落地。`MOp::AluRI` 的契约同时收紧：`Sub` 不进入 `AluRI`，选择器先归一成 `Add` + `wrapping_neg()`。

**便宜的回头路**：M2 若把 `operand` 改成走 `materialize(v)`，只改 `Selector::operand` 一处；`emit_alu` 及其单测不受影响。

**终结指令的存储**：MIR 使用独立的 `MBlock.term: MTerm`，普通指令保存在 `insts`。这让 phi 复制可以直接追加，避免依赖 `insts.last()` 的位置约定，也能在类型上阻止算术指令占据终结指令字段。代价是活跃性、寄存器改写和发射需要分别访问 `insts` 与 `term`。CFG 从选出的 `term` 建立，避免选择器只填边表却漏发跳转。

### 3.3 phi 消除

#### 3.3.1 在 MIR 上消，不在 IR 上消

**候选**：

- a. 在 lowering / IR pass 里消 phi：IR 不再是 SSA，后续优化与 verifier 都要改；复制得插进 IR，还要处理 SSA 重命名。
- b. **在选择之后、分配之前，于 MIR 上消（选定）**：IR 保持 SSA；`MPhi` 的 incoming 可能已经是折叠后的 `Operand::Imm`（这类入值直接发 `Li`，与寄存器复制统一按依赖排序）；寄存器源的复制是 `Copy` 伪指令，分配阶段能 coalesce。

**结论**：b。代价是 MIR 多一个 `MPhi` 节点、`phi` pass 多一趟；换来的是 IR 不被后端污染。

**便宜的回头路**：`MPhi` 只在 `mach.rs` 与 `phi.rs` 出现；如果改在 IR 上消，删掉这两个即可，分配器接口不变。

#### 3.3.2 临界边判据：前驱的后继数

复制插在 `P` 的终结指令之前。只要 `P` 还有别的出边，复制就会在那条边上也执行——所以判据是 `P.succs.len() > 1`，不是 `B.preds.len() > 1`。

例：`entry` 同时跳到 `then` 和 `join`，`join` 有来自 `entry` 与 `then` 的 phi。若不拆 `entry→join`，`entry` 的 phi 复制会在 `entry→then` 边上也执行，覆盖 `then` 里的计算。拆出一个只含 `Jump join` 的 `entry_join` 后，复制只在那条边上执行。

**代价**：多一个块、多一条 `Jump`。**便宜的回头路**：没有，正确性必需；但拆边条件可以放宽（只在 phi 块有多个前驱时拆），收益是少几个块，风险是漏拆。

#### 3.3.3 并行复制：sequentialize vs 全临时

**候选**：

- a. 每条 phi 先写一个新临时 vreg，再统一写回 dst：正确、实现最简单，但复制条数翻倍，且掩盖顺序 bug。
- b. **cycle-breaking sequentialize（选定）**：反复发"目标不是任何待处理复制的源"的复制；只剩环时用临时打断。
- c. 用交换指令 / 并行复制硬件：RV32IM 没有。

**结论**：b。它产生的 `Copy` 最少，分配阶段更容易 coalesce；算法本身就是课程要学的并行复制消解。

**实现取舍**：待处理复制保存在 `Vec<(VReg, Operand)>`，另用 `HashMap<Reg, usize>` 记录每个寄存器作为待处理源的使用次数；零计数不保留。就绪判断只需查目标是否在计数表中，发出复制后递减源计数，打断环时把旧源计数整体转移给临时寄存器。计数支持同一源的多次读取；代价是需要同步维护这条不变式。每条边 n 项复制的顺序化在哈希操作平均 O(1) 下为 O(n²)，额外空间 O(n)。

**代价**：就绪条件写错会出现"先覆盖源"的经典 bug；必须有单测钉住 `{a<-b, b<-5}` 与 swap 环（`b<-5` 是 `Li`，排在 `a<-b` 之后）。

**便宜的回头路**：a 是永远正确的 fallback；若 b 在某个边角出错，可临时切到 a 保交付，再修 b。

### 3.4 寄存器分配

#### 3.4.1 先栈槽基线，再图着色

**候选**：

- a. 直接写图着色：一步到位，但第一次端到端失败时无法判断错在选择、phi 还是分配。
- b. **先每个 vreg 一个栈槽，过 60/60；再用图着色替换（选定）**。
- c. 永远用栈槽：正确但慢，优化阶段会被别的组拉开。

**结论**：b。栈槽基线让"选择 + phi + ABI + 发射"在没有活跃性分析的情况下先闭环；图着色只替换 `regalloc::run` 的内部，前面全部不动。它不是降级，而是把 bug 定位面切开。

**代价**：多写一版分配器；栈槽版会掩盖"值跨调用 / 跨块"的活跃性问题，但那是图着色阶段要暴露的。

**便宜的回头路**：图着色出问题时，把 `regalloc::run` 切回栈槽版即可交付。

#### 3.4.2 Chaitin-Briggs 图着色 vs 线性扫描

| | a. 线性扫描 | b. **Chaitin-Briggs 图着色（选定）** |
|---|---|---|
| 实现复杂度 | 低：按活跃区间排序、维护活跃列表 | 中：活跃性、干涉图、simplify/select、spill |
| 代码质量 | 一般，活跃区间有洞时浪费寄存器 | 更好，能利用不连续区间 |
| coalescing | 难做，容易把区间拉长 | 天然支持，Briggs / George 判定 |
| 编译速度 | 快 | 慢一些，但课程程序规模小 |
| 学习价值 | 经典但偏工程 | 课程重点，Code Review 常问 |

**结论**：b。`K = 26`（32 个物理寄存器减去 `zero` / `ra` / `sp` / `gp` / `tp` 与保留 `t6`）。simplify 阶段反复移除度数 `< K` 的节点；没有候选时乐观压入 spill 候选；select 给不出颜色才真溢出。

**代价**：实现与调试成本高；溢出重写要重算活跃性并循环到不动点。

**便宜的回头路**：分配器接口只有 `run(&mut MFunction)`；线性扫描可以作为另一个实现接进来，`phi` / `frame` / `emit` 不变。

#### 3.4.3 coalescing：Briggs / George

`phi` 消除产生大量 `Copy`；不合并也能正确，但会多出 `addi rd, rs, 0`，并且增加寄存器压力。

- **Briggs**：合并后邻居数 `< K` 就合并（保守）。
- **George**：当 `src` 是预着色寄存器（如 `a0`）时，检查 `dst` 的每个邻居是否都与 `src` 冲突；都冲突才不合并。

**结论**：先做 Briggs；`src` 是 `a0..a7` 时用 George。coalescing 放在 simplify 之前。

**代价**：编译期多一轮邻居统计；实现错会合并不该合的节点，导致着色失败。

**便宜的回头路**：关掉 coalescing，正确性不变，只是多几条 `mv`。

#### 3.4.4 保留 `t6`，可分配集合排除 `zero/ra/sp/gp/tp`

发射阶段需要临时寄存器做三件事：大立即数的 `lui`、大栈偏移的地址计算、分支松弛的跳转。这些临时不能与分配结果冲突，所以固定保留 `t6`。M1 栈槽分配器也用它合法化新插入的大偏移访存。

`zero` 不作为可分配颜色（写它无效）；`ra` / `sp` 有固定用途；`gp` / `tp` 在 REIMU 的运行时里有约定。可分配 26 个。

**代价**：少 1 个颜色（`t6`），极端压力下多溢出一点。

**便宜的回头路**：如果 26 个不够，可把 `t6` 还给分配器、改用 spill 槽做临时；但发射代码要改，不便宜。

### 3.5 栈帧与 ABI

#### 3.5.1 帧布局候选

| | a. outgoing 在 `sp+0`，callee-saved 固定 52B 保留区（选定） | b. outgoing 在底、保存区按实际用量 | c. 动态 alloca |
|---|---|---|---|
| alloca 偏移 | 区内偏移选择时确定，区基址为 outgoing + 52 | 区内偏移可提前确定，区基址等分配结果 | 运行时算 |
| 调用边界 | outgoing 紧贴 `sp` | outgoing 同样紧贴 `sp` | 复杂 |
| 浪费 | 52 字节固定保留 | 无 | 无 |
| 实现 | 最简单 | 中等 | 最复杂 |

**结论**：a。callee-saved 区固定 13 个槽（`s0-s11` + `ra`），不随实际用量改变布局；prologue/epilogue 只存取实际用到的 s 寄存器。当前实现把 alloca 偏移记为区内偏移，之后统一加 `outgoing + 52`；spill 槽在其后追加。固定保存区简化各区地址换算，但不是提前记录区内偏移的必要条件。

**代价**：保存区固定占 52 字节，整个帧向上取整到 16 后至少 64 字节；深递归时这是固定开销。`comprehensive-*` 的递归深度要按 1 MiB 栈核算。

**便宜的回头路**：若深递归爆栈，可改成 b（按实际 callee-saved 用量压缩），需在分配后确定 alloca 区基址并重新安排 spill；区内偏移可以保留。

#### 3.5.2 栈实参与 >8 参数

第 `i` 个栈实参（`i >= 8`）在 `callee_sp + frame.size + 4 * (i - 8)`；调用者写在自己的 `sp + 4 * (i - 8)`。传入参数属于调用者帧，不计入被调方的 `size`。当前 `Frame.outgoing` 在选择各调用时取最大值；alloca 使用相对本区的偏移，不依赖提前扫描调用区。spill 在选择结束、调用区大小已知后分配。

**候选**：a. 固定 outgoing 区（选定）；b. 每次调用前动态调整 `sp`。b 可以缩短调用区占用时间，但需按调用点维护 `sp` 变化、换算局部槽偏移，并保证调用边界的 16 对齐；a 使用统一的固定偏移。

**便宜的回头路**：如果帧太大，可把 outgoing 改成按调用点动态调整；发射器与 `StoreOutgoingArg` 要改。

#### 3.5.3 sret 照常走 `args[0]`

`sret` 在 IR 里就是隐藏的 `params[0]`（阶段二已定，见 [`arch-phase2.md`](arch-phase2.md) §2.3.1）。后端不需要认识 `sret` 属性：照常把 `args[0]` 当第一个实参传进 `a0`，被调方写那块内存，调用方之后 `Load` 结果。这样后端只有一套调用形状。

**候选**：a. 按 sret 特判、单独走一条返回路径；b. 当成普通指针参数（选定）。b 少一条路径，代价是 IR 必须已经压好 `params[0]`。

#### 3.5.4 内部函数也守 psABI

严格说，只有机器 `main`、REIMU libc、三个 I/O 包装这些外部边界必须守 psABI；内部函数可以自定义调用约定（例如参数放 `s` 寄存器）。

**结论**：内部也守 psABI。两套约定 = 两套保存/恢复逻辑 + 两套调用点代码，bug 面翻倍；统一约定让 `Call` 的 clobber 集合只有一张表。

**代价**：内部调用多用 `a0-a7`，寄存器压力略大。

**便宜的回头路**：如果某类内部函数（如小 helper）成为瓶颈，可加"内部快速调用约定"，但只限无外部可见性的函数，且要单独维护。

#### 3.5.5 形参在入口用 Copy 定义

**候选**：a. 入口为每个形参发 `Copy { dst: VReg(param), src: P(a0+i) }`（前 8 个）或 `LoadIncomingArg`（其余）（选定）；b. 把形参 vreg 预着色成 `a0+i`，不发光 Copy。

**结论**：a。vreg 是函数内部的编译期名字，分配后消失；调用者与被调者（更不用说 libc / REIMU 这些外部边界）没有共享的 vreg 空间，传值只能通过 ABI 的物理位置。入口 Copy 是 callee 侧的那次翻译，让形参和其他值一样有唯一定义点；分配器把形参分到 `a0` 时同色合并、Copy 消失，分到别处时这条 move 本来也必须存在。b 省一条 MIR，但会产生"没有定义指令的活入 vreg"，liveness / 材料化 / 发射都要为它开特例，且 `a0-a7` 被调用复用时仍要另存。

**为什么不是"调用者直接写被调者的形参 vreg"**：那要求调用者发指令时就知道被调者分配后的物理位置。被调者的分配独立于（且可能晚于）调用者，递归时自我循环，外部函数根本没有 vreg；即使能全程序排序，写进被调者选的任意寄存器还会覆盖调用者活着的值，最终仍得约定一组位置——那组位置就是调用约定。

**代价**：MIR 多一条 `Copy`，入口多一个定义点。

**便宜的回头路**：若入口 move 成为热点，可对入口 Copy 单独做预着色（把 `dst` 直接改成 `P(a0+i)`），只影响选择器这一处。

### 3.6 发射

#### 3.6.1 非别名形式

模板给 clang 传 `-mllvm -riscv-no-aliases`；后端照同样风格发 `jalr zero, 0(ra)`、`addi rd, rs, 0`，不用 `ret` / `mv` / `j` / `call` / `la`。

**理由**：REIMU 与 clang 集成汇编器都接受；输出与 clang 的反汇编形状一致，方便对照。**代价**：文本略长。**便宜的回头路**：别名形式两边也都认，但模板的 `-riscv-no-aliases` 是既定口径，不换。

#### 3.6.2 `Li` 拆分

REIMU 的 `split_lo_hi` 是 `hi = (imm as u32 + 0x800) >> 12`、`lo = sign_extend12(imm & 0xFFF)`；`lui` 取高 20 位，`addi` 加符号扩展的低 12 位。这样 `0x800` 这类边界值也能得到正确结果（`hi` 进位、`lo` 为负）。

**候选**：a. 直接发 `li` 伪指令——REIMU 不支持；b. 自己拆（选定）；c. 用 `lui` + `ori`——`ori` 不做符号扩展，边界值会错。

**代价**：大常数多一条指令；**便宜的回头路**：若拆分有 bug，可先用常量池（`.word` + `la`）兜底，正确但慢。

#### 3.6.3 分支松弛

RISC-V 条件分支是 B 型，范围 `[-4096, 4095]` 字节；`jal` 是 J 型，±1 MiB。大函数 / 大帧会让条件分支超范围。

**候选**：a. 假设不超范围（简单，但有大函数越界风险）；b. 先布局，再对超范围的条件分支改成"反向条件 + `jal`"；c. 所有条件分支都发长形式（当前基线）。

**当前实现**：先采用 c，全部条件分支发 `b<inv> skip; jal zero, then; skip: jal zero, else`。它无需地址布局与迭代，能直接保证条件跳转范围；代价是每条条件终结指令占三条机器指令。后续优化再采用 b，仅对超范围分支展开。

**范围边界**：c 只消除条件分支的 ±4 KiB 限制，`jal` 仍需处于约 ±1 MiB 内。

#### 3.6.4 只读全局字节串

当前仅将运行时格式串的 `ConstKind::Bytes` 发射到 `.rodata`，不实现通用聚合全局布局。Rx 没有 `static` 声明，源码 `const` 直接使用编译期值，因此目前没有 `.data` / `.bss` 的对象来源。

采用十进制 `.byte`，每行最多 16 字节，直接保留 NUL、引号、反斜杠与非 ASCII 字节，避免字符串转义规则。格式串很短，不需要 `.zero` 压缩。定义与引用都沿用去掉 `@` 的裸名；不输出 `.globl` 即保持文件局部，无需仅为隐藏符号而重新命名为 `.L`。

### 3.7 决策表

| # | 决策 | 一句话理由 | 便宜的回头路 |
|---|---|---|---|
| 1 | 后端直接吃内存 IR | 保住 id / 类型 / use-def，不重写文本前端 | 无（等于重写后端） |
| 2 | 独立 MIR 层 | 分配器需要虚拟寄存器、`Copy` 与块级 CFG | 合并回 IR 需重写分配 |
| 3 | 不建显式 SelectionDAG | SSA def-use 已是值图；本阶段不调度 | `choose_tiling` 可换 DP |
| 4 | 内存操作急切、纯值延迟 | 保内存序，同时允许地址/常数折叠 | 全急切，少折几条 |
| 5 | 规则表 + maximal munch | 规则少，先跑通；`cost` 为 DP 留数据 | 换 `choose_tiling` |
| 6 | `VReg` 复用 IR `ValueId` | 调试可对回，省映射表 | 独立编号 + HashMap |
| 7 | id 统一 `usize` | 与 arena id 一致，消掉 `as usize` | 换回 `u32` 只改 newtype |
| 8 | 保留 `Copy` / `Li` / `La` 等伪指令 | 分配器能 coalesce，发射器知道最终帧大小 | 选择阶段直接发真指令 |
| 9 | phi 在 MIR 上消 | IR 保持 SSA；incoming 可带立即数；复制可合并 | 改到 IR 上消 |
| 10 | 临界边判据看前驱后继数 | 复制会在前驱的每条出边上执行 | 无（正确性必需） |
| 11 | 并行复制用 sequentialize | 复制条数少，便于 coalesce | 全临时版兜底 |
| 12 | 先栈槽基线，再图着色 | 把选择/phi/ABI 的 bug 与分配切开 | 切回栈槽版交付 |
| 13 | Chaitin-Briggs 图着色 | 代码质量好，支持 coalescing，课程重点 | 换线性扫描 |
| 14 | Briggs / George coalescing | 消掉 phi 复制，降寄存器压力 | 关掉，只多几条 `mv` |
| 15 | 可分配 26 色，保留 `t6` | 发射需要不冲突的 scratch | 归还 `t6`，改用 spill 槽 |
| 16 | 帧布局：outgoing 在底、52B 固定保留区 | 固定各区地址换算，spill 在 alloca 后追加 | 改成按实际 callee-saved 压缩 |
| 17 | 内部函数也守 psABI | 只维护一套 clobber / 保存恢复 | 加内部快速约定 |
| 18 | 非别名形式输出 | 与模板的 `-riscv-no-aliases` 同口径 | 别名形式（两边也认） |
| 19 | `Li` 自己拆 `lui+addi` | REIMU 不认 `li`，`ori` 不做符号扩展 | 常量池兜底 |
| 20 | 分支超范围时松弛 | B 型只有 ±4 KiB，大函数会超 | 全部发长形式 |
| 21 | 格式串按 `.byte` 发到 `.rodata` | 当前仅有只读字节全局，无需聚合布局与零段压缩 | 新增实际全局对象种类时扩展 |
| 22 | 操作数改写按角色，不按编号 | pass 只需 use/def；隐式物理寄存器不该被改写 | 加带下标的访问器 |
| 23 | CFG 边在选择建块时直接填 | 构造即满足不变式；phi 之前无人改边 | 加 `rebuild_cfg` 校验 |
| 24 | 块内指令直接存 `MOp` | 单字段 wrapper 无额外信息；暂无逐指令元数据 | 需要 span 时再加 `MInst` |
| 25 | MIR 块内联在 `MFunction`，不用模块级 arena | MIR 无跨函数引用，pass 全按函数跑 | 换成 `Vec<MBlockId>` + 模块级 arena |
