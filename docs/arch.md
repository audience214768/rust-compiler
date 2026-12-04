# 编译器架构

> 本文写**整体架构、运行流程，以及各阶段的内部架构 / 维护的数据结构 / 运行机制**；每处架构选择说明**它服务什么、被谁消费**。
> **完整推导与决策经过**按阶段归档在 [`arch-phase1.md`](arch-phase1.md)（一阶段）、[`arch-phase2.md`](arch-phase2.md)（二阶段）与 [`arch-phase3.md`](arch-phase3.md)（三阶段）——归档是 Code Review 的答题材料（[`plan.md`](plan.md) §4.2 会问"为什么不用方案 a 而用方案 b"），**实现时不必读**；三份归档按同一阶段组织，但**小节编号与本文不对应**。
> 排期与任务见 [`plan.md`](plan.md)；实现算法与产生式→函数映射见 [`spec-mapping.md`](spec-mapping.md)（规范原文搜[在线版](https://acmclasscourse-2025.github.io/rx-compiler-specification/)）。
> **技术名词不用去别处查**——§0.2 一个词一段白话解释。

---

## 0. 整体架构与运行流程

### 0.1 流水线

```
源文件（单文件 .rs，7-bit ASCII）
   │
   │  ① 前端  src/frontend/          手写 lexer + 递归下降 parser
   │     Lexer  ──►  Vec<Token>      扁平列表，无嵌套结构
   │     Parser ──►  Ast             树，arena 存储
   │
   │  ② 语义  src/sema/              符号表、类型检查、coercion、方法查找、常量求值
   │     Ast ──► Ast + Tables        不改 AST，信息挂 side table
   │
   │  ③ 中端  src/ir/                LLVM 形状的内存 IR（强制中间表示）
   │     Ast ──► Module{ Function{ BasicBlock{ Instruction }, Value* } }   typed SSA + phi
   │     ＋ 文本 .ll 打印器          必须能被 Clang/LLVM 22 接受
   │
   │  ④ 后端  src/backend/           自写：IR ──► RISC-V 汇编
   │     指令选择 + 寄存器分配 + 栈帧布局 + 汇编打印
   │
   │  ⑤ 优化  src/passes/            作用于 ③ 的内存 IR
   │     mem2reg → 内联 → 尾递归 → 常量折叠与 CFG 清理 → DCE
   ▼
GNU 风格 RISC-V 汇编（RV32IM / ILP32）
Clang 集成汇编器与钉版 REIMU 都必须接受
```

上图按阶段职责编号；实际后端路径是 **① → ② → ③ → ⑤ → ④**，中端优化在指令选择之前运行（可用 `--no-opt` 跳过）。`--emit-ll` 在 ③ 后输出，带 `--opt` 时先经过 ⑤。

四条定型的选择：

- **中端走 LLVM IR**（课程硬要求）：内存里直接建"LLVM 的形状"，再写一个 `.ll` 文本打印器。
- **后端直接消费内存里的 IR**，不落回文本重解析：`printer` 与 `backend` 是 `Module` 的两个平级消费者。
- **③ 和 ⑤ 共用同一份 IR**：优化 pass 就是遍历/改写内存 IR。
- **不建独立 HIR**：**`Ast`（形状）+ `Tables`（结论）合起来就是 rustc 里 HIR 那个角色**——sema 已经把一切语义答完、写进侧表（§1.2.3），lowering 只照抄（§2.3.2 一）。**也没有单独的 desugar 趟**：去 `Paren`、拆复合赋值、把 `while` 拆成三个块、把 `coercion` 补成 `Load`，都写在 lowering 各自的臂里（§2.3.2 五）。

**driver 怎么选起点**：判分按 `stage` 分阶段判，所以 driver 要能"只跑一半"。`--stage=` 决定停在哪个阶段并输出什么；`--entry=` 只在 `parse` 阶段用（§1.3.6）。

| `--stage=` | 走到哪一步停 | 交付物 | 测试点（`compilation_success: false` ⇒ 必须非 0 退出） |
|---|---|---|---|
| `lex` | ① 词法 | 无（成功即 0） | `lexer` 53 |
| `parse` | ① 语法（**吃 `--entry=`**） | `Ast` | `parser` 442 |
| `semantic` | ② 语义 | `Ast` + `Checked`（§2.1） | `semantic` 236 |
| `codegen` | ④ 后端 | **`.s`** → 汇编 → REIMU 跑 io | `codegen` 60（115 组 io） |
| `optimization` | ⑤ 优化后的 ④ | 同上，跑的是优化过的代码 | `optimization` 13（39 组 io） |

`.ll` 文本**不属于任何 stage**——它是 ③ 的**旁路产物**，由 `--emit-ll` 单独开关控制（§2.1 的 `ir::printer::print`、§2.3.5 的 clang 闭环）。

### 0.2 名词表

**后面每一节都要用这些词，这里一次讲完**。每个词按「是什么 → 服务什么 → 对应本文哪个对象」讲。

**指令 / 基本块 / 终结指令。** 一条**指令**是一个不可再分的动作（算一个加法、读一次内存）。**基本块**是一串"只要从第一条进来，就一定一路执行到最后一条、中间不会跳走"的指令 ⇒ 它的**最后一条必须是一条跳转**——这条跳转叫**终结指令**。⇒ 对应 `Inst`、`BasicBlock`（`insts` 是块内指令、`term` 是那条跳转）、`Terminator`；控制流图（谁跳到谁）在块这一层描述，活跃性、支配、寄存器分配这些分析都建在它上面（§2.2.2、§3.2）。

**SSA（静态单赋值，Static Single Assignment）。** 一条规矩：**每个名字只能被赋值一次**。⇒ 本文的 IR **从第一条指令起就是 SSA**（§2.1）；守卫它的是不变式 1 与 6（§2.3.4）。

**φ（phi）。** 站在控制流汇合点回答"这个值从哪条边来"的伪指令：`x3 = φ(x1 从 then 来, x2 从 else 来)`，读作"从哪条边进来就取哪一边的值"，不生成任何机器码。⇒ 对应 `InstKind::Phi`（φ 必须排在所在块 `insts` 的最前面，由 verifier 查这个前缀性质）；由 mem2reg 插入（§2.3.3），lowering 不自己造。

**alloca / load / store。** `alloca` 在栈上开一块空间、返回那块空间的**地址**（类型 `ptr`，它自己不写入任何东西），`store` 把一个**值**写进那个地址，`load` 从那个地址读出**值**。⚠ **`load` / `store` 的操作数是地址，不是值**——所以"这个变量能不能被 `load`"等价于"它有没有一个地址"。⇒ 这是 lowering 出来的**初始形态**（§2.3.2），mem2reg 的输入。`alloca` 是 LLVM 的叫法（allocation），它是**一条指令**，跟"分配堆内存"没关系。

**mem2reg。** 名字就是定义：**mem**ory **to** **reg**ister。干的活：**一个标量变量如果从没被取过地址，就删掉它的 `alloca`/`load`/`store`，改写成 SSA 名，并在需要的地方补 φ**。⇒ 主题在 §2.3.3，前置是那个叫 `is_promotable` 的谓词。

**pass。** 一趟"把整个 IR 走一遍、顺手改写它"的程序。mem2reg、DCE、内联、寄存器分配**都是 pass**。**pass 之间只通过 `Module` 交接**、不共享隐藏状态。⇒ §4.1 的 `passes/` 布局与 §4.2 的"每个 pass 要什么数据"。

**支配 / 支配树 / 支配边界。** "块 A **支配** 块 B" = **从入口走到 B 的每条路径都必经 A**（入口支配所有块）。支配关系排成树就是**支配树**（每个块挂在"离它最近的必经块"下）。块 X 落在 A 的**支配边界**里 ⟺ A 的定义在 X 的一条来路上有效、另一条上无效。⇒ mem2reg 用前两个算 φ 的插入点（§2.3.3），不变式 6 用第一个（§2.3.4）。

**死代码消除**（DCE）从终结指令和有副作用的指令追踪它们依赖的值，删除其余无用计算。**内联**把被调函数的体搬进调用点，消掉这次调用。两者都在必做优化里（§4.1）。

**GEP（getelementptr）。** LLVM 的"**算地址**"指令：给基址 + 类型 + 下标，返回"第几个字段 / 第几个元素"的**地址**（不是那个值）。⇒ 对应 `InstKind::Gep` 与 `GepStep`；字段下标取 `StructDef.fields` 的顺序、元素跨步取 `Layout.size`（§2.2.1）。它**只算地址、不访问内存**。

### 0.3 一个程序穿过流水线

```rust
fn main() {
    let x = 1 + 2;
    if x < 3 { print_i32(x); }
}
```

| 阶段 | 这份程序变成什么 |
|---|---|
| ① 词法 | 约 24 个 `Token{ kind, span }`，`fn` `main` `(` `)` `{` `let` `x` `=` `1` `+` `2` `;` `if` … 一字排开 |
| ① 语法 | 一棵树：`ItemKind::Fn` → `ExprKind::Block`（块就是表达式节点，装着语句）→ [`StmtKind::Let{ init: ExprKind::Binary(Add, …) }`, `StmtKind::Expr(ExprKind::If{ cond: ExprKind::Binary(Lt, …), then_branch })`] |
| ② 语义 | AST 不变，`Tables` 填上：`x` 解析到某个局部变量、`x < 3` 的类型是 `bool`、`print_i32` 解析到内建、各处的 coercion 记录 |
| ③ 中端 | `define i32 @main()`，一个基本块做加法，一个 `icmp slt` + `br`，两个后继块（then / join） |
| ④ 后端 | `addi`/`lw`/`sw`/`blt`/`call print_i32` 等指令，配栈帧调整 |
| ⑤ 优化 | 常量传播把 `1 + 2` 折成 `3`；mem2reg 把 `x` 的 `alloca` 消掉变成 SSA 值；DCE 删掉死代码 |

### 0.4 三条贯穿全流程的约定

**一、arena + index。** 节点按种类分 `Vec<T>` 存，各配**自己的 newtype id**（`ExprId` / `ItemId` / `TypeId` / `PathId` / `ConstValueId`），节点之间靠 id 引用，**节点定义里不出现 `Box`**。自查信号：**如果被迫加了 `Box`，说明某个位置漏了一个 id**。用 `usize` 而不是 `u32`，省掉每处访问的 `as usize`。同一套习惯在 IR 层再用一遍（§2.2.2 的六个 id），**跨 arena 传错 id 是编译错误**。

**二、Span 贯穿，不存文本。** 节点只记**字节区间**（`Span { start: u32, end: u32 }`），要文本时切 `&src[span.start..span.end]`。三条推论：

- 输入一律在 `&[u8]` 上扫描（规范保证 7-bit ASCII，`pos` 天然是字节偏移，不需要 `Vec<char>`）；
- **CRLF→LF 归一化必须在 lexer 启动之前**（driver 里）完成，否则 span 累积错位；
- **`Ast` 不带 `src`**（`parse_crate` 的返回类型没有生命周期参数），所以**谁要文本，谁把 `(&Ast, &[u8])` 一起带上**——AST 打印器、`sema::check` 都照此（§2.1）。

**同一份缓冲区在接力**，不是"lexer 和 parser 各持一份字符串"：`parse_crate` 内部 lex 完 `Lexer` 就死了，`Vec<Token>` 移交给 `Parser`，全程只有一个持有者。

**三、语义信息不进节点。** 表达式类型、名字解析结果、coercion 插入点一律进 **side table**（按 id 稠密索引、与对应 arena 同序），AST 永远是**纯源码结构**（§1.2.3）。⇒ desugar 在 AST→IR lowering 里顺手做，打印/验收看到的就是源码写的东西，不被编译器偷偷插的转换污染。

### 0.5 阶段之间的接口契约

每个阶段对外**只有一个入口函数**，只吃上一阶段的输出值，**库代码不打印、不退出**——`println!` / `eprintln!` / `process::exit` 只出现在 `main.rs`。

| 阶段 | 入口 | 输入 | 输出 | 错误类型 | 所有权 |
|---|---|---|---|---|---|
| ① 前端 | `frontend::parse_crate(&[u8]) -> Result<Ast, FrontendError>` | 归一化后的字节缓冲区 | `Ast`（值移出） | `FrontendError { kind, span }` | driver 持有缓冲区并全程存活；`Ast` 移交下游，之后只读 |
| ① 辅助 | `lexer::lex_all(&[u8]) -> Result<Vec<Token>, LexError>` | 同上 | 全量 token（含尾部 `Eof`） | `LexError { kind, span }` | 只被 `parse_crate` / 测试 / token dump 调；**driver 不碰 token 流** |

② 的入口在 §2.1 给出（`sema::check` / `ir::lower::program` / `ir::printer::print`）；④ 的入口是 `backend::generate(&Module) -> String`（§3.1）；⑤ 是 `passes::optimize(&mut Module)`。后三者只吃已通过语义检查的 IR，不再向 driver 返回 `Result`。

三条通则：

1. **错误类型一律是 `{ kind, span }`**，从词法一路照搬到语义。`span` 是字节区间，`locate()` 才把它换成行列号，只有 driver 负责渲染成人看的消息。
2. **每阶段只依赖上一阶段的输出值**，不共享可变状态。唯一的例外是前端内部的 token 切分——它被 `Parser` 的独占所有权关在自己肚子里（§1.1）。
3. **退出码只有两种**：0 = 成功；1 = 一切失败（用法 / IO / 词法 / 语法 / 语义），不细分。

**负例的判分口径**：要求"**正常拒绝，而不是崩溃或超时**"，且不要求诊断措辞、不要求 AST 序列化 ⇒ 我们"只分 0/1、措辞随便"与判分口径一致。**"宽松"是最危险的失败模式**——一个没被检查出来的错误 = 一条挂掉的测试点。另：**不要求所有权 / 借用 / 生命周期分析**，要写的只有 place 可变性。

#### 0.5.1 driver 的命令行契约

```
my-compiler <源文件> [--stage=lex|parse|semantic|codegen|optimization] [--entry=<入口>]
```

- **默认**：`--stage=optimization`（走完全程）、`--entry=crate`。
- **`--entry=` 只在 `--stage=parse` 下有意义**——其它 stage 的前置一律按 `crate` 解析整份程序。
- 五个入口见 §1.3.6；`parse_crate` 只是其中一个，**不是唯一入口**。
- **拼写是我们自己的自由**（官方运行器不传这两个开关）：必须守的官方契约只有两条——`SEMANTIC` 用**退出码 0/1** 表达接受/拒绝，`CODEGEN` 把 RV32IM 汇编**写进 `{output}`**（[`plan.md`](plan.md) §2.2）。`--stage=` / `--entry=` 与 manifest 字段同名。

#### 0.5.2 编译跑在大栈线程里

`main` 只做参数解析，真正的编译进 `std::thread::Builder::stack_size(64 MiB)`（`main.rs` 的 `compile()`）。递归下降、以及后面每一层的递归 AST 遍历（sema / lowering 同样适用）——栈深与输入嵌套深度成正比。实测量级：默认 8 MiB 栈约 3000 层、64 MiB 约 1.7 万层（完整记录见 [`arch-phase1.md`](arch-phase1.md) §0.5.2）。

⚠ **子线程 panic 一律 `exit(101)`、不翻译成 1**（翻译成 1 会让崩溃的负例假绿）；⇒ **只对自己的不变量用 `debug_assert`/`expect`，对用户输入一律返回 `SemError`**。

### 0.6 代码组织

```
src/
  frontend/   # ① 手写词法/语法 + AST
    token.rs  #   TokenKind（关键字/Ident/LifeTime/标点/Reserved）+ Span + Token
    lexer.rs  #   扫描器：空白、嵌套注释、整数字面量、lifetime token、ASCII 校验
    error.rs  #   词法/语法错误类型：Span + 行列号 + 期望/实际
    ast.rs    #   AST 节点（每个带 Span）+ arena + 访问器
    parser.rs #   递归下降 + 优先级爬升 + 上下文切分（49 个 fn parse_*）
  sema/       # ② 符号表、类型检查、常量求值（还想拆出 ty / symbols / resolve，纯搬家）
    mod.rs    #   check()：语义阶段唯一入口；Sema 驱动器 + TyArena + 作用域栈 + 类型/路径解析
    error.rs  #   SemErrorKind / SemError（与 FrontendError 同形）
    tables.rs #   侧表 Tables：与 arena 同序同长，按 id 稠密索引
  ir/         # ③ LLVM 形状的内存 IR + 文本 .ll 打印器
  passes/     # ⑤ 各优化 pass
    mod.rs    #   optimize()：按函数跑 pass
    cfg.rs    #   Cfg：后继、前驱、RPO；清理不可达块与 phi 入边
    dom.rs    #   Dominators：idom + 支配边界
    mem2reg.rs#   使用表、选槽、φ 放置、rename
  backend/    # ④ 指令选择、寄存器分配、汇编输出
  main.rs     #   driver：读文件 → 归一化 → 前端 → 语义 → IR → 后端
docs/
  spec-mapping.md   # 施工图（后缀切分算法、上下文切分、93 条产生式→函数、bp 表、UB 边界）
  plan.md           # 排期、验收判据、疑问
  arch.md           # 本文
  arch-phase1.md    # 一阶段细节归档
  arch-phase2.md    # 二阶段细节归档
  arch-phase3.md    # 三阶段细节归档
tests/
  official/   # 官方判分用例（子模块 → rx-compiler-testcases，pin c1e8196）
  custom/     # 我们自己的小语料：复现某个 bug、锁定某个边界
scripts/
  test.py             # 官方运行器（模板提供，勿改）
  stage_test.py       # 自写运行器：官方跳过 lex/parse，这两个 stage 靠它
  strip_asm_debug.py  # 模板提供，只在"拿 clang 当后端"时才用
Makefile / config.mk  # 评测入口：五条命令 BUILD / SEMANTIC / IR / CODEGEN / RUN
crates/rx/            # 参考实现（rustc 当编译器）的 no_std 运行时；判分机装不了，见 plan.md §2.2
grammar/              # 官方 G4 文法（仅作语法参照，前端不用 ANTLR）
vendor/REIMU/         # RISC-V 模拟器（子模块）
```

**两个运行器，别混**：官方 [`scripts/test.py`](../scripts/test.py)（模板提供，勿改）负责 `semantic`/`codegen`/`optimization`，但**主动跳过 `lex`/`parse`**；自写的 [`scripts/stage_test.py`](../scripts/stage_test.py) 补上这两段（外加 `semantic`，用来跑"正例永不回退"的守卫）。Make 目标：`lex-test` / `parse-test` / `sema-test` / `sema-acc`。接入过程与 `config.mk` 五条命令的契约见 [`plan.md`](plan.md) §2.2。

---

## 1. 阶段一：前端（交付 AST）

### 1.1 内部架构

**依赖方向**（箭头读作「用到」）与**数据流**（三个值的接力，不是模块互相调用）：

```
token.rs   ── TokenKind / Span / Token     纯数据，无逻辑
   ▲
lexer.rs   ── 只认词法，不懂语法
   ▲
parser.rs  ── 只认语法，不做词法判定
   ▲
ast.rs     ── 节点 + arena + 访问器         被 parser 写、被 sema 读

main ──&[u8]──► parse_crate ──► lex_all ──Vec<Token>──► Parser ──► Ast ──► sema
       (只读)     (前端唯一入口)           (值移动)        (值移动)
```

**对外接口只有两个函数**：

| 函数 | 定义在 | 谁调 |
|---|---|---|
| `parse_crate(src: &[u8]) -> Result<Ast, FrontendError>` | `parser.rs` | driver。**sema 只依赖它的返回值 `Ast`，不依赖 `Parser`** ⇒ 两边可并行开发 |
| `lex_all(src: &[u8]) -> Result<Vec<Token>, LexError>` | `lexer.rs` | `parse_crate` 内部；另给单测与 driver 的 token dump 用 |

`lex_all` 是词法阶段唯一的对外入口：`Lexer` 与它的 `next_token` 都是私有的内部件。

**调用链**：

```
main()
 └ frontend::parser::parse_crate(src: &[u8]) -> Result<Ast, FrontendError>
     ├ lexer::lex_all(src) -> Result<Vec<Token>, LexError>     ← 词法错误在这里就可能终止
     └ Parser::parse_items()                                   ← parse_item* 循环 + expect(Eof) 收尾
```

**`parse_crate` 必须吃掉 `Eof`**（`Crate -> Item*` 本身不含 EOF）——文件尾部的垃圾 token 否则会被静默忽略，而负例测试会考。

**所有权与可变性**：

| 数据 | 谁创建 | 谁拥有 | 可变性 | 活到什么时候 |
|---|---|---|---|---|
| `Vec<u8>`（归一化后） | `main` | `main` | 只读 | 进程结束 |
| `Vec<Token>` | `lex_all` | **`Parser.toks`**（值移动） | `Parser` 独占 | parse 结束，随 `Parser` 一起析构 |
| `Ast` + 各 arena | `Parser.ast` | `Parser` → 移交给 sema | parse 期写，之后只读 | 阶段二、三 |
| `LexError` / `FrontendError` | lexer / parser | 按值传递 | — | `main` 打印完 `exit(1)` |

**分层规则**（一句话；三个反例见 [`arch-phase1.md`](arch-phase1.md) §1.1.1）：

> **任何解析判定只许看 `TokenKind` 与 `Span`（是否相等、谁前谁后）；需要词素文本时用 `&src[span.start..span.end]` 现切，且只许流向报错与打印，绝不回流成判定。**
**这条只约束 parser**：它从不比较名字（`Name` 是产出的值，不是读的值）⇒ **名字比较的唯一场所是 sema**（§2.2.1 的 `Sema::text`）。

**错误流**：

| 阶段 | 错误类型 | 定义在 | 从哪冒出来 | 谁渲染 | 退出码 |
|---|---|---|---|---|---|
| 词法 | `LexError { kind: LexErrorKind, span }` | `frontend/error.rs` | `next_token` → `lex_all` | `main`：`locate()` + `Display` | 1 |
| 前端出口 | `FrontendError { kind: FrontendErrorKind, span }` | `frontend/error.rs` | `parse_crate` 里用 `?` 折进 | 同上 | 1 |
| 语义 | `SemError { kind: SemErrorKind, span }` | `sema/error.rs` | `sema::check` | 同上（走 `die()`） | 1 |

`FrontendError { kind: FrontendErrorKind, span }`，`FrontendErrorKind` 只有 `Lex` / `Syntax` 两支，`From<LexError>` 一行搬 kind 与 span。

**`SyntaxErrorKind` 八个变体**（规范没有语法错误清单，分类自定）：拆变体的标准是「**消息形状不同**」而非「语法位置不同」；定义在 `frontend/error.rs`，各变体的触发点见 [`arch-phase1.md`](arch-phase1.md) §1.3.4。

**形状是扁平的 `{kind, span}`**（不是嵌套的 `enum { Lex(LexError), Syntax(SyntaxError) }`）：driver 一处 `match` 出消息，阶段二加 `Sema` 分支不用改 driver；**`SemError` 照此定义**。**渲染入口是 `message(&self, src: &[u8]) -> String`，不是 `Display`**——「实际是 `X`」要切 `src[span]`，`Display` 拿不到源码；空 span（`Eof`）特判成「文件结束」。

**首个语法错误立即返回**（不做恢复）⇒ `Parser` 不需要 `errors` 字段，测试能直接断言错误值。渲染只在 `main.rs`：`{path}:{line}:{col}: {消息}` + `exit(1)`。

### 1.2 维护的数据结构

分三层看：**每个部件自己的状态**（§1.2.1）、**部件之间传的值**（§1.2.2）、**语义层的侧表**（§1.2.3，属阶段二，形状先定）。

#### 1.2.1 每个部件持有什么

**Lexer**（`src/frontend/lexer.rs`）全部状态就两个字段：`src: &'a [u8]`（唯一的字节来源）与 `pos: usize`（下一个待扫描字节）。注释嵌套深度、整数进制、各 `lex_*` 里的 `start` 都是**局部变量**，每个 token 的扫描自包含。

⚠ 两条下游踩得到的不变式：① `pos <= src.len()` **并不严格成立**（未终止块注释那一支会把 `pos` 推过末尾）⇒ **错误 span 必须 `min(src.len())` clamp**，否则渲染时切 `src[start..end]` 会 panic；② **`Eof` 不推进 `pos`** ⇒「什么时候停」是 `lex_all` 循环里一个显式的 `if eof`（§1.3.1）。

**Parser**（`src/frontend/parser.rs`）四个字段：`src`（只给诊断取词，判定一律不看它，§1.1 分层规则）、`toks: Vec<Token>`（全量 token + 尾部 `Eof`，**必须自有且可变**——切分要原地改写 `toks[pos]`，§1.3.3）、`pos`（游标 = 下一个待消费的 token 下标，单调不减 ⇒ 对 token 流单向扫描、永不回头）、`ast`（边解析边填的 arena，结束时一句 `Ok(self.ast)` 整体移出）。

`toks` 末尾恰好一个 `Eof` ⇒ 游标永不越界；`bump` **停在哨兵 `Eof` 上不再前进**（与 lexer「`Eof` 不推进」是同一条规则的两半）⇒ 每个循环都得自己拿 `at(Eof)` / `expect` 收口。

#### 1.2.2 词法层与语法层的值

**词法层**（无载荷）：`Token { kind: TokenKind, span }`、`Span { start: u32, end: u32 }`（字节偏移；源码远小于 4 GiB，u32 够用）。`TokenKind` 是**纯标签、不带值**：`flag` 这个名字和 `1` 这个数字**不存**，只存位置，需要文本时 `&src[span]` 现切。`Eof` 是**本实现加的哨兵**（规范的 `@root Token` 里没有），span 为空，作为「流结束」的**普通值**（而不是 `Option`）。

**语法层**（arena）：

```rust
pub struct Ast {
    pub items:  Vec<Item>,       // 池子：顶层项 + 所有 impl 的关联项（见下）
    pub root:   Vec<ItemId>,     // 顶层列表：遍历程序入口读这个，不是 items
    pub stmts:  Vec<Stmt>,
    pub exprs:  Vec<Expr>,
    pub types:  Vec<Type>,
    pub paths:  Vec<Path>,
    pub consts: Vec<ConstValue>, // 常量语法：只在 3 处出现，从不出现在表达式里
    pub entry_root: Option<EntryRoot>,  // 碎片入口的根；parse_crate 下是 None（§1.3.6）
}
```

**六个 id 各是一个独立 newtype**（`ExprId` / `StmtId` / `ItemId` / `TypeId` / `PathId` / `ConstValueId`）：形状相同、互不相通 ⇒「把 `StmtId` 传给要 `ExprId` 的地方」是**编译错误**（防手滑，不防两个 `Ast` 之间混用）。**块没有自己的 id**：块就是表达式（下一段）。

**`items` 和 `root` 是两个字段**：`impl` 的关联项也是 `Item`、和顶层项进同一个池子 ⇒「池子」和「顶层列表」不再是同一个东西（`fn a(){} impl S{fn m(){}} fn b(){}` ⇒ `items = [a, m, b]` 而 `root = [a, b]`）。**两类不进 `root`**：impl 的关联项**占** `items` 的槽位但可达性走 `Impl` 节点，`use` 声明解析完整条丢弃、**连槽位都不占**。

**下游遍历程序入口必须读 `root`，不是 `items`**——`items` 里混着 impl 的关联项。

**节点定义三条模板**（施工图是 [`spec-mapping.md`](spec-mapping.md) §2 的产生式映射）：

1. **子节点一律 `Id`**——递归全部由 id 打断，节点定义里**不出现 `Box`**。自查信号：某处被迫写 `Box` ⇒ 那里漏了一个 id。
2. **名字/字面量一律不存 `String`**，要文本时切 `src`；名字包一层 `Name`，字面量的**文本**是裸 `Span`。⚠ **但字面量的"值"就在 parser 算出来、存进节点**（`Lit::Int { digits, suffix, value }`，`ConstValueKind::Int` 同形）：它的比特只由 token 文本决定（进制前缀、数字体、跳下划线、wrapping 累加），**不需要任何上下文**——类型由 sema 定，而"值超出类型范围"规范判 UB、不报错（`literal-expr.md`、`undefined-behavior.md`）⇒ 它是**语法事实**，归 AST。`Lit::Bool(bool)` 一直如此，这条只是把 `Int` 补齐（rustc 同形：`LitKind::Int(u128, LitIntType)`，值在 parser 由 `integer_lit` 算出、后缀只记类型线索）。算值的循环住在 `lexer.rs`，与 `base_and_digits_at` / `int_literal_suffix` 相邻。
3. **`span` 不塞进每个变体**，是外层包装 struct 的一个字段。

**规范产生式与 AST 变体不是一一对应**：表达式的 37 个具名产生式压成 `ExprKind` 的 **25 个变体**（载荷形状不同的成为变体；19 个中缀运算符压成一个 `Binary { op }`；纯语法分层消失）。两处**不压缩**：括号必须留成 `Paren`；前缀 5 个运算符是 `Neg` / `Not` / `Deref` / `Ref` 四个变体——它们的语义签名三种都不一样（`-`/`!` 是值→值、`*` 的结果是 **place**、`&`/`&mut` 吃 place）。`ExprKind` 的 **48** 字节由 `ast.rs` 的尺寸断言测试守着。

**各种节点的形状**（完整定义在 [`src/frontend/ast.rs`](../src/frontend/ast.rs)，这里只记要点）：

| 节点 | 形状要点 |
|---|---|
| `Item` | `Fn { name, has_generic_params, recv: Option<Receiver>, params, ret: Option<TypeId>, body }`、`Struct { derives, name, fields }`、`Const { name, ty, const_value_id }`、`Impl { target, items: Vec<ItemId> }`；**没有 `Use`** |
| `Stmt` | `Empty` / `Let { binding, mutable, ty: Option<TypeId>, init }` / `Expr { expr, semi: bool }`——`semi` 必须如实记（§1.3.5） |
| `ExprKind::Block` | `{ stmts: Vec<StmtId> }`——**块就是表达式**，装着自己的语句；函数体、`loop` / `while` 的体、`if` 的两支都存 `ExprId` 指向它。**没有 `tail` 字段**："谁是块尾"由语义阶段从 `stmts` 现算（`Sema::check_block` 内部） |
| `Expr` | 25 个变体；`If { cond, then_branch, else_branch }` 两支都是块表达式节点——`then_branch` 由 parser 保证是 `ExprKind::Block`，`else_branch` 的块可以换成 `else if` |
| `Type` | 只有 5 支：`Paren` / `Unit` / `Path` / `Ref { mutable, inner }` / `Array { elem, len }` |
| `Path` | `segments: Vec<PathExprSegment>`；`PathIdentSegment` 三支 `Ident(Name)` / `SelfValue` / `SelfType` 必须可区分；`GenericArgs` 只留类型实参（生命周期实参已丢） |
| `ConstValue` | **另一套受限语法**（`Int` / `Bool` / `Path` / `Neg` / `Paren`），不复用 `Expr`——`const A: i32 = 1 + 2;` 必须报错，而 `ConstValue` 里 `1 + 2` **根本无法表达**：**不变式写在类型里**。`Int` 与 `Lit::Int` 同形（带算好的 `value`，模板 2） |
| `Name` | 名字的统一载体，**故意不派生 `PartialEq`/`Eq`/`Hash`** ⇒「按位置比名字」（两个 `foo` 写在不同行就判不相等）是**编译错误**，真正的比较走 sema（§2.2.1） |

**两条是 parser 保证、不是类型保证**（sema 可以依赖但要知情）：① `ConstValueKind::Neg` 的操作数不会是 `Neg`（`--1` 非法，`parse_const_value()` 挡的，有 `debug_assert`）；② **`Magnitude` 没有自己的类型**，所以「常量位置只允许 `-`」也是 parser 挡的。

**span 契约**：每个节点的 span **落在源码内**、且**子节点 span 含于父节点**；**包装节点**（`ExprKind::Block`、`StmtKind::Expr`）抄内层 span，不自己编；`span_from(mark) = [toks[mark].span.start, toks[pos-1].span.end)`（覆盖**已消费的 token**，不是 token 之间的空白；一个都没吃时 `end = start`）；**`mark()` 在吃第一个 token 之前取、`span_from(m)` 在吃完最后一个之后取**；**单 token 的节点不用 `mark`/`span_from`**，直接用 `expect`/`bump` 返回的 `Token`。`parse_item` 的 `mark()` 要提到**属性之前**（`#[derive(...)]` 是 item 的一部分）。

**没进 arena 的**：叶子（`Name`、整数字面量、运算符）与只有一个爹的固定小包（`Param`、`FieldDef`、`PathExprSegment`、`Lit`、`FieldInit`、`Receiver`）内联在爹的字段里——给全局下标没有收益；`UseTree` / `UsePath` 整棵丢弃。

**解析完就丢的两类**（规范 `grammar.md` 明许，但语法必须完整走一遍，否则负例里的畸形写法会被接受）：`use` 整条声明（`ItemKind` 没有 `Use` 变体，`parse_item()` 返回 `Ok(None)`）与**生命周期**（泛型参数、`WhereClause`、`&'a T`、`&'a self`）。判据是**「这个信息会不会影响一个必须报的错误、或必须产生的行为」**——`Param.mut` 留了（place 可变性错误**在**负例测试里）、lifetime 没留（规范说非法生命周期不出现在任何正/负/性能测试里）。

**一个例外**：`ItemKind::Fn.has_generic_params: bool`——`rej-main-cannot-have-generic-parameters.rx` 考「`main` 不许带泛型参数」，而生命周期参数被丢弃后 sema **看不见**那个 `<`。这不是「生命周期合法性」，是 **`main` 的形状**，落在必须报错的一侧 ⇒ 解析时记一个 bit，只给 entry 检查用。

**`ast.types` 里会有从根不可达的孤儿**（`WhereClauseItem -> Type ':' TypeParamBounds?` 里那个 `Type` 必须真解析，丢掉返回值后节点仍留在池子里）⇒ **AST 由「从 `ast.root` / `entry_root` 可达」定义，arena 只是池子**；建侧表时**按可达性填**，孤儿槽留空，**别写「全填满」断言**。

**第三类：属性——这一类是拒掉，不是丢弃**。规范支持的属性语法**只有一个**：`#[derive(...)]`，且只允许出现在顶层具名 struct 之前；`#![...]`、其他属性名、其他位置都是**子集外语法**，属于必须报错的负例 ⇒ `parse_item()` 在这里返回 `Err`。`Derive` 是四变体的**闭集枚举**（不是 `Name`；派生 `PartialEq`/`Eq` ⇒ 相等就是「同一个 trait」），`derive` 是**上下文关键字**（不做成 `TokenKind`）。三种「非法 derive」分两处报：名字不在闭集归 parser，重复与能力不满足归语义阶段。

#### 1.2.3 语义层的侧表（阶段二）

```rust
pub struct Checked {              // sema::check 的返回值：结论 + 类型布局，一起交给后端
    pub tables: Tables,
    pub tys: TyArena,
}

pub struct Tables {
    pub exprs: Vec<ExprInfo>,     // 与 ast.exprs 同序同长：一个表达式一行结论
    pub let_tys: Vec<Option<TyId>>, // 与 ast.stmts 同序同长：每条 `let` 转换后的类型（binding 读它，lowering 开槽用）
    pub const_values: HashMap<ItemId, (ConstVal, TyId)>, // 常量项的值与类型
    pub fn_sig: HashMap<ItemId, FnSig>, // 每个函数的签名（recv / params / ret）：定义处（发 `define`）与调用点读同一份
    pub value_to_impl: HashMap<ItemId, StructId>, // `impl` 里的每个 item → 它属于哪个 struct（方法 mangle 成 `__rx.Point.sum` 用）
}
// ⚠ struct_items（StructId ↔ ItemId 的桥）**不在 Tables 里**：它只在 check 内部由第 2a 步交给第 3 步用，出 check 时已无人读 ⇒ 住 `Sema` 私有

pub struct ExprInfo {
    pub res: Option<ValueSym>,      // 名字解析结果（解析到哪个绑定 / 函数 / 常量 / 内置）
    pub ty_id: Option<TyId>,        // 定型结论；记的是**转换后**的类型
    pub coercion: Option<Coercion>, // 这条表达式上做过的隐式转换（出口给的，或点号调用给接收者补的自动借用）；None = 没做
    pub cat: Option<Category>,      // Place(PlaceMut) | Value；None 只表示「还没写」（各臂顺手填）
    pub diverges: bool,             // 每条路径都不完成正常终止；与 ty_id 正交、只增不减（§2.3.1 发散）
}
```

⚠ **字面量的值**不进这张表：它由 parser 算好、住 AST 节点上（§2.2.1 节点定义模板 2）。判据是"**要不要看上下文**"——这张表里的五格（`res` / `ty_id` / `coercion` / `cat` / `diverges`）全是"看了上下文才知道"的结论；字面量的值自足（进制在 token 文本里、下划线跳掉、wrapping 累加），**类型才需要上下文**（后缀 → 期望类型 → `i32` 兜底，`literal-expr.md` § Integer typing and range）⇒ 值与类型分开走。

**`ty_id` 与 `coercion` 是同一件事的两面**：`ty_id` 是转换**后**的类型（下游 codegen 按它选 load / 位宽），来源类型与"做了什么调整"由 `coercion` 说（六种：`Identity` / `MutToShared` / `RefToInner` / `Never` / `AutoRef` / `AutoRefMut`，后两种来自方法查找，见本节末尾）。两者在 `check_expr` 的出口一次写下；LUB 挑出公共类型后由消费它的臂回填，**回填的落点是产出那个值的表达式节点自己**（`if` 的两支就是分支表达式本身、数组的元素、`break` 的值），点号调用给接收者补的自动借用写在被调的那个接收者表达式上。**落表口径只有一条：类型真的变了才写**（`Identity` 只是 `coerce` 的返回值，从不进表），于是 `coercion.is_some()` ⟺ 这个表达式的值需要动一下。

**`cat` 是二选一，但 `Place` 那一支带一个三态**：`Category::Place(PlaceMut) | Category::Value`。判据是"写路径上跨过共享引用没有"——跨过一层 `&` 之后，再多的 `*` 也拿不回可写（`operator-expr.md`）：

| 状态 | 例子 | 能赋值 | 后面接 `*` 还能拿回可写吗 |
|---|---|---|---|
| `Mutable` | `let mut x` / `mut self` / 物化出来的临时值 | ✔ | —— |
| `Immutable` | `let p = &mut x` 的 `p`、`&mut self` 的 `self`、没写 `mut` 的形参 | ✘ | **能**（`*p = 3` 合法） |
| `Shared` | `let q = &p;` 之后的 **`*q`**（`q: &&mut i32`） | ✘ | **不能**（`**q = 2` 报错） |

⚠ **`Shared` 不会落在任何绑定上**：`let q = &p;` 里 `q` 自己是 `Immutable`（`&` 还没跨过去），跨过 `q` 里那个 `&` 得到的 `*q` 才是 `Shared`。`Shared` 只由下面"推一层"这个动作产生。

**推一层只有两条规则**，`Deref` / `Field` / `Index` 的 `cat`、方法接收者候选链上的可变性判定全由它们推出：

```
基座：  Value 当基座 ⇒ Mutable（物化成可变临时值，规范 expressions.md §Temporary places）
        Place(m) 当基座 ⇒ m

推进一层内置解引用（Ref 或 Boxed，其余类型不推进）：
        &mut T  ⇒  原来是 Shared 就还是 Shared，否则 Mutable
        &T      ⇒  Shared
        Box<T>  ⇒  不变
```

⇒ `let p = &mut x`（`p` 是 `Immutable`）接一个 `*`：走 `&mut` 层、基座不是 `Shared` ⇒ `Mutable`，`*p = 3` 合法。`let q = &p`（`q` 是 `Immutable`）接一个 `*`：走 `&` 层 ⇒ `Shared`；再接一个 `*`：基座已是 `Shared` ⇒ 还是 `Shared`，`**q = 2` 报错。**`Box<T> ⇒ 不变` 这一格与 Rust 不同**：规范 `heap.md` 里"不可变的拥有者"挡住的只是**替换内容**，里面存的 `&mut U` 照样给得出可变访问——所以 `Box` 自己不降级，降级只由它里面那个 `&` 带来。于是 `let b = Box::<i32>::new(1); *b = 2;` 是**编译错误**（不可变的 `b` ⇒ `*b` 也 `Immutable`），而 `let b = Box::<&mut i32>::new(&mut x); **b = 2;` 合法（`*b` 走 `Box` 不变、`**b` 走 `&mut` ⇒ `Mutable`）。

**`Vec` 下标是这条规则之外的一步**：数组下标与 `Box` 解引用一样**不插借用**，`Vec` 下标则**隐含借用向量本身**（`heap.md` §Indexing and mutable access）——那一刻向量不是 `Mutable` 的话，元素状态直接降成 `Shared`，元素里存再多 `&mut` 也拿不回可变访问（`fn f(values: Vec<&mut i32>) { *values[0] = 2; }` 因为少了 `mut` 而报错）。这正是"不可变向量不因元素是 `&mut` 就变可变"，与上面 `Box` 那格是同一个意思在两种容器上的两种落法：**`Box` 不插借用，`Vec` 插**。**降成 `Shared` 的元素交出去时还要再拦一次**（可变再借用）：`heap.md` 同一段把四类操作并列——赋值、复合赋值、**可变借用或再借用**、`&mut self` 接收者——都要求"向量在下标那一步可变"；前三类各自有落点，第四类**没有节点可挂**（`let r: &mut i32 = values[0];` 里既没有 `&mut` 表达式、也没有赋值，元素 place 是直接交给 `let` 初值的），所以落成 `check_expr` 出口的一道兜底：place 态是 `Shared`、表达式类型是 `&mut _`、且 `expected` 也是 `&mut _` ⇒ `NotMutablePlace`。`&mut T → &T` 那一档只要求共享访问，所以目标类型是 `&_` 时放行（`let r: &i32 = values[0];` 合法）。

**方法查找的候选链是"类型"的序列**（算法见 [`spec-mapping.md`](spec-mapping.md) §7.6）：从接收者类型起沿内置解引用逐层走，每层按 `T`、`&T`、`&mut T` 三三一组；**一个方法命中候选 `C` ⟺ 它的 self 类型正好是 `C`**（查 `assoc` 与内建表用的"宿主"是候选 `C` 自己再剥一层引用——候选只有 `T` / `&T` / `&mut T` 三种形状，所以宿主恰在一步之外；再往下剥就错了，`&&U` 这一位问的是 `&U` 自己身上的 `clone`）。于是"引用层的次序"是：base 是 `&U` 时，候选 `&U`（= `U` 的 `&self` 方法，`U` 的 `clone` 就在其中）**排在** `&&U`（= 引用自身的 clone，`&T` 永远 `Clone`、克隆的是引用不是目标）**前面**——`view: &Box<i32>` 的 `view.clone()` 因此拿到 `Box<i32>`（`Box::clone` 的 self 类型正好是 `&Box<i32>`），而 `r: &Opaque` 目标不 `Clone`，才回落成复制引用、拿到 `&Opaque`。⚠ **struct 自己 derive 出的 `clone` 也不在 `assoc` 里**，所以 struct 这一层查完 `assoc` 未命中，还要再看一次内建表（`root.clone()` 落在这一格）。**命中即把命中的那个 `ValueSym` 写进点号调用表达式的 `res`**（lowering 靠它知道调的是谁），形态上只有两种：候选位就是接收者自己的类型 ⇒ 原样传给方法；候选位是接收者外面那一层引用 ⇒ 给**接收者**记一次自动借用（`Coercion::AutoRef` / `AutoRefMut`，lowering 据此取地址）。`&mut` 候选另有一道可变性要求：候选是外层自动借的那一层 ⇒ 借的是接收者这个 place，它必须是 `Mutable`（`Immutable` / `Shared` 都拒）；候选就是接收者自己的类型、而那个类型是 `&mut _` ⇒ 是透过它再借一次，判据交给"推一层"那条规则（`step` ⇒ 共享引用来的路径不行，而不可变 place 里存的 `&mut` 可以）。

**粒度是一行结论**：名字解析、类型、转换、place 判定**都在同一行**，按表达式 id 读一次就拿到全部（`resolutions` / `expr_cat` / `coercions` 这类分表不再单列）。`ValueSym` 是名字解析的四种归宿：局部绑定（`Local`）、函数（`Fn`）、常量项（`Const`）、编译器内置（`Builtin`——`println_i32` 这类没有源码 `ItemId` 的函数，以及 `Box` / `Vec` 的关联函数）。**结构体成员也是这四种之一**：`assoc[sid]` 里装的就是 `ValueSym`，但**只装源码 `impl` 项**（方法落 `Fn`、关联常量落 `Const`）；`Box` / `Vec` 的内建成员与 derive 出来的 `clone` **不进 `assoc`**，走方法查找候选链上并列的那张内建表。

**`fn_sig`（`ItemId → FnSig { recv, params, ret }`，每个槽位是 `ParamSig { ty, binding_mut }`）住在 `Tables` 里**——`Tables` 是"检查完的结论"的容器，与它同批住进去的还有 `value_to_impl`（方法项 → 所属 struct）：`Checked` 只有 `tables` 与 `tys` 两个口子，结论一律走 `Tables` 交出去，不再往 `Checked` 上加字段。**准入判据是"出 check 之后还有没有读者"**：`struct_items`（`StructId` ↔ `ItemId` 的桥）只在第 2a 步与第 3 步之间交接一次，出 `check` 已无人读 ⇒ 它留在 `Sema` 私有，不进 `Tables`（[`arch-phase2.md`](arch-phase2.md) #62）。sema 自己读它是为了**拒或收**（调用检查、`self`、参数类型、参数与接收者的绑定可变性）——**调用点并不需要它**（靠 `ExprInfo.res` 知道"调的是谁"、靠每行 `ty_id` 知道类型）；lowering 读它是为了**发 `define`**：`define internal i32 @__rx.Point.sum(ptr %0)` 要知道形参类型、有没有接收者，这些只有这张表答得出。它在**走函数体之前**由一趟专门的预扫填满（`check_fn_sigs`）——签名里的 `Self` 在这一趟就换成所属 struct 的实际类型，此后调用点与**声明处**读的是同一份结论，前向引用（`main` 调后面才声明的函数）也不再需要"先解析再回来"。

**块类型用 `check_block` 的返回值向上传**，不另建表（`Tables.exprs` 的每一行已经覆盖到块）。块表达式节点自己那行由它走的门决定：**走 `check_expr` 的**（被当值用的块、`if` 的两支）在节点上留下 `ty_id` 与 `cat`；**直接调 `check_block` 的**（函数体、`loop` / `while` 的体——它们的错误种类要求走这一支）行留空，今天没有读取方。

**AST 建完就定长**（parser 一返回就不再增删节点）⇒ 侧表与对应 arena 同序同长，按 id 稠密索引（给 `Vec` 实现 `Index<ExprId>` 后读起来像数组）。⚠ **侧表必须按 id 写下标，不能 push**：parser 建节点是**后序**（子节点先于父节点进 arena），sema 走 AST 是**前序**——push 会让表**静默错位**（不 panic，只是错）。`Tables::sized_like(ast)` 先按各 arena 的长度分配好，遍历时按下标写。

### 1.3 运行机制

#### 1.3.1 Lexer

对外只有 `lex_all(src) -> Result<Vec<Token>, LexError>`：循环调私有的 `next_token` 直到收到 `Eof`——**终止靠循环里一个显式的 `if eof`**（`Eof` 不推进 `pos`，再调还是 `Eof`）。每轮三步：**跳 trivia → 看首字节分派 → 最长匹配**；跨轮状态只有 `pos`。

**一次性返回 `Vec<Token>`**（不是流式喂给 parser）：切分要能回头改写已产出的 token（§1.3.3）；词法错误也在 parser 启动前一次报完。

两条与上下游咬合的约定：**非 `Eof` 的 token 必须推进**（`span.end > span.start`）——失效模式是**挂死**而不是报错，`lex_all` 的收集循环与 parser 的 `bump` 都靠它才不空转；**输入是已归一化的字节缓冲区**（CRLF→LF 的单遍归一在 lexer 启动**之前**由 driver 做完；归一后只需认 3 个单字节空白，**裸 CR / VT / FF 不是空白，是非法字符**）。规则细节（空白、嵌套注释、字面量后缀、标点、关键字）见规范与 `lexer.rs`，本文不重复。

#### 1.3.2 Parser 总览

**核心是一个游标**（`pos` 指向 `Vec<Token>`）+ **49 个互相递归的 `parse_*` 函数**（46 个不同名字）：从左到右单向走、不回头——这就是「递归下降」；每个语法产生式对应一个函数，清单见 [`spec-mapping.md`](spec-mapping.md) §2。

```
parse_function                 解析 fn main() { ... }
 └ parse_block                 解析 { ... }
    └ parse_stmt              解析一条语句
       └ parse_if              发现是 if，解析整个 if 表达式
          ├ 条件                 parse_expr_bp(0, CONDITION)，无独立函数（§1.3.5）
          ├ parse_block        解析 { ... }     ← 又回到 parse_block
          └ parse_block                          ← 语法的嵌套 = 调用栈的嵌套
```

纯递归下降只处理「一个产生式读一个 token」的部分。Rx 的语法里有四处会把朴素写法撑破：

| 现象 | 机制 |
|---|---|
| 列表长度不定（参数、语句） | 不需要额外机制，在 `parse_*` 里直接写 `while` 循环 |
| 运算符优先级（15 级） | **优先级爬升**（§1.3.4） |
| 词法上的合并标点（`>>` 要当两个 `>`） | **上下文标点切分**（§1.3.3） |
| 表达式出现的位置（语句 / 值 / 条件 / struct 字面量） | **三条边界规则**（§1.3.5） |

#### 1.3.3 上下文标点切分

`>>` 是**一个** token，`Vec<Vec<i32>>` 里却要当成两个 `>` 一个一个吃。做法：token 已经全在 `Vec` 里，**直接改写那一格、游标不动**——`toks[8] = { Shr, 18..20 }` 消耗掉第一个 `>` 后就地变成 `{ Gt, 19..20 }`，下次读 token 时自然看到 `Gt`。⇒ **切分把合并标点还原成了普通 token，`=` 这类位置不需要任何特殊处理**（`>>=` 会连切两次，随后 `expect(Eq)` 直接吃掉）。

分界是「**类型上下文 + 表达式前缀位置** vs **表达式中缀位置**」：类型里（`Vec<Vec<i32>>` 的闭合、`&&i32`、`as` 之后的 `<`）和表达式**前缀**位置的 `&&x`（借用）都切；中缀位置的 `1 >> 2`、`a && b` 一律照普通 token 吃。正/负清单与 `Shl` 那处规范自相矛盾见 [`spec-mapping.md`](spec-mapping.md) §1.2 与 [`plan.md`](plan.md) §3.2 Q10。

#### 1.3.4 优先级爬升

**优先级爬升**把 15 个优先级压成**一个**函数：每个中缀运算符有一个**绑定力**（binding power），`parse_expr_bp(min_bp)` 读作「解析一个表达式，只吃掉绑定力 ≥ `min_bp` 的运算符」。本实现 `bp = (15 − 组号) × 2`（`*` `/` `%` 是 20，`+` `-` 是 18，赋值是 2）；左结合者右边用 `bp + 1`，右结合者（赋值）右边用同一个 `bp`。15 组表见 [`spec-mapping.md`](spec-mapping.md) §3（直接照抄规范，不用重新推导）。

⚠ **不可链式比较**（`a < b < c` 必须报错）靠**爬升循环里的循环局部标志**实现，不是靠检查已建好的 AST 节点；这个标志**必须是循环局部**（做成字段会误拒合法程序——括号里递归进一个**全新的** `expr_bp`，标志随栈帧丢掉，`(a<b)<c` 该放行）。

#### 1.3.5 三条边界规则

同一个表达式出现在不同位置时，「到哪里为止」的规则不同。三条边界各解决一个歧义：

| 规则 | 问题 | 解法 |
|---|---|---|
| **语句边界** | `if c {} -1;` 该读成 `(if c {}) - 1`，还是「语句 `if c {}`，然后 `-1`」？ | 同一段表达式代码**两个入口**：值位置无脑爬升；语句位置是「原子 + 后缀，**后缀跑完后若仍是块形式才不爬升**」。判据是**后缀之后**的 lhs（`{p}.x = 10;` 靠这条才活得下来） |
| **块尾** | 块最后一个不带 `;` 的表达式是块的值——它算「语句」还是「值」？ | `parse_stmts` 只有一条规则：**停在 `}` 或 `Eof`**；`;` 的强制性由 `parse_expr_stmt` 事后判（三档见下）。**谁是块尾留给语义阶段派生** |
| **条件边界** | `if flag { }` 的 `{` 是体块，还是结构体字面量 `flag {}`？ | 上下文限制 `forbid_structs` / `prefer_stmt`：`if` / `while` 的条件置它，其余位置不置。**按值传参，不做存/恢复** |

只有**语句边界**改变了代码结构（同一条产生式两个入口），另两条都是在已有代码上加一个开关：上下文限制**按值传参**给 `parse_expr_bp(min_bp, r)`，于是「进一个普通表达式上下文」=「传 `VALUE` 常量」（`(` `[`、实参、数组元素、字段值、块体、`break`/`return` 的操作数全是这一条）；**`break` 是唯一与条件边界共用开关的**（`if break {}` 里 `{}` 留给 `if` 当体块，而 `loop { break { 9 }; }` 里 `{9}` 是 `break` 的值）；**运算符内部走 `r.sub()`**（语句性重置、条件限制继承），所以 `v = {1}&2;` 与 `&S {` 各自成立。

**块尾是规范自相矛盾处**（两方原文见 [`plan.md`](plan.md) §3.2 Q11）：产生式说块尾只许 `ExpressionWithoutBlock`，同文件的例子却拿 `{ base + 1 }` 当块尾并 yield `i32`。**parser 对此完全中立**——`Block` 只存 `stmts`（没有 `tail` 字段），「谁是块尾」是**语义阶段的派生访问器**；`StmtKind::Expr` 的 `semi` 是唯一能区分「块尾」与「语句」的信息。**写语义阶段的 `block_ty` / 返回值检查时，这一条是入口**。

**`;` 的强制性只有三档**，判据都是「**后缀跑完之后** lhs 还是不是块形式」：① `let` 强制（`expect(Semi)`；`StmtKind::Let` 没有 `semi` 字段就是这条的编码）；② 表达式、**非**块形式、没吃到 `;` ⇒ 只能是块尾，后面必须紧跟 `}`（`{ a }` 合法、`{ 1 2 }` 非法）；③ 表达式、**仍**块形式、没吃到 `;` ⇒ `;` 可选且后面还能再跟语句（`if true {} else {} -1;` 是两条语句）。

#### 1.3.6 五个解析入口

`parser` stage 的 442 条测试点里**只有 119 条是整份 crate**，其余 323 条是**语法碎片**（`&&&&1`、`S<'static>`、`let x: i32 = 92;` 这种）。manifest 用 `metadata.entry` 说明每份碎片该从哪个入口解析：

| `metadata.entry` | 条数 | 入口函数 | 入口语义 |
|---|---|---|---|
| `crate` | 119（47 正 / **72 负**） | `parse_crate()` | `item*` + 强制 `Eof` |
| `expression` | 181（176 正 / **5 负**） | `parse_expression()` | 一个表达式 + 强制 `Eof` |
| `typeRef` | 101（全正） | `parse_type()` | 一个类型 + 强制 `Eof` |
| `item` | 28（全正） | `parse_item()` | 一条 item + 强制 `Eof` |
| `letStatement` | 13（全正） | `parse_let()` | 一条 let 语句 + 强制 `Eof` |

**四件事**：① 前端对外有**五个入口函数**（加四个 wrapper）；② **入口必须由 driver 显式传入**，不能「挨个入口试一遍，有一个成功就算过」——`entry: crate` 的负例 `foo\n`，若挨个试，`expression` 入口会把 `foo` 当路径表达式正常解析 ⇒ **负例被判成通过**；入口是**语义的一部分**，试不出来；③ 五个入口**共用同一条「吃满输入」规则**（解析完必须停在 `Eof`，尾部有剩余 token 即语法错误）；④ 统一返回 `Result<Ast, FrontendError>`，碎片入口解析出的那个节点记在 `Ast::entry_root`（`Expr` / `Type` / `Item(Option<ItemId>)` / `Let(StmtId)`——四个碎片入口的产物光看 arena 认不出哪一个是根；`parse_crate` 下是 `None`，顶层项在 `root` 里）。

**入口从哪来**：`metadata.entry` 是全语料唯一记着解析入口的地方（官方 `manifest.schema.json` 说 metadata「Not used for grading」，但 parser stage 的入口提示只在这里）⇒ 我们的 runner 照读（[`scripts/stage_test.py`](../scripts/stage_test.py)），读到不认识的 `entry` 值**直接报错退出**，不要默认成 `crate`。

#### 1.3.7 列表的终止条件 = 宿主那个终结符（FOLLOW）

`WhereClause` 和 `FunctionParameters` 是同一类麻烦的产生式：**列表整体可选 + 元素可选 + 尾逗号可选，而且列表自己没有终结符**（参数表里没有括号——那个 `)` 是 `Function` 产生式的 token；where 子句同理，`{` 是 struct/impl/fn 的）⇒ **读完最后一个元素后，没有任何属于本列表的 token 能告诉你「到此为止」**。

**判据取宿主那个终结符**：`while !self.at(LBrace) { … }`（where）、`while !self.at(RParen) { … }`（参数表），元素后 `eat(Comma)` 失败即 `break`。两条**写出来的前提**：① **终结符就在眼前**（当前直接看得到，不需要前瞻、也不需要栈去问「我在谁肚子里」）；② **终结符 ∉ FIRST(元素)**（否则「列表结束」与「新元素开始」撞车）。**空转安全性**：元素解析 **fail-hard**（成功必消费 ≥1 token，失败必 `Err`）⇒ 构造上不可能空转，不需要 `!at(Eof)` 守卫。

**附带的通用规则：同一个判据集合不许有第二份。** 判定所依据的那个集合在代码里**只能住在一处**——若它同时被写进「判定函数」和「消费函数 / 循环条件」，将来规范加一支而只改一处 ⇒ **合法程序被静默判错**。凡「列表可选 + 尾逗号可选」的位置都适用。

---

## 2. 阶段二：中端（交付 IR）

### 2.1 内部架构

**数据流**（四个值的接力；`passes/` 与 `backend/` 直接吃 `Module`，不经过 `.ll`）：

```
main ──&[u8]──► parse_crate ──► Ast ──► sema::check ──► Checked ──► lower ──► Module ─┬─► printer ──► .ll
                （阶段一）      只读 │    （只读 AST）   tables+tys   （不可失败）      ├─► passes/   （阶段四）
                                     └ 本阶段不再碰的前端产物                            └─► backend/  （阶段三）
```

**对外接口只有三个函数**：

| 函数 | 定义在 | 谁调 |
|---|---|---|
| `sema::check(ast: &Ast, src: &[u8]) -> Result<Checked, SemError>` | `sema/mod.rs` | driver。**必须同时收 `src`**：诊断要渲染「实际是 `box`」那半句，而 `TokenKind` 无载荷（§0.4） |
| `ir::lower::program(ast: &Ast, src: &[u8], ck: Checked) -> Module` | `ir/lower.rs` | driver。**`Checked` 按值收**：`tys` 移进 `Module`、`tables` 就此析构；`src` 与 `ast` 一样只借——铸名要切名字文本 |
| `ir::printer::print(m: &Module) -> String` | `ir/printer.rs` | driver 的 `--emit-ll`（挂在 `--stage=` 之外） |

```rust
pub struct Checked { pub tables: Tables, pub tys: TyArena }   // ★ 两个都是 sema 造的，一起交出去
```

**`Checked` 这一层服务什么**：`TyArena` 长在 `Sema` 身上，sema 一结束就随它析构，而 lowering 与后端都要按 `TyId` 查布局（`Layout { size, align }`）⇒ `check()` 必须把 `tables` 与 `tys` **一起**交出来。

**所有权与可变性**：

| 数据 | 谁创建 | 谁拥有 | 可变性 | 活到什么时候 |
|---|---|---|---|---|
| `Ast` + 各 arena | `Parser.ast` | `main` | parse 期写，之后**只读** | 走完 sema 与 lowering |
| `Tables`（结论表） | `sema::check` | `main` | 造完只读 | **lowering 结束即析构** |
| `TyArena` | `sema::check` | `main` → **移进 `Module`** | 造完只读 | 阶段三、四 |
| `Module` | `ir::lower::program` | `main` → printer / passes / backend | passes 期可变 | 到编译结束 |
| `SemError` | `sema::check` | 按值传递 | — | `main` 打印完 `exit(1)` |

**承上启下**：上游是 `Checked`，下游是 `Module`。三张清单。

**① lowering 从 `Checked` 里读什么**（每格只读，不重算）：

| 读什么 | 在哪个节点读 | 决定什么 |
|---|---|---|
| `tables.exprs[e].ty_id` | 每个表达式 | 指令 opcode（`sdiv`/`udiv`、`ashr`/`lshr`）、比较谓词、load/store 宽度、`alloca` 的类型 |
| `tables.exprs[e].cat` | 每个表达式 | 要地址时走 `lower_place`、要值时走 `lower_value`（§2.3.2 一的契约表） |
| `tables.exprs[e].diverges` | 每个表达式 | 值位置读作"没有值"，沿 `Option` 往上跳（§2.3.2 三·第 3 条）；place 位置先发子表达式副作用、再给占位地址（§2.3.2 五） |
| `tables.exprs[e].coercion` | 每个表达式 | 取值处那次转换要不要补动作——`MutToShared` / `Never` / `AutoRef` / `AutoRefMut` **零指令**（运行期全是同一个 `ptr`，后两个只是"取地址"）；**`RefToInner` 沿类型链补若干条 `Load`**（§2.3.2 五"解引用链"）。⚠ **`as` 不在这里**：`Cast` 那一臂现看操作数类型——`bool` ⇒ 一条 `Zext`，四种 32 位整数互转零指令 |
| `tables.exprs[e].res` | 只有 `Path` 那一支会写（`Paren` 照抄） | `Local` → `vars` 表的键；`Fn`/`Builtin` → callee；`Const` → 内联成常量 |
| `tables.let_tys[stmt]` | `Let` 语句 | entry 块里那条 `alloca` 的类型 |
| `tables.const_values[item]` | 常量路径 | 内联成 `Const` |
| `tys.layout_of(t)` | 每条 `alloca` / `GEP` / `Memcpy` | 字节数与对齐 |
| `tys.kind(t)` | 凡按类型分支处 | 是不是 `Struct` / `Array` / `Boxed` |
| `tys.struct_def(sid)` | 字段访问、struct 字面量 | `gep …, i32 0, i32 k` 的 `k`、字段序 |
| `Builtin::sig(&mut tys)` | 每个内建调用 | 实参类型与返回类型（与用户函数共用 `FnSig` 这个形状） |

**② `Module` 交给下游什么**：

| 消费者 | 读它的什么 |
|---|---|
| `printer` | 全部：`funcs` / `globals` / `consts` / `struct_tys` / `tys`（类型按 §2.2.1 的**两张**拼写表翻译：值 / 常量 / 全局 / 签名查 `IrTy` 那张，聚合的展开查 `TyKind` 那张） |
| `passes/`（阶段四） | `Function.insts` / `blocks` / `use_def`——按 `InstId`、`ValueId` 索引的扁平 arena |
| `backend/`（阶段三） | `Function.ret` / `sret` / `params`、`BasicBlock.insts`、`Terminator`、`InstKind`、`tys.layout_of` |

**③ 类型怎么过边界**：IR 有自己的机器类型空间 `IrTy`（§2.2.1 末尾）——值 / 常量 / 全局 / 函数签名填的都是它，`Checked` 交出来的 `TyArena` 从 lowering 起**只读**，不再有"lowering 往里加槽类型"这回事。`TyId` 只留在**要布局 / 要形状**的载荷上：`Alloca(TyId)`、`Gep.pointee`、`GepStep.ty`、`Function.sret`（[`arch-phase2.md`](arch-phase2.md) #63）。**两样 `TyKind` 里写不出的东西由此各有了位置**：格式串的字节串是 `IrTy::Bytes(n)`、ABI 符号签名里的裸 `ptr` 是 `IrTy::Ptr(unit)` 占位——都不进 `TyKind`。

**已落的口子**（都落在 `TyArena` 上，除最后一条）：`StructDef.name`（2a 造壳时填）、`struct_def(StructId) -> &StructDef`、`kind_of(TyId) -> TyKind`（`TyKind: Copy` ⇒ 按值给、不借住 arena）、`is_scalar(TyId)`、`size_of` / `align_of`（后两个**免 `Result`**：`check_layouts` 收尾把每个 `TyId` 的布局算完并缓存了）、`program(ast, src, ck)`。判据都是"**手边只剩一个 id**"——`StructId` 要名字、`Span` 要文本、`TyId` 要形状与字节数。

**`TyArena` 的字段一个都不开 `pub`，只开方法**：五张表之间的同步（`kinds` ↕ `layouts` 同长、`structs` ↕ `struct_ty` ↕ `visiting` 同长、`interner` 是 `kinds` 的反向索引）由 `intern` / `new_struct` / `finish_struct` 三个动作守着——**读写这些表的能力就是造类型的能力**，而造类型的唯一对外入口是 `pub fn intern(&mut self, kind) -> TyId`（它顺便保证去重 ⇒「两个 `TyId` 相等 ⟺ 类型相同」这条全流水线依赖的性质）。**`intern` 如今只有 sema 自己用**：lowering 要造的槽地址是 `IrTy::Ptr(T)`、ABI 占位是 `IrTy::Ptr(unit)`，都不再往 `TyArena` 里加东西（§2.1③、[`arch-phase2.md`](arch-phase2.md) #63）。

拼写表落在 `ir/printer.rs` 的 `ty_str`（`TyKind`）与 `ir_ty_str`（`IrTy`）两个函数（§2.2.4）；`layout_of` 返 `Result`，`size_of` / `align_of` 是免 `Result` 的包装。

**分层规则**：

> **`ir/` 不认识 AST，`sema/` 不认识 IR；lowering 读 `Ast` 只许取"结构"，一切"语义判定"只许读 `Tables`。**

❌ 不许自己判断"这个表达式是不是 place"（`tables.exprs[e].cat` 已经有了）；❌ 不许重新做类型推断（`tables.exprs[e].ty_id` 已经有了）；✅ 该看 `Ast` 的是"这个 `if` 有没有 `else`""这个节点的 span 在哪"，即**形状**。

**错误流**：`SemError { kind: SemErrorKind, span }` 从 `sema::check` 冒出（**唯一的出口**），driver 一个字不用改。**`lower` 的签名不含 `Result`**——一切可拒绝的东西 sema 都拒过了，失败只可能是我们自己的 bug；`expect()`/`unwrap()` 只许用于**真正的不变量**，一条正例上 panic 就是 `exit(101)`。

**本阶段的形态**：IR 的形状就是 LLVM 的（`Module` / `Function` / `BasicBlock` / `Instruction` / `Value` + φ）；**从第一条指令起就是 SSA**（`alloca`/`load` 的结果本身就是 SSA 值——变量的**内容**不是 SSA 名，**变量所在的地址**才是，mem2reg 只是删指令、改操作数的普通 pass，不改任何类型）；**先降 alloca、再 mem2reg**，φ 全部由 mem2reg 造（§2.3.3）；**lowering 的每个阶段产物都是合法的 `.ll`**（mem2reg 内部的空 φ 不打印，rename 结束才完整）。

### 2.2 维护的数据结构

分两块看：**sema 的驱动器与它造的产物**（§2.2.1）、**IR 自己的数据**（§2.2.2）。两块都照 §1.2.2 的习惯：**arena + 类型化 id 新类型**，节点定义里**不出现 `Box`**，`Span` 挂在节点上。

#### 2.2.1 sema：驱动器、类型与侧表

**遍历 AST 的那个东西是 `Sema`**——`check()` 的全部状态都在它身上，`check` 自己只做"建它 → 走一遍 → 交出产物"三件事（走法见 §2.3.1）：

```rust
struct Sema<'a> {
    ast:       &'a Ast,       // 只读：按 ExprId / ItemId 取回节点
    src:       &'a [u8],      // 与 ast 并列的只读输入；全 sema 只有 Sema::text 一处能把它切成文本
    tys:       TyArena,       // 边解析边 intern
    tables:    Tables,        // 按下标填；结束时交出去
    scopes:    Vec<Scope<'a>>,// 作用域栈：进块压、出块弹，**栈顶就是当前作用域**（`ScopeId(0)` 是 crate 根，代码里叫 `ROOT`）
    loops:     Vec<LoopInfo>, // 循环栈（Loop / While）：`break` / `continue` 只在它非空时合法；每层记 kind、期望类型、已见的 break 值类型
    cur_ret:   Option<TyId>,  // 当前函数的声明返回类型：函数尾与 `return` 的期望类型就是它
    cur_self:  Option<StructId>, // `Self` 指谁：正在声明字段的那个 struct，或正在走的 impl 的目标
    const_color: HashMap<ItemId, Color>, // 2c 的环检测：只装**进过**的常量项，不在表里 = 没进过（求出来的值在 `tables.const_values`）
    assoc:     HashMap<StructId, HashMap<&'a str, ValueSym>>,  // 每个 struct 的关联项命名空间
}
```

**新加一张表的准入条件：留桥、留索引，不留"筛选副本"、不留"纯缓存标量"。** **桥** = 连接两个**互不认识的 id 空间**、且映射**重算不出来**的表（`tables.struct_items`：`StructId` ↔ `ItemId`；好处是稠密有序、可断言）；**索引** = 把现存的东西**按另一把键**重排（`assoc`、`struct_ty`；判据是"换了一把键"，**不是**"键空间无界"）；**筛选副本** = 把现存列表按 `kind` 筛一遍得到的清单，**不收**（顶层 `impl` / `const` 本来就在 `ast.root` 里，三条子趟都直接扫它）；**纯缓存标量** = 能一个表达式推出来的标量，**不收、改成方法**（`cur_scope()` 恒等于 `ScopeId(scopes.len() - 1)`）。逐个字段的审计见 [`arch-phase2.md`](arch-phase2.md) §2.2.1。

**常量求值的两张平行表**，**都按 `ast::ItemId` 作键、都只装常量项**：`tables.const_values` 装求出来的 `(值, 类型)`（**不在表里** = 还没求过；它在 `Tables` 里，因为 lowering 内联常量路径时要读），`const_color` 装同一个项的环检测色（**不在表里** = 没进过；纯过程状态，走完就没用了，留在 `Sema`）。**值带着类型一起存**——`const N: i32 = 2;` 与 `const N: usize = 2;` 的值都是 `Int(2)`，差别只在那个 `TyId`，而"数组长度必须是 `usize`"这条负例正是靠比对它才拒得掉。`ConstVal` 只有两支：`Int(i64)`（★ 载荷是 i64 不是 i32：`const N: u32 = 4000000000;` 合法，i32 装不下）与 `Bool(bool)`（★ 必须与 `Int` 分家：`const N: i32 = true;` 与 `const N: bool = true;` 只差这一支）。**`Color { White, Gray, Black }` 是环检测的三态**（没进过 / 正在这条递归链上 / 算完了），两处环检测共用这三个名字（常量环 2c、布局环），但**各自一张表、各自一把键**——`const_color` 那边第三个状态由"不在表里"承担。

**名字分三类，分别住在这里**（`names.md` 定义的**命名空间**只有 Type 与 Value；Field 是第三类名字，不是命名空间、也不进作用域栈）：

| 命名空间 | 住在哪 | 谁消费它 |
|---|---|---|
| **Type** | `Scope::types`（沿 `Sema.scopes` 从栈顶往外找）；内建类型与 `Box` / `Vec` 在根作用域 | `resolve_type` 查 `Path` 的第一段；`Self` 由 `cur_self` 决定 |
| **Value** | 顶层与局部在 `Scope::values`；**关联项**在 `assoc[结构体]`（同一 struct 的全部 `impl` 共享一片） | 表达式里的 `Path`、调用、方法查找、重名检查 |
| **Field** | **不进作用域栈**：就是 `StructDef.fields`，顺序即布局，线性扫 | 字段访问 `e.f`、结构体字面量 `S { f: … }` |

⇒ `Scope` 只装前两个命名空间（`{ parent: Option<ScopeId>, types: HashMap<&'a str, TypeSym>, values: HashMap<&'a str, ValueSym> }`，crate 根 `parent` 是 `None`）。**`TyId` 装不进 `types`**：`Box` 与 `Vec` 是带一个参数的**类型构造器**——名字本身不是类型，`Box<i32>` 才是 ⇒ `TypeSym` 要能区分"名字即类型"与"还要再吃一个类型实参"：`Ty(TyId) | BoxCtor | VecCtor`。

**`values` 的元素 = 值命名空间里一个名字绑定了什么**：

```rust
/// 绑定的身份就是它的出生地：语句的 StmtId / 函数的第 index 个形参 / 第 item 个函数的接收者
pub enum BindingId { Param { item: ItemId, index: usize }, Let(StmtId), Recv(ItemId) }

pub enum ValueSym {
    Local(BindingId),  // let 绑定 / 形参 / 接收者。lowering 的 vars 表（BindingId → alloca）拿它做键
    Fn(ast::ItemId),   // 顶层函数或方法：函数体在 ast.items 里、签名在 fn_sig 里，这里只记身份、不复制
    Const(ast::ItemId),// 顶层常量或关联常量
    Builtin(Builtin),  // 编译器提供、没有源码 ItemId 的函数（见下）
}

pub enum Builtin {
    GetI32, PrintI32, PrintlnI32,        // 无载荷：自由函数，签名固定
    ContainerNew(TyId),                  // `Box<T>::new` / `Vec<T>::new`，载荷是那个容器类型
    Clone(TyId),                         // `Box` / `Vec` / 数组 / 任意 derive 出的 `clone`
    ArrayLen(TyId), VecLen(TyId), VecIsEmpty(TyId),
    VecPush(TyId), VecRemove(TyId),      // 载荷是容器类型，元素类型由它现推
}

/// 一个可调物的签名：用户函数与内建走同一个形状
pub struct FnSig { recv: Option<ParamSig>, params: Vec<ParamSig>, ret: TyId }

/// 一个形参槽位：类型 + **绑定**是否 `mut`（`mut x: i32` / `mut self`）。
/// 接收者复用同一个形状——`self` 语义上就是第零个参数。
pub struct ParamSig { pub ty: TyId, pub binding_mut: bool }
```

**`ParamSig` 比 `TyId` 多一个 `binding_mut` 是必需的**：类型答不出"这个绑定能不能重新赋值"；`let` 的 `mut` 能现读 AST（绑定就在那条语句上），而**形参与接收者的 `mut` 写在函数签名上、离使用点很远** ⇒ 预扫时一并收进 `FnSig`（§2.3.1），此后 `Path` 只查表。**接收者上两个不同的 `mut` 正好是交叉的**：`&mut self` 是引用可变、绑定不可变（`self` 能改字段、不能给自己重新赋值），`mut self` 是无引用、绑定可变。**载荷是"接收者 / 容器的具体类型"而不是身份**：内建的签名随类型而变（`Vec<i32>::push` 收 `i32`、`Vec<bool>::push` 收 `bool`），由 `Builtin::sig(&self, tys) -> FnSig` 现算，**`sig` 是内建签名唯一的出处**。

**往作用域里插名字、撞名就报错的入口只有 `declare_type` / `declare_value` 两个**（`let` 与形参不走它们——它们的绑定在初始式走完之后才可见）。**四条由负例钉死的纪律**：① **struct 名不进 `values`** ⇒ `struct Same` 与 `fn Same` 共存，而 `S(1)` 是"未解析的值名"；② **`let` 的绑定在初始式之后才可见**，否则 `let x = x;` 会拿到自己；③ **`self` 走普通作用域绑定**（`ValueSym::Local(BindingId::Recv(item))`）——`cur_self` 只管 `Self`，impl 常量求值 / 无接收者的关联函数 / 根函数三种情况都没有这条绑定，查不到即报错；④ **保护名只填根作用域、只填各自那张表**——`i32`/`u32`/`isize`/`usize`/`bool` 进 `types`，三个内建 I/O 进 `values`，局部绑定**不查**保护名（`let Vec = …;` 合法）。四个 derive 名（`Copy`/`Clone`/`PartialEq`/`Eq`）**故意不登记**：把它们当 struct 名用是 UB，按"UB 从简"处理（[`spec-mapping.md`](spec-mapping.md) §4）。

**`BindingId` 的身份就是它的出生地**（定义见上）：没有计数器、没有 `new_binding`。**`ScopeId` 就是 `scopes` 的下标**；"块属于哪一层"不落表——作用域嵌套在 AST 里本来就看得见，`check_block` 进出时压弹即可。

**sema 里唯一一处把 `Span` 变回文本的地方是 `Sema::text(&self, span) -> &'a str`**——它也是**名字比较的唯一场所**（§1.1 的分层规则）。⚠ **返回类型必须是 `&'a str`**（不能是 `&str`、不能做成 `Index`）：作用域表的键要活过对 `Sema` 的任何借用。**作用域表的键就是切出来的 `&'a str`**（按内容哈希，两个不同位置写的 `flag` 落到同一格）；名字**不另造 id 空间**。

**命名约定**：**`Ty` 系列（`TyId` / `TyKind` / `TyArena`）是 intern 之后的语义类型，`Type` 系列（`ast::TypeId` / `ast::TypeKind`）是源码里的语法类型**；sema 里引用语法节点**一律写限定名 `ast::TypeId`**（混用是编译错误）。**类型的宿主是 `TyArena`，与 `Tables` 并列**——lowering、printer、backend 都要按 `TyId` 稠密查**布局**（`Layout { size, align }`：占多少字节、按几字节对齐；后端算栈帧、lowering 算 `alloca` 大小与元素跨步都靠它）。`Tables` 的形状见 §1.2.3。

```rust
pub struct TyId(pub usize);      // 与 ast::TypeId 是两码事：那是语法节点，这是语义类型
pub struct StructId(pub usize);

pub enum TyKind {                 // ★ 变体里只放 TyId，绝不放 TyKind 内联
    I32, U32, Isize, Usize,       // 四个都是 4B/4，LLVM 里全是 i32 —— 差别只在运算的有符号性
    Bool, Unit, Never,            // bool 1B/1；() 0B/1
    Ref { mutable: bool, inner: TyId },
    Boxed(TyId), Vec(TyId),       // Box 一个地址；Vec 12B/4
    Array { elem: TyId, len: u32 },   // len 已求值：规范说 [i32; 4] 与 [i32; (4usize)] 是同一个类型
    Struct(StructId),             // ★ 字段表在别处，不内联进来
}

pub struct StructDef {            // "一个 struct 的字段表"本身，TyKind::Struct 指的就是它
    pub name:   String,               // 源码里的名字（"Point"）；诊断要点名，printer 的 %struct.Point 也要用
    pub span:   Span,                 // 名字那一处；布局环的报错要指回 `struct Bad` 的 `Bad`
    pub fields: Vec<(String, TyId)>,  // 声明顺序：规范要求 src 顺序 = 布局顺序
    pub offsets: Vec<u32>,            // ★ 算出来的，不是声明的：与 fields 同长同序（layout_of 填）
    pub derives: HashSet<Derive>,     // ★ 这个 struct 声明的能力；落表时已去重（重复当场报错）
}

pub struct TyArena {
    kinds:     Vec<TyKind>,
    interner:  HashMap<TyKind, TyId>,   // 结构共享：类型相等退化成 usize 比较
    layouts:   Vec<Option<Layout>>,     // 与 kinds 同序同长；None = 还没算过
    structs:   Vec<StructDef>,
    struct_ty: Vec<TyId>,               // 与 structs 同长：该 struct 的 TyKind::Struct 那个 TyId；★ interner 的反向索引
    visiting:  Vec<Color>,              // ★ 与 structs 同长（不是与 kinds）：三态，见下面环检测
}
```

`StructDef.span` 与 `struct_ty` 的存在理由都是"手边只剩一个 id"：布局环要 span 才能报位置，`Self` 要换成一个 `TyId` 而 `structs` 里只有 `StructDef`。**`interner` 是类型去重的入口**：命中返回已有的 `TyId`，没命中才 push ⇒「两个类型相同」在整条流水线上就是「`TyId` 相等」。**自引用 struct 的顺序**：`struct A { next: Box<A> }` 解析字段时会再遇到 `A` ⇒ `TyKind::Struct(id)` 必须在字段解析**之前**就能 intern，字段表由 `finish_struct(id)` 事后填——**先造壳、后填字段分在两步**（造壳在 §2.3.1 第 2a 步、填字段在第 3 步）。**`derives` 是"声明出来的能力"**：造壳时 insert（重复条目当场报错），之后"支不支持 `Clone`"就是一次 `contains`（判据落在 `capable`）。**`struct_items`（`StructId → ItemId`）挂在 `Sema` 上、不在这张表里也不在 `Tables` 里**（2a 自己 push，与 `new_struct` 必须成对出现；只服务第 3 步，见 [`arch-phase2.md`](arch-phase2.md) #62）；**`ll_ty`（`TyKind → .ll`）就是下面**第一张**拼写表本身**，只服务 printer——`IrTy → .ll` 那第二张挂在 `IrTy` 上（`ir/mod.rs`）。别在别处另写一份。

**`TyArena` 上的操作**（它不认识 AST；错误自己报，span 取自 `StructDef`）：

| 名字 | 干什么 |
|---|---|
| `intern(kind) -> TyId` | 去重入口；未命中时推 `kinds` **并**给 `layouts` 补一个 `None`（两张表必须永远同长） |
| `new_struct(name, span, derives) -> (StructId, TyId)` | **造壳**：`fields` / `offsets` 先留空 ⇒ 推 `structs` ⇒ intern 出 `TyKind::Struct(id)` ⇒ 记进 `struct_ty`、给 `visiting` 推一个 `White` |
| `finish_struct(id, fields)` | **往 `StructDef.fields` 里装东西的唯一入口**（装**一张** struct） |
| `capable(ty, d: Derive) -> bool` | **能力谓词**：这个类型够不够格 `Copy` / `Clone` / `PartialEq` / `Eq`。**struct 只看它自己声明没声明、不往字段里递归** ⇒ 递归类型（`struct Node { children: Vec<Node> }`）天然终止。三处共用：内建 `clone` 的可用性、需求侧（`==` 要 `PartialEq`、`[e; N>1]` 要 `Copy`）、声明侧（逐字段查） |
| `struct_ty(id) -> TyId` | 取 `struct_ty[id]`；`Self` 要换成 `TyId` 时用它 |
| `layout_of(ty) -> Result<Layout, SemError>` | 下表；布局环在这里报 |
| `is_scalar(ty) -> bool` | 规格：`size != 0 && !matches!(kind, Array \| Struct \| Vec)`；mem2reg 的 `is_promotable` 与后端的"一个字还是 N 字节"开关 |
| `coerce(from, to) -> Option<Coercion>` | 一对类型的隐式转换判据（允许清单见 [`spec-mapping.md`](spec-mapping.md) §7.3）；`None` = 不允许。六个值就是 lowering 要发的动作（`Coercion` 在 `tables.rs`；`AutoRef` / `AutoRefMut` 由点号调用记在接收者身上，见 §1.2.3） |
| `derefs_to(cur, target, mutable_path) -> bool` | `coerce` 的帮手：`cur` 沿内置解引用（`&U` / `&mut U` / `Box<U>` → `U`）能否走到 `target`；`mutable_path` ⇒ 路径上不许出现共享引用 |
| `lub(tys) -> Option<(TyId, Vec<Option<Coercion>>)>` | 一组结果的公共类型（三步算法见 [`spec-mapping.md`](spec-mapping.md) §7.3）；全 `!` ⇒ `Never`，空输入 ⇒ `None`。末尾给**每个**输入回传它要做的调整，`Array` / `If` / `Loop` 三个臂回填到**产出该值的表达式节点自己**身上（§1.2.3） |

**布局怎么算**（`layout_of`，与规范参考表逐条一致）：

| 类型 | size / align |
|---|---|
| `I32` `U32` `Isize` `Usize` | 4 / 4（LLVM 里全是 i32） |
| `Bool` | 1 / 1（LLVM i1，但存储 1 字节） |
| `Unit` `Never` | 0 / 1 |
| `Ref` / `Boxed` | 4 / 4（一个地址） |
| `Vec` | 12 / 4（★ 不递归进元素） |
| `Array { elem, n }` | `elem.size * n` / `elem.align` |
| `Struct(s)` | 按声明顺序：每字段先 `off = round_up(off, align)` 再 `off += size`；总 size 向上取整到各字段最大对齐，align = 各字段最大对齐 |

**环检测就是那个三态 `visiting` 数组**（三色 DFS，按 `StructId` 索引）：`White` = 没进过 ⇒ 标成 `Gray` 再往下递归；`Gray` = **正在这一条递归链上** ⇒ 报布局环 `SemError`；`Black` = 算完了、`layouts[ty]` 里有缓存。⚠ **两态不够**：菱形依赖（`struct A { p: B, q: B }` 里 `B` 会被走两次）与真环必须分开，否则误拒合法程序或退化成指数重算。**`Box` / `Vec` 永不递归进自己的参数**，这是唯二能打断布局环的东西；**内联数组不能破环**，**外层套个容器也救不了内层非法的声明**。**算一次、缓存在 `TyArena` 里**；**消费它的四处**：lowering 要 `alloca` 大小 / 元素跨步 / `memcpy` 长度 / `__rx_alloc` 的 size 与 align；后端要栈帧与 load-store 宽度。（完整推导见 [`arch-phase2.md`](arch-phase2.md) §2.2.1。）

**LLVM 侧的拼写表有两张**：`TyKind → .ll`（下表，**只服务聚合**——`%struct.S` 的字段、`Alloca(TyId)` 的内容、`Aggregate(TyId)` 的展开，聚合的形状只有源码类型知道）与 `IrTy → .ll`（本节末尾，值 / 常量 / 全局 / 签名都用它）。**两个消费者**：printer（发 `%struct.S = type {...}`、函数签名、`alloca` 的类型）与 backend（决定一个类型占几个字节、按什么宽度 load/store）。

| `TyKind` | `.ll` 拼写 | 备注 |
|---|---|---|
| `I32` `U32` `Isize` `Usize` | `i32` | 四者同一个 LLVM 类型 ⇒ `as` 的整数那一支零指令 |
| `Bool` | `i1` | 存储 1 字节 / align 1。**存进去的只许是 0/1**——来源只有 `icmp` 与 `zext`，天然满足 |
| `Unit` | `{}`（聚合内）/ `void`（签名） | 0B/1；`let x: ()` 是**零尺寸绑定**，按 UB 从简处理（[`spec-mapping.md`](spec-mapping.md) §4）⇒ **不发 alloca**、什么都不做 |
| `Never` | `void`（签名位置） | 值位置不出现 |
| `Ref { .. }` | `ptr` | 可变性是源码概念，运行期不携带 |
| `Boxed(_)` | `ptr` | |
| `Vec(_)` | `%Vec` —— **一个共享定义** `%Vec = type { ptr, i32, i32 }` | 元素类型不进表示 ⇒ 不需要 mangle |
| `Array { elem, len }` | `[<len> x <elem_ll_ty>]` | 不需要具名类型 |
| `Struct(s)` | `%struct.<源码名>` | clang 自己的习惯；前缀同时避开与用户 `struct Vec` 撞名（那是 UB） |

⚠ **`%struct.S` 用 LLVM 的默认布局规则，与规范参考表逐字节相同** ⇒ `gep %struct.S, ptr %p, i32 0, i32 k` 在 clang 路径与自写后端上含义一致。**聚合常量**（`ConstKind::Aggregate`，类型由 `Const.ty` 给）用 struct 自己的字段表、**手工不加 padding**（padding 由 LLVM 按同一张表补）；**常量不是 `Value`**，所以它的 `IrTy` 可以是 `Aggregate` / `Bytes`（不变式 3 只管 `Value`）。

**IR 的类型是另一套：`IrTy`**（`ir/mod.rs`），与 `TyArena` 里的源码类型分开——**IR 不再往 `TyArena` 里 intern 任何东西**。

| `IrTy` | `.ll` 拼写 | 谁填它 |
|---|---|---|
| `Void` | `void` | 签名位置的返回类型——`-> ()`、`-> !`、**聚合返回**三者都落这里（聚合的真返回类型记在 `Function.sret` 上） |
| `I1` | `i1` | `bool` |
| `I32` | `i32` | `i32` / `u32` / `isize` / `usize` 四合一 |
| `Ptr(TyId)` | `ptr` | 一切地址：`&T` / `&mut T` / `Box<T>`、`alloca` 的槽、sret 槽、聚合形参、`Gep` 的结果；**ABI 声明里的裸 `ptr`**（`printf`/`malloc`/`memcpy`）pointee 填 `unit` 占位——声明处本就不知道指向什么 |
| `Bytes(n)` | `[n x i8]` | 格式串全局的内容（源码类型系统写不出 8 位整数） |
| `Aggregate(TyId)` | 按上面的 `TyKind` 表展开 | 常量与全局的聚合内容 |

**它是 `Copy` 的、没有 arena、没有 interner**——LLVM 侧的机器类型就这么几个。**pointee 用 `TyId`**：指着什么是个程序类型，算布局、算步进还要问 `TyArena`；不透明 `ptr` 的 pointee 不进 `.ll`，只服务后端（宽度）与 pass。

**翻译只有两个函数**（都挂在 `IrTy` 上，`ir/mod.rs`）：`IrTy::of(tys, ty)` 给"一个值"——`bool → I1`、四种整数 → `I32`、`()`/`!` → `Void`、`&T`/`&mut T`/`Box<T>` → `Ptr(inner)`、聚合 → `Aggregate(ty)`；`IrTy::param(tys, ty)` 给形参与槽位——是聚合就落成 `Ptr(ty)`（传地址，见 [`arch-phase2.md`](arch-phase2.md) 的聚合实参约定），否则同 `of`。⚠ **零尺寸形参（`fn f(x: ())`）不归它管**：`()` 只在**结果**位置合法，形参位是 UB（[`spec-mapping.md`](spec-mapping.md) §4 的"单位结果例外之外的零尺寸数据"）⇒ 不进任何测试，`param` 不为它做特殊安排。**`Alloca(TyId)` / `Gep.pointee` / `GepStep.ty` / `sret` 保持 `TyId`**：布局与步进要的正是源码类型。

⚠ **"不加 `TyKind::Ptr`"（[#61](arch-phase2.md)）与本节不冲突**：那条说的是**不动 `TyKind`**（源码类型集保持封闭），本条说的是 **IR 有自己的类型空间**。本节此前那张"每个 `ptr` 位点用哪个现成变体"的表由 `IrTy::Ptr` 取代——位点不再需要各自挑变体了（[#63](arch-phase2.md)）。

#### 2.2.2 IR：Module / Function / BasicBlock / Inst / Value

`Module` 握着类型 arena 与三个数据 arena（函数 / 全局 / 常量）；函数里装着块，块里装着指令，指令的操作数是 `ValueId`——**形状与 LLVM 同构，拼写只在 printer 一处迁就 clang**。

```rust
// ir/ids.rs —— 每个 arena 一个具体新类型，互不相通（同 ast.rs 的做法）
pub struct FuncId(pub usize);
pub struct BlockId(pub usize);
pub struct InstId(pub usize);
pub struct ValueId(pub usize);
pub struct ConstId(pub usize);
pub struct GlobalId(pub usize);

// ir/module.rs。triple / data_layout 是**发给 clang 的目标说明**（不参与我们的任何算法），
// printer 把它们当常量写在 .ll 文件头上，不进 Module
pub struct Module {
    pub tys:         TyArena,        // ★ 从 Checked 移进来的（§2.1）：lowering 之后只读
    pub funcs:       Vec<Function>,  // define 与 declare 同住（declare 的 blocks 为空）
    pub globals:     Vec<Global>,    // 私有全局：内建包装的格式串（@.fmt_int 这类；Rx 没有字符串字面量）
    pub consts:      Vec<Const>,     // 标量常量与聚合常量（zeroinitializer 等）
    pub struct_tys:  Vec<StructId>,  // printer 要写的 struct：依赖后序，由 IR 构造器顺手登记（只增不减）
}

pub struct Global {                    // 有地址的东西：私有全局（@.fmt_int 这类格式串）
    pub name:    String,               // ★ 符号名，不是源码文本：谁铸的名字谁存（IR 里没有 src 可切）
    pub ty:      IrTy,                 // 内容类型；格式串这里是 IrTy::Bytes(N)
    pub init:    ConstId,              // 初值：指向 consts 里的一个聚合常量
    pub linkage: Linkage,
}

pub struct Const {                     // 没有地址的东西：能被任意多条指令直接当操作数用
    pub kind: ConstKind,
    pub ty:   IrTy,                    // ★ 同上：IR 的机器类型，不是源码的 TyId
}

pub enum ConstKind {
    Int(i64),                          // 收所有整数类型与 bool，按 ty 截断/重解释（i32/u32/isize/usize 都是 4B）
    Zero,                              // zeroinitializer：聚合（尤其大数组）的全零初值，不必逐元素展开
    Null,                              // 空指针：类型必须是 IrTy::Ptr(_)；Vec 的 data 初值就是它
    Aggregate(Vec<ConstId>),           // 逐元素的聚合常量（数组、struct）
    Bytes(Vec<u8>),                    // 字节串（格式串）；类型恒为 IrTy::Bytes(len)，逐字节写进 .ll
}

pub enum Linkage {
    External,   // 别处也能看见：REIMU libc 提供的 printf / malloc，我们只 declare
    Internal,   // 本模块私有，但要有正常符号名：__rx.main（给 C 运行时从外部起跳）
    Private,    // 内部临时量，连符号名都不该外泄：@.fmt_int 这类格式串
}
```

**下面四个结构里的类型字段一律是 `IrTy`**（§2.2.1 末尾）：`Global.ty` / `Const.ty` / `Value.ty` / `Function.ret`。但 `IrTy` 自己有两支装着 `TyId`（`Ptr(TyId)` / `Aggregate(TyId)`），再加上"只要布局与形状"的那三处——`Alloca(TyId)`（开多大）、`Gep.pointee` + `GepStep.ty`（怎么跨步）、`Function.sret`（返回槽里装的是什么）——**全模块一共六个 `TyId` 位点**；这几处留 `TyId` 不是漏改，是它们真的需要源码类型。

⚠ **`tys` 住在 `Module` 里服务的就是这六个位点**：`TyId` 是个下标，离开 `TyArena` 就没有含义（`5` 只是"第 5 个类型"）⇒ 凡是被 `Module` 用 `TyId` 指着的 arena，都**必须能从 `Module` 走到**。它是随 `Checked` 一起搬进来、**由 `Module` 持有**的（`program` 里那句 `Module::new(ck.tys)` 是一次所有权转移，不是借用），所以下游（printer / 后端 / `verify`）拿到一个 `&Module` 就够，不必再配第二个参数——接口上因此只出现 `IrTy`，`TyArena` 只剩 `ir/mod.rs` 自己在用。要构造 `IrTy` 的地方走 `Module` 上的 `&self` 包装（`ty_of` / `param_ty`），`LowerCtx` 里不出现 `tys` 这个名字。

⇒ `globals` 与 `consts` 的分界是**有没有地址**：`@.fmt_int` 出现在 `.ll` 的全局区、打印成一个符号名，`42` 只出现在某个操作数位置上（聚合常量还得能直接当 `store` / `memcpy` 的源，否则 `[0; 100]` 要先物化进内存）。**格式串是两者叠在一起**：`ConstKind::Bytes` 只是初值（`[N x i8]` 的比特）；`printf` 的形参是 `ptr`，而 LLVM 没有“取字面量地址”的操作数 ⇒ 必须再包一个 `Global`，用它打印出的符号地址（`@.fmt_int`，操作数类型 `ptr`）去调用。**`Global` 有 `Linkage` 而 `Const` 没有**：链接属性是**符号**的属性；三个变体都必须区分（`Private` 表达"不许被外部看见"，否则 `@.fmt_int` 会在链接期与别人的同名符号撞车——两边都合法、都编过、链起来随机错）。

**`Const` 那两个字段分工不同，不是一份冗余**：`kind` 是**哪些比特**、`ty` 是**这些比特怎么解释、占多大**，两者正交——`Int(1)` 挂 `I1` 是 `true`、挂 `I32` 是 `1`，所以谁都能推不出谁（`Zero` 的 payload 是空的，它的全部信息就是 `ty`；`Aggregate` 的元素个数与各元素类型也全在 `ty` 指着的源码类型里）。⇒ 真正冗余的只有三处：`Bytes(v)` 的长度 vs `Bytes(n)` 的 n、`Aggregate(elems)` 的元素数 vs `ty` 的形状、`Int` 挂 `I1` 时只许 0/1；它们和 `Inst.result` ↔ `ValueKind::Inst` 是同一类账——**构造点唯一（`const_int` / `const_null` / `global_str`；`Zero` 待数组零初值落地时补一个构造点）加一条 verifier 不变式**就够（§2.3.4 不变式 8），不必把类型折进 `kind`：折进去是让**每个读点**多一层解构，去防一个**只在三个构造点**能犯的错。**`Const` 与 `Value` 的形状刻意同构**（`{ kind, ty }`）——两边都是"怎么来的 + 是什么机器类型"，printer 与后端对它们的处理路径因此一模一样（`ValueKind::Const(id)` 就是"转去查 `consts[id]`"）。

```rust
pub struct Function {
    pub name:    String,          // ★ 符号名就该是 String —— IR 没有 src 可切
    pub linkage: Linkage,
    pub ret:     IrTy,            // 签名位置的返回类型：() / ! 都是 Void，聚合也是 Void（真返回类型见 sret）
    pub sret:    Option<TyId>,    // Some(T) ⇒ params[0] 是调用者给的返回槽地址（聚合返回）；★ 这里要的是源码类型
    pub var_args: bool,           // 只为 declare printf / scanf
    pub params:  Vec<ValueId>,    // ★ 形参自己就是 Value（SSA 的入口），不是槽
    pub blocks:  Vec<BlockId>,    // blocks[0] = entry；空 ⇒ 这是 declare
    pub insts:   Vec<Inst>,       // ★ 扁平 arena
    pub values:  Vec<Value>,      // ★ 扁平 arena，与 use_def 同序同长
    pub use_def: Vec<Vec<Use>>,   // ★ 派生但常驻：DCE 的不动点里要反复查
    pub span:    Span,            // 函数名那一处；`wrap_c_main` 与 `end_fn` 抄它（§2.3.2 的 span 表）
}

pub struct BasicBlock {
    pub insts: Vec<InstId>,   // 块内顺序；★ terminator 不在里面；★ 开头的 φ 之后才许有普通指令
    pub term:  Terminator,    // ★ 恒有：建块时写 Unreachable 占位，finish_block 时覆盖
    pub span:  Span,
}

pub enum Terminator {
    Unreachable,                                            // 建壳时的占位；也当真：封口后剩下的语句、`!` 类型的函数尾（§2.3.2 三）
    Ret(Option<ValueId>),                                   // None ⇒ ret void
    Br(BlockId),
    CondBr { cond: ValueId, then_bb: BlockId, else_bb: BlockId },
}
```

**`Terminator` 是独立字段、不是一种 `InstKind`**：「每个块恰好一个终结指令」变成**类型事实**，`successors()` 五行写完，不用 `last()` + `unwrap()`。**块的构造协议**：「占位」指**目标块已经作为一个空壳存在**，不是 id 为 `None`——`f.new_block()` 立刻 push 一个 `term: Unreachable` 的块并返回合法 `BlockId`，`br` 可以在目标块还没内容时就点名它，写完调 `f.finish_block(b, term)` 覆盖 ⇒ **IR 里见不到 `Option<BlockId>`**（跳转目标恒是一个已经存在的块）。唯一那个 `Option<BlockId>` 是 lowering 的落笔点 `cur`（§2.3.2 三）：它的 `None` 读作"现在没地方写"，与"某个跳转目标为空"不是一回事。Rx 没有 `match` ⇒ 不需要 `switch`。**`Function.span` / `BasicBlock.span` 留着**（`Inst` 也有一个同名的）：函数与块的边界在源码里有位置——只服务 `verify` / pass / 后端**断言**的定位（用户可见的错误到 sema 为止，`.ll` 里也不带源码位置），pass 新造的块/指令抄来源的 span。**不存更多**：变量名、语句边界一概不进 IR（那些在 `Tables` 里）。

```rust
pub struct Inst {
    pub kind:   InstKind,
    pub result: Option<ValueId>,   // 无结果的指令（store / memcpy / void call）是 None
    pub span:   Span,              // 断言定位与 dump；pass 新造的指令抄来源指令的 span
}

pub struct Value {
    pub kind: ValueKind,
    pub ty:   IrTy,                // ★ 只许 Void / I1 / I32 / Ptr(_)：聚合只住内存（§2.3.4 不变式 3）
}

pub enum ValueKind {
    Inst(InstId),                        // 指令结果
    Param { func: FuncId, index: u32 },  // ★ 形参 —— 单这一支就注定 Value 必须独立成 arena
    Const(ConstId),
    Global(GlobalId),                    // 全局地址
}

/// 使用点：uses[v.0] = 所有用到 v 的位置
pub enum Site { Inst(InstId), Term(BlockId) }
pub struct Use { pub site: Site, pub operand: u32 }

```

⚠ **`Inst.result` 与 `ValueKind::Inst` 互指，这不是循环引用**：两边都是 `usize` 的新类型（`Copy`），环只存在于**编号**里——两个 arena 是并列的两个 `Vec`，Rust 的所有权与借用根本看不见这条环。用 `Box` / `&` 直接互指才真写不出来（那时得 `Rc<RefCell<…>>` 或 `Weak`），arena + id 正是为避开这件事而存在的。代价是这份**冗余**要维护（两个方向都有读者，见下），规矩只有一条：**写入点唯一**——`Inst.result` 只在 `emit` / `emit_void` 里被落下（§2.3.2 四），别处只读；`verify()` 的不变式 1 就是照它查的。⚠ 两个方向的**形状不对称**：`Inst.result` 是 `Option`（`Store` / `Memcpy` / 返回 `void` 的调用没有结果），而 `ValueKind::Inst` 这一支只在有结果时出现 ⇒ "值 → 它的定义指令"是全的，"指令 → 它的结果值"是部分的。**建一条有结果的指令时顺序被卡住**：`ValueKind::Inst` 要 `InstId`，所以只能 先建 `Inst`（`result: None`）→ 拿到 `InstId` → 造 `Value` → **回填** `result`——这三步由 `emit` 一处包掉。

**为什么操作数是 `ValueId`、而 `ValueKind` 里没有"表达式"**：**IR 里没有"表达式"这个概念**。表达式是 AST 层的对象（`BinOp { lhs: ExprId, rhs: ExprId }`），它表达的是"这个子计算**还没算**"；到 IR 这一层求值顺序已经定死、每个中间结果都已经算过**并有了名字**——操作数不是"要做的计算"，是一个现成结果，指令只负责读它（这就是 SSA）。源码表达式 → `ValueId` 的对应由 lowering 里那个 `lower_value(e) -> Option<ValueId>` **函数**当场算出来（§2.3.2），**跑完即弃、不作为字段留在 IR 里**；要指回源码有 `Inst.span`。⚠ 这条对应**不是一一映射**，所以也存不下：`ValueId` 是**结果的**编号、不是表达式的编号——一个表达式可能发 0 条、1 条或多条指令。多个表达式可以是同一个值（`&x` 写两遍、`&mut x` 配 `&T` 位点，都降成 `x` 那条 `alloca` 的结果；`1` 与 `(1)` 是同一个常量）；一个表达式也可以是多个值（`p.x` 降成 `Gep` + `Load` 两条、各有自己的结果）。`ValueKind` 回答的不是"我是哪个表达式"，是"**我从哪来**"。

**谁在问这个 `kind`**——凡是把 `ValueId` 当**操作数**消费的地方，问的都是"它在文本 / 机器里**叫什么、定义在哪**"（要问"它来自哪个表达式"的地方一个也没有，那件事查不到、也不该存）：

| 谁来问 | 五种来源各自的答案 |
|---|---|
| printer（§2.2.4） | `Inst` / `Param` 进函数内的本地编号表（形参按 `index` 排在最前）；`Const` 打内联字面量、`Global` 打 `@名` |
| 后端（阶段三） | `Const` ⇒ 立即数；`Param` ⇒ 入口从 `a0…` 搬进来；`Global` ⇒ `la` 取地址；`Inst` ⇒ 它在定义处分配到的寄存器 / 栈槽——**"是不是指令算出来的"就等于"它有没有一个定义点可供分配"** |
| mem2reg / DCE（§2.3.3、§4.3） | mem2reg 通过 `Inst(id)` 找到 `Alloca`，用函数的用点表改写引用；DCE 通过 `Inst(id)` 从活操作数找到定义 |
| `verify()`（§2.3.4） | 不变式 1（`inst.result` 与 `ValueKind::Inst` 互相一致）与 7（`uses` 与 `InstKind::operands()` 一致）就是照它查的 |
| 开发期断言 / dump | `Inst(id)` ⇒ `insts[id].span`（§2.2.2：span 只服务开发期） |

⇒ 一句话：**`Value` 是"一个算好的结果"的统一编号，`kind` 是"这个名字该怎么写、它的定义在哪儿"的答案**；删掉它，上面这五个读者就各要重建一遍同样的五分支——而它同时还是"`Value` 必须独立成 arena"的理由本身（[`arch-phase2.md`](arch-phase2.md) §2.2.2：形参 / 常量 / 全局**压根不由指令定义**）。

```rust
pub enum InstKind {
    Nop,                                                    // 墓碑：删掉的指令（见下）
    Phi   { incomings: Vec<(ValueId, BlockId)> },
    Alloca{ ty: TyId },                                     // ★ 只在 entry 块（lowering 不变式）
    Load  { ptr: ValueId },
    Store { ptr: ValueId, val: ValueId },
    Gep   { pointee: TyId, base: ValueId, steps: Vec<GepStep> },
    Bin   { op: BinOp, lhs: ValueId, rhs: ValueId },         // add…sdiv/udiv…xor…shl/ashr
    Un    { op: UnOp, val: ValueId },                        // Neg | Not
    Icmp  { pred: IntPred, lhs: ValueId, rhs: ValueId },     // 10 个谓词；结果类型 = bool
    Zext  { val: ValueId },                                  // bool → i32（`as` 唯一要发指令的一支）
    Memcpy{ dst: ValueId, src: ValueId, len: MemLen },       // 聚合复制
    Call  { callee: FuncId, args: Vec<ValueId> },            // 直接调用
}

pub enum GepIndex { Const(u32), Value(ValueId) }
pub struct GepStep { pub ty: TyId, pub index: GepIndex }   // 与 LLVM 同构：ty 定跨步，index 定偏移
pub enum MemLen { Const(u32), Value(ValueId) }             // 静态聚合复制与 Vec 增长的动态复制共用一支

pub enum BinOp {          // 13 个：源码的 9 个二进制运算符，按"符号性"与"LLVM 认不认"拆开
    Add, Sub, Mul,                    // 三个不分符号：i32 型本身不带符号性
    SDiv, UDiv, SRem, URem,           // / 与 % 各拆成有符号/无符号两条 ⇒ 只看 opcode 就够
    And, Or, Xor,                     // 位运算
    Shl, LShr, AShr,                  // << 一条；>> 拆成逻辑右移/算术右移
}

pub enum UnOp { Neg, Not }            // 2 个：一元 - 与 !。RV32 各有一条指令，后端一对一
pub enum IntPred {                    // 10 个：LLVM 整数比较谓词，一个不多一个不少
    Eq, Ne,                           // 6 个源码比较运算符
    Slt, Sle, Sgt, Sge,               // < <= > >= 的有符号解释
    Ult, Ule, Ugt, Uge,               // 同一批运算符的无符号解释
}
```

**`Bin` 一个变体装 13 个运算符、不铺成 13 个变体**：它们的形状完全一样（两个值操作数、一个值结果），而 IR 里绝大多数代码只关心**形状**；需要按 op 分支的只有 printer 与后端指令选择两处查表。**`Div` 拆成 `SDiv`/`UDiv`**、**一元 `Un` 留着**（RV32 有 `sub rd, x0, rs` 与 `xori rd, rs, -1` 各一条，后端一对一；printer 负责展开成 LLVM 的两操作数写法）。**指令集里有两处刻意的缺席**：没有 `Bitcast`（LLVM 22 只认不透明指针 ⇒ `&mut T → &T` 与 `Box` 解引用**编译成零条指令**）、没有整数转换指令（**四种整数类型都是 32 位** ⇒ `x as u32` 保留位模式、只是重解释符号性，零指令；`trunc` 要"更宽的源"、`sext` 要"更窄的**有符号**源"，两个都没机会出现。只有 `bool as i32` 要发一条 **`zext`**——规范原话是 *False becomes 0 and true becomes 1*，那是零扩展；符号扩展会把 `true` 变成 `-1`）。**`align` 是算出来的，不是存的**：加载类型取 `values[result].ty`，对齐取**那个 `IrTy` 自己的对齐**——`I1` 1 字节、`I32` 与 `Ptr` 4 字节（机器类型一共就这么几种，`TyArena` 不必出场；会被 load/store 的也只有这几种）。

**每个 `InstKind` 对应哪种源码**（读 printer / 后端时对着这张表查；右列是"什么样的 Rx 程序会发出它"）：

| 变体 | 源码里长什么样 | 打印出来 |
|---|---|---|
| `Alloca { ty }` | 每个 `let` 绑定的家（**恒在 entry 块**，不管 `let` 写在哪一行）；聚合形参的复制槽 | `%0 = alloca i32, align 4` |
| `Store` | `let x = e` 的落笔、`x = e` / `x += e`、`p.x = e`、`a[i] = e`、聚合实参复制进形参槽 | `store i32 %1, ptr %0, align 4` |
| `Load` | 读变量 `x`、`p.x` 的后半步、`a[i]` 的后半步、解引用 `*r` | `%2 = load i32, ptr %0, align 4` |
| `Gep` | **算地址**：`p.x` / `a[i]` 的前半步、`&e` 那个地址 | `getelementptr %struct.Point, ptr %0, i32 0, i32 1` |
| `Bin` | `+ - * / %`、`& \| ^`、`<< >>`，以及短路 `&& \|\|` 剩下的那一半 | `%3 = add i32 %a, %b` |
| `Un` | 一元 `-x`、`!b` | `%4 = sub i32 0, %x` |
| `Icmp` | 六个比较 `== != < <= > >=` | `%5 = icmp slt i32 %a, %b`（结果类型 `bool`） |
| `Zext` | `b as i32`——`as` 唯一要发指令的一支 | `%6 = zext i1 %b to i32` |
| `Call` | 任何调用：`f(x)`、`p.sum()`、`println_i32(x)`、`Box::<i32>::new(5)`、`v.push(x)` | `%7 = call i32 @f(i32 %x)`——`call` 后面那个返回类型取 `values[result].ty`（`result: None` ⇒ `void`），实参类型各取自己的 `Value.ty`；**被调方的签名不另存**，在 `funcs[fid]` 上（`callee` 指过去就有 `ret` / `params` / `var_args` / `sret`） |
| `Memcpy` | 整块聚合搬家：`let q = p`（`p` 是聚合）、聚合实参复制、`Vec` 增长搬元素 | `call void @memcpy(ptr, ptr, i32)` |
| `Phi` | **源码里没有对应物**——mem2reg 提升变量时自己插的（§2.3.3） | `%x = phi i32 [ %a, %entry ], [ %b, %then ]` |
| `Nop` | **源码里没有对应物**——删掉的指令留下的墓碑 | 不打印 |

三条口径，缺一条就会读错这张表：① **一条源码表达式 ≠ 一条指令**——`p.x` 是 `Gep` + `Load`，`let x = 1 + 2` 是 `Alloca`（entry）+ `Bin` + `Store`；反过来 `&x` / `&mut T → &T` / `x as u32` **一条都不发**。② **控制流不发指令**——`if` / `while` / `loop` / `break` / `continue` / `return` 产出的是 `Terminator` 和新块，不是 `InstKind` 的成员。③ 除 `Store` / `Memcpy` / 返回 `void` 的 `Call` 外，每条指令都产出一个 `Value`（`ValueKind::Inst`）。

**指令住在一个扁平 arena 里**（`Function.insts: Vec<Inst>` 扁平，`BasicBlock.insts: Vec<InstId>` 只管顺序）：mem2reg 与 DCE 都要**攥住 `InstId`**（rename 阶段手里握着被替换的 `store`，DCE 的工作表是 `Vec<InstId>`），而"每块一个 `Vec<Inst>`"下一条指令只是 `(BlockId, usize)`，一次删除就让该块后续指令的位置全部失效。代价：删除留墓碑（`InstKind::Nop`，`result: None`），printer 跳过它，直到最后可选的压缩 pass 回收。**`Value` 必须与 `Inst` 分开成 arena**：① 有 `Value` 压根不由指令定义——**形参**、常量、全局、函数；② pass 要按 `ValueId` 索引 `Vec<Option<T>>`（常量传播的格、寄存器分配的 `Loc`），它必须稠密、且**不能因为删一条指令而挪位**。`inst.result: Option<ValueId>` 担起"我定义谁"这个方向，`ValueKind::Inst(i)` 担起反方向，`verify()` 用 `debug_assert` 保证两边一致。

**use-def 链是 `Vec<Vec<Use>>`，`Use { site, operand }`**：按 `ValueId.0` 稠密索引；`site` 是 `Inst(id)` 或 `Term(block)`（`ret` / `cond_br` 也用值），`operand: u32` 是操作数槽位号——删一条指令时**必须同时把它从各操作数的使用表里摘掉**，`replace_all_uses_with` 要知道**哪一个槽位**（只存 `InstId` 就得回去重扫操作数，而且 `add %a, %a` 根本分辨不出是哪个）。⚠ **操作数编号只许有一处定义**：`InstKind::operands()` / `set_operand()` 与 `Terminator::operands()` / `set_operand()` 被 use-def 构造器、`replace_all_uses`、将来的 `verify()` 共用（**phi 的 `BlockId` 不算值**，`Call.callee` 不参与）。⚠ **使用表是派生的、不是权威的**——`mem2reg::build_uses` 是 O(N)，**每个 pass 入口都重建一次**（脏掉的 use-def 链不是崩溃，是**静默错代码**）；前驱/后继、支配树、支配边界、活跃性、常量格**全部是 pass 局部暂存**（`Cfg::build(&Module, FuncId)`）。完整推导见 [`arch-phase2.md`](arch-phase2.md) §2.2.2。

#### 2.2.3 名字：谁铸、怎么拼、凭什么不撞

**两套名字空间，纪律完全不同**：

| | `%` 本地名（形参、指令结果、块标签） | `@` 符号名（函数、全局） |
|---|---|---|
| 存不存进 IR | **不存**：`Value` 只有 `kind` + `ty` | **存**：`Function.name` / `Global.name` 是 `String` |
| 谁铸、什么时候 | printer 打印那一刻现编 | 铸造者铸的那一刻写好，此后不动 |
| 服务什么 | **读 `.ll` 的人**：pass 会不停增删指令，存在 IR 里的名字迟早过时 | **链接期的身份**：跨 `.o`、与 C 运行时对上，全靠它 |

**本地名的编号规则**见 §2.2.4（两趟、作用域是函数）。⚠ **例子里的 `then` / `join` / `%x` 是给人读的语义标签；printer 实际打的是 `%bb<下标>` 与纯数字值名。**

**符号名的铸造规则**（`Linkage` 三态见 §2.2.2）：

| 什么东西 | 符号名 | `Linkage` | 谁铸 |
|---|---|---|---|
| 用户自由函数 `fn f` | `__rx.f` | `Internal` | lowering |
| 用户方法 `impl Point { fn sum }` | `__rx.Point.sum` | `Internal` | lowering |
| 源码 `fn main`（`main` 这个拼写留给 C 入口） | `__rx.main`——它就是 `fn main` 的普通 mangle，不是特例 | `Internal` | lowering |
| C 入口 | `main` | `External` | lowering 收尾（§2.3.5 例 A） |
| REIMU libc，**照抄、我们只 `declare`** | `printf` `scanf` `malloc` `memcpy` | `External` | 照抄 `backend.md`，不铸 |
| 运行时契约那四个，**名字照抄、定义由我们发** | `get_i32` `print_i32` `println_i32` `__rx_alloc` | `External` | **lowering 首次用到时发进 `Module`**（连同 §2.3.5 例 A 的包装体与格式串；[`arch-phase2.md`](arch-phase2.md) §2.6 决策 10）——发在 `Module` 里而不是 printer 里，后端才拿得到它们的函数体。⚠ 契约要求 runtime 符号**只链一次** ⇒ 这一段自足；喂 REIMU 的第二个文件是 `{runtime}`，而它是**我们 `BUILD` 自己留的空文件**（[`plan.md`](plan.md) §2.2，Q20 已结案）⇒ 不构成重复定义 |
| 私有全局（**Rx 没有字符串字面量**，只有包装的格式串 `@.fmt_int` / `@.fmt_int_nl`） | `@.` 开头 | `Private` | 同上，与包装一起铸 |
| 按类型生成的 helper（`clone` / `eq` / `Vec::push` / `Vec::remove`） | `@__rx.__h.<kind>.<mangle>` | `Internal` | lowering 的 `Helpers::ensure`（首次用到时登记；§2.3.2 六） |
| struct 类型 / 内建容器类型 | `%struct.Point` / `%Vec`（所有 `Vec<T>` 共用一份） | —（类型不进符号表） | printer |

**三条不撞的保证**（依据是用户标识符文法 `[A-Za-z_][A-Za-z0-9_]*`，`identifiers.md` ⇒ **用户写不出 `.`**，`.` 因此是保留分隔符）：

1. **从源码来的一切符号都带 `__rx.` 前缀** ⇒ 与那批 ABI 钉死的 C 符号恒不相交。⚠ 那批里有 `__rx_alloc`：用户侧若沿用 `__rx_` + 名，`fn alloc` 就铸出 `__rx_alloc`、与 ABI 符号**重定义**，`fn source_main` 撞 `__rx.main` 同理 ⇒ 用户侧一律用 `.`，**`__rx_` 整片留给 ABI**。
2. **`__rx.` 之后的分隔符也是 `.`**（`__rx.Point.sum`）⇒ `struct A { fn b_c }` 与 `struct A_b { fn c }` 不会铸成同一个符号。
3. **重名没有安全网**：实测 LLVM 对重名 `@`（`error: invalid redefinition of function`）与重名 `%` 都是**报错**，不会替你加后缀 ⇒ 上面两条是证明义务，不是风格偏好。

**helper 那一家族凭什么不撞**：helper 名固定是 `__rx` / `__h` / kind / mangle 至少四段，而用户自由函数是 `__rx.f`（两段）、用户方法是 `__rx.Point.sum`（三段、第二段是 struct 名）；`__h` 只会与"名叫 `__h` 的 struct 的方法"在第三段前重合（`__rx.__h.clone`），但 helper 的 kind 后面**还有一段 mangle**，所以仍不同名。mangle 里的 `.` 只是分隔符：用户标识符不含 `.` ⇒ `Vec.Box.i32` 不会被解释成用户类型名。规则：标量用类型名（`i32` / `bool` / `unit` …），引用 `RefMut.<T>` / `Ref.<T>`，容器 `Box.<T>` / `Vec.<T>` / `Arr.<T>.<N>`，struct 用源码名。

**进汇编时**：函数与全局沿用 IR 符号的裸名，去掉前导 `@`；`.` 与 `$` 可以保留。全局定义和 `La` 引用共用 `abi::sym` 的拼写（`@.fmt_int` → `.fmt_int`）。仅 `External` 全局输出 `.globl`，`Internal` / `Private` 保持文件局部；MIR 块标签另用 `.L` 前缀。

#### 2.2.4 printer：Module → .ll

**位置与形态**：`ir::printer::print(m: &Module) -> String` 是纯函数，只读 `Module`、不修改它，也不参与 `--stage=`；唯一调用者是 driver 的 `--emit-ll`（§2.1）。它和 `passes/`、`backend/` 一样直接吃内存 IR。

**内部架构**：模块层一个函数，函数层一个带输出缓冲的结构。

```rust
pub fn print(m: &Module) -> String

struct FnPrinter<'a> {
    m: &'a Module,
    ir: &'a mut String,
    names: HashMap<ValueId, u32>,      // 本函数的本地值编号
    labels: HashMap<BlockId, String>,  // 裸标签："entry" / "bb3"；引用处再加 %
}
```

**所有分区共用一个缓冲区**：`print` 建 `String`，每个分区 helper 收 `&mut String` 直接追加；不逐段返回 `String` 再拼接。固定文本用 `&'static str` + `push_str`，格式化行用 `writeln!(out, ...)`（`use std::fmt::Write as _;`）。

**模块层：固定分区顺序**

| # | 区 | 打印什么 |
|---|---|---|
| 1 | 头部 | `target triple = "riscv32-unknown-none-elf"`、`target datalayout = "e-m:e-p:32:32-i64:64-n32-S128"`。两条都是 printer 里的常量，不进 `Module` |
| 2 | 类型 | 恒打 `%Vec = type { ptr, i32, i32 }`；再按 `m.struct_tys` 的顺序（依赖后序）逐个打 `%struct.<源码名> = type { <字段类型，逗号分隔> }` |
| 3 | 全局 | `m.globals` 逐个：`<name> = <linkage>unnamed_addr constant <ir_ty_str(ty)> <init 字面量>` |
| 4 | 函数 | 按 `m.funcs` 顺序逐个：`f.blocks.is_empty()` ⇒ `declare <ret> <name>(<参数类型列表>)`（`var_args` 追加 `, ...`，**不写 linkage**）；否则交给 `FnPrinter` |
| 5 | 补充声明 | 模块里出现过 `InstKind::Memcpy` 时补 `declare void @memcpy(ptr, ptr, i32)`；没有就不打 |

⚠ **`declare` 只打 `blocks` 为空的函数**：同一符号已有 `define` 时再补一条 `declare`，LLVM 报 `invalid redefinition of function`。声明里的函数按 `f.params` 里每个 `Value.ty` 只写类型（不写 `%n`）；参数为空且 `var_args` 时写 `(...)`，否则写 `(<类型>, ..., ...)`。**`Function.name` / `Global.name` 已含开头的 `@`，打印时原样写。**

⚠ **不需要把 `declare` 提前**：LLVM 接受前向引用——调用**稍后定义**的函数、以及使用**稍后声明**的函数（`declare` 在调用之后）都实测被 clang 接受 ⇒ 一遍 `m.funcs`、按 `blocks.is_empty()` 分派即可，顺序对 `.ll` 没有语义影响。把声明集中在前只服务阅读习惯，不是正确性要求。

**`struct_tys` 从哪来**：`Module` 的 IR 构造器（`push_value` / `push_const` / `emit_value` / `start_function`）在 lowering 建 IR 时调用 `note_ty` 顺手登记，按“字段依赖在前、自身在后”的后序增长；`&T` / `Box<T>` / `Vec<T>` 只写 `ptr` 或共享的 `%Vec`，不展开。printer 只遍历这张表，不重新走一遍 `Module`。

**函数层：两趟**

1. **编号趟** `number(f)`：`f.params` 按顺序占 `%0…`；再按 `f.blocks` 顺序、块内按 `block.insts` 顺序，对每条 `result: Some(v)` 的指令分配下一个号，写进 `names`。
2. **打印趟**：函数头 `define <linkage><ret> <name>(<typed(param)>, ...) {`；逐块先打标签（定义处**不带** `%`），再按同一个 `block.insts` 顺序打指令，最后打终结符；`}` 收尾。

**两趟必须共用同一个顺序**：LLVM 要求显式编号按文本顺序递增（实测 `%2 = ...` 后接 `%1 = ...`，clang 报 `instruction expected to be numbered '%3' or greater`）⇒ 编号趟与打印趟必须看到同一序列；`block.insts` 本来就是发射顺序（`emit_*` 一律追加），直接遍历即可。

**phi 的位置**：LLVM 要求 phi 位于块首，但 lowering 目前不造 `Phi`（`InstKind::Phi` 没有构造点）。将来 mem2reg 插 phi 时由插入方保证它们位于块首，printer 仍直接遍历 `block.insts`，不需要排序抽象。

**块标签**：`f.blocks[0]` → `entry`，其余 → `bb<该块在 f.blocks 里的下标>`；定义处写 `entry:` / `bb3:`，引用处写 `%entry` / `%bb3`。本地名字是**函数作用域**：每个 `define` 从 `%0` 重新开始，不同函数出现同一个 `%1` 合法。⚠ 实测 LLVM 把块标签与值名算作**同一个本地名字空间**（同函数并存 `x2:` 与 `%x2` ⇒ `error: multiple definition of local value named 'x2'`）⇒ 两套拼写必须不同。

**operand 两个入口**（避免类型重复打印）：

- `name(v)`：`Inst` / `Param` → `%<names[v]>`；`Global` → 它的 `name`（已含 `@`）；`Const` → 常量字面量。
- `typed(v)`：`<ir_ty_str(m.values[v].ty)> <name(v)>`。

LLVM 的位点规则：每条指令只有**第一个**操作数位置带类型；`load` / `store` / `gep` / `memcpy` 的指针位置固定写 `ptr`；`call` 的每个实参都写 `typed(arg)`。

**指令模板**（`%r` 是 `result` 的编号；`result: None` 时不写 `%r = `）：

| `InstKind` | 打印 |
|---|---|
| `Alloca(ty)` | `%r = alloca <ty_str(ty)>, align <tys.align_of(ty)>` |
| `Load(p)` | `%r = load <ir_ty_str(values[r].ty)>, ptr <name(p)>, align <ir_align>` |
| `Store { ptr, value }` | `store <ir_ty_str(values[value].ty)> <name(value)>, ptr <name(ptr)>, align <ir_align>` |
| `Gep { pointee, base, steps }` | `%r = getelementptr <ty_str(pointee)>, ptr <name(base)>, i32 <idx>, ...`；`GepIndex::Const(n)` 打 `n`，`Value(v)` 打 `%<names[v]>` |
| `Binary { lhs, rhs, op }` | `%r = <bin_op_str(op)> <typed(lhs)>, <name(rhs)>` |
| `Unary { op: Neg, value }` | `%r = sub i32 0, <name(value)>` |
| `Unary { op: Not, value }` | `%r = xor <values[value].ty> <name(value)>, <true（i1）/ -1（i32）>` |
| `Cmp { lhs, rhs, op }` | `%r = icmp <cmp_op_str(op)> <typed(lhs)>, <name(rhs)>` |
| `Zext { val }` | `%r = zext <typed(val)> to <ir_ty_str(values[r].ty)>` |
| `Call { callee, args }` | `[%r = ]call <ret> <callee>(<typed(arg)>, ...)`；`ret` 取 `values[r].ty`，无结果写 `void`；`callee: FuncId` 打 `funcs[callee].name` |
| `Memcpy { dst, src, len }` | `call void @memcpy(ptr <name(dst)>, ptr <name(src)>, i32 <len>)`；`MemLen::Const(n)` 打 `n`，`Value(v)` 打 `%<names[v]>` |
| `Phi { incomings }` | `%r = phi <values[r].ty> [ <name(v)>, %<label(bb)> ], ...` |

`ir_align` 只按值类型取：`I1` → 1，`I32` / `Ptr` → 4（会被 `load` / `store` 的只有这几种；聚合只走 `Memcpy`）。`alloca` 的对齐取源码类型的 `tys.align_of(ty)`。

**终结符**：

| `Terminator` | 打印 |
|---|---|
| `Ret(None)` | `ret void` |
| `Ret(Some(v))` | `ret <typed(v)>` |
| `Br(b)` | `br label %<label(b)>` |
| `CondBr { cond, then_branch, else_branch }` | `br i1 <name(cond)>, label %<then>, label %<else>` |
| `Unreachable` | `unreachable` |

**常量字面量**（`ConstKind`，不带类型名——类型由调用位点写）：

| `ConstKind` | 打印 |
|---|---|
| `Int(v)`，`ty == I1` | `true` / `false`（`v != 0`） |
| `Int(v)`，`ty == I32` | `(v as u32 as i32)`：按 32 位补码打印，避免超出 `i32` 的字面范围 |
| `Zero` | `zeroinitializer`——LLVM 的“该类型全零常量”，标量与聚合都合法；当前挂在 `I32` 上当 0 用 |
| `Null` | `null` |
| `Bytes(v)` | `c"..."`：0x20–0x7E 且不是 `"` / `\` 的字节原样，其余写 `\XX`（两位大写十六进制），NUL 就是 `\00` |
| `Aggregate(elems)` | 按 `Const.ty` 指着的源码类型展开：数组 `[<elem ty> <lit>, ...]`、struct `{ <field ty> <lit>, ... }`；当前 lowering 未构造，实现时按形状补全 |

**例：`max` 的两趟编号**（函数体见 §2.3.5 例 0）：

| 值 | 来自 | 编号 |
|---|---|---|
| `a` / `b` | `f.params[0]` / `[1]` | `%0` / `%1` |
| a 槽 / b 槽 / if 值槽 | entry 的三条 `Alloca` | `%2` / `%3` / `%4` |
| load a / load b / icmp | entry | `%5` / `%6` / `%7` |
| load a | `bb1` | `%8` |
| load b | `bb2` | `%9` |
| load 槽 | `bb3` | `%10` |

两条 `store` 没有结果，不占编号；三个块标签分别是 `bb1` / `bb2` / `bb3`。§2.3.5 例 0 里那串 `%0…%10` 就是这张表走出来的。

### 2.3 运行机制

#### 2.3.1 sema：一趟走完 AST

**sema 的产物是表，不是树**（§1.2.3）——整个 sema 就是"**走一遍 AST，把该填的格子填上，同时把不该通过的程序拒掉**"。`check(&Ast, &[u8]) -> Result<Checked, SemError>` 里那条路走五步（第 2 步自己再分三个子趟，所以一共七个入口函数），**顺序不能换**：

| # | 入口函数 | 做什么 | 写什么 | 前置 |
|---|---|---|---|---|
| 1 | `declare_protected_names` | 保护名预填根作用域（各自那张表） | 根 `types` / `values` | — |
| 2a | `declare_items` | 扫 `ast.root`：顶层 item 进根作用域 + **重名检查**；`struct` 顺手**造壳**；`impl` 什么都不做 | 根 `types` / `values`；`struct_items`；`TyArena` 里的空壳 | 第 1 步 |
| 2b | `declare_impls` | 扫 `ast.root` 挑出 `impl`：解析目标类型，把关联项的**名字**写进 `assoc` | `assoc` | 2a **全部**走完 |
| 2c | `check_consts` | 扫 `ast.root`：**求常量值**，每个 `const` 项（顶层 + 关联）都求一遍，再跟它声明的类型比对 | `tables.const_values` / `const_color` | 2a（顶层名字）、2b（`assoc`——`Self::N` / `Config::N` 要用） |
| 3 | `finish_structs` | 填每张 struct 的**字段表**（顺带查字段重名，以及"每个声明了的 derive × 每个字段"的能力检查） | `StructDef.fields` | 第 2 步**全部**走完 |
| 4 | `check_fn_sigs` → `check_crate` → `check_fn` / `check_block` / `check_stmt` / `check_expr` | 先一趟把**每个**函数的签名（含接收者、含 `Self` 的替换）解析进 `fn_sig`，再走函数体（表达式、语句、块）。**`check_crate` 是走体那一趟的分发器**：扫 `ast.root` 把顶层的 `Fn` 与每个 `Impl` 里的 `Fn` 挑出来、判 entry 四条，再逐个交给 `check_fn` | `tables.fn_sig`；`tables.exprs`（每行 `res` / `ty_id` / `coercion` / `cat` / `diverges`）、`tables.let_tys`：定型与 place 判定的结论全在这里，各项的判定规则见 [`spec-mapping.md`](spec-mapping.md) §7 | 2a / 2b（名字齐）、2c（常量值齐）、3（字段表齐） |
| 5 | `check_layouts` | **每个** `TyId` 算一遍布局（`struct` 的 `offsets` 也在这趟落，布局环就在里面报）。**收尾**：函数体里的 `&T` / `[T; N]` 是第 4 步才第一次 `intern` 出来的 | `TyArena.layouts` / `StructDef.offsets` / `visiting` | 第 4 步（**所有**会 `intern` 类型的阶段都走完） |

**第 1 / 2 步：让所有名字落地。** 第 2 步的三个子趟**都扫 `ast.root`、各自按 `kind` 过滤**，顺序定死（2a → 2b → 2c）：2a 收顶层名字（`struct` 顺手造壳、`impl` 什么都不做）；2b 解析每个 `impl` 的目标类型（**必须落在某个 struct 上**）、把关联项的**名字**写进 `assoc`（目标类型名是 2a 写进根 `types` 的 ⇒ 必须等 2a）；2c 把**每一个** `const` 项求一遍值并与声明的类型比对——**不管有没有人引用过它**（`const A: i32 = true;` 谁也没用也已经是非法程序）。2c 夹在这里的理由：`[i32; 4]` 与 `[i32; (4usize)]` 必须是**同一个类型** ⇒ 数字必须在 `intern` **之前**求出来；而求值可能走 `assoc`（`Self::N`）⇒ 又不能早于 2b。⇒ **走完第 2 步，名字全齐；第 4 步只查不改。** **重名检查只在三处做**（顶层 item、关联项、struct 字段）；**`let` 是遮蔽**，直接覆盖当前作用域。

**第 3 步：字段表。** 按 `struct_items`（`StructId` ↔ `ItemId` 的桥）逐个 struct 解析字段类型、查字段重名（重名的 span 要在手上有 AST 时取）。

**第 4 步：函数签名与函数体。** 先一趟 `check_fn_sigs` 把**每个**函数的签名（含接收者、含 `Self` 的替换）解析进 `fn_sig`——**全部解析、不留懒加载**：签名里的 `Self` 只有这一趟有人替它回答"我属于谁"，而调用点可能在它前面声明。函数体的入口是 `check_crate`：顶层 `Fn` ⇒ 判 entry 四条（`main` 必须存在 / 无泛型参数 / 无值参数 / 返回 `()`；判据是**名字文本**等于 `main`，不走值命名空间）、`check_fn`；`Impl` ⇒ 设 `cur_self` 再对 `items` 里每个 `Fn` 调 `check_fn`。**必须查全部函数，不是只查可达的**（签名里的错没人调用也一样要报）。四层函数：`check_fn`（压一层装形参与 `self`——**接收者不是形参**，它由 `recv` 单独声明进作用域）→ `check_block`（进块压栈、按源码顺序 `check_stmt` 并聚合各语句的发散位——最后一条 `semi: false` 的表达式语句是尾；位 true ⇒ 块类型 `Never`，否则取尾类型 / `()`，**返回**给上层）→ `check_stmt`（`Empty` / `Let` / `Expr` 三个变体，返回 `(类型, 发散位)`；`Let` **先走 `init`、再发绑定**，所以 `let x = x;` 里的 `x` 不是正在声明的那个）→ `check_expr`。**带出一个新块**的 AST 节点只有五处（函数体、`Block`、`Loop`、`While` 体、`If.then_branch`），全是同一支 `ExprKind::Block`。

**第 5 步：布局收尾。** 对**每个** `TyId` 走一遍 `layout_of` 把布局填满——`struct` 的 `offsets` 也在这趟落，布局环就在这里报（§2.2.1 的三态 DFS）；其余（数组、引用、`Box`、`Vec`）本来就只有这趟会算。**它必须排在第 4 步之后**：函数体里的 `&T` / `[T; N]` 是那一步才第一次 `intern` 出来的，而 lowering 与后端读的 `size_of` / `align_of` 靠这趟填满 `layouts`（那两个入口的 `expect` 就是照这条写的）。

**`check_expr` 分内层与出口两层**：`check_expr_inner` 只算"这个表达式自己是什么类型"、**不写表**；出口按 `expected` 查 `coerce` 的允许清单，把**转换后**的类型与转换种类写进 `ExprInfo`、返回给父节点——**父节点用返回值、不读表**，`ty_id` 的写入点因此只有一处。**哪个位点给 `expected` 是一张封闭清单**（给多了就是假拒），见 [`spec-mapping.md`](spec-mapping.md) §7.3。

**发散（diverge）是 `ExprInfo.diverges` 上一位独立于类型的位**：true = 这个表达式的每条路径都不完成正常终止。它**只增不减**：`typed` 在写 `ty_id` 时顺带置位（类型是 `Never`，或出口 coercion 是 `Never`），组合表达式再由各自的臂把子节点的位 OR 进来。**判定从不回看 `ty_id`**：`!` ⇒ 位 true，位 true ⇏ `!`（`g(return 1)` 的 `ty_id` 是 `i32`、位是 true）。传播规则：

| 表达式 | 位 |
|---|---|
| 叶子 `Lit` / `Unit` / `Path` | 只有 `typed` 那一规则 |
| `Neg` `Not` `Cast` `Deref` `Ref` `Paren` | 内层 |
| `Array` / `ArrayRepeat` / `Struct` | 任一元素 / 字段 |
| `Assign` / `Binary`（非短路） | `lhs \|\| rhs` |
| `Binary`（`&&` `\|\|`） | 只看 `lhs`（右支可能不执行） |
| `Call` / `Method` | 被调者 / 接收者 `\|\|` 任一实参 |
| `Index` / `Field` | `recv \|\| index` / `recv` |
| `If` | 无 `else`：`cond`；有 `else`：`cond \|\| (then && else)` |
| `While` | 只看 `cond` |
| `Loop` | 无 `break` ⇒ true；否则每个 `break` 都带值且值的位为 true ⇒ true（裸 `break;` 是正常出口，不算） |
| `Block` | 非尾语句 `\|\|` 尾 |

**位怎么进类型**：`check_block` 的块类型 = `位 ? Never : 尾类型 / ()`（`block-expr.md:18-20`：尾决定类型，但每条路径都早退时块是 `!`）；非尾的块形语句只要"类型兼容 `()` **或**自己发散"就放过，用的是**该语句自己的位**、不是块已累积的位。`check_fn` 见函数体为 `Never` 就跳过返回类型比对。**`if` / `while` / `loop` 的类型规则不因位改变**：`while` 恒 `Unit`（`while true {}` 也是），`loop` 仍是 expected / LUB（`loop { break g(return 1) }` 位 true、类型却是 `g` 的声明返回类型）。**早退只改结果类型、不改检查流程**：`Never` 之后的语句照常查名字与类型。lowering 侧按"没有值"处理（`lower_value` 返回 `None`；函数尾是 `Never` 时以 `Unreachable` 收口，§2.3.2 三、五）。

**名字解析两个入口**：`resolve_type`（语法类型 → `TyId`，五种语法形态各一条；数组长度走常量求值）与 `resolve_value_path`（路径 → `ValueSym`，常量上下文与表达式**共用同一个函数**）；"这条路径够不够格当常量 / 当被调方"是**调用方的后置条件**。规则细则（命名空间、六个落点、段数、类型实参）见 [`spec-mapping.md`](spec-mapping.md) §7.7。

**要维护的状态只有两样**：作用域栈（**栈顶就是当前作用域**，`cur_scope()` 是个方法、不是字段）与循环栈 `Vec<LoopInfo>`（每层 `kind` / `expected` / `break_tys` 三个字段——`loop` 的类型由 break 值决定，收齐后算 LUB；`break` / `continue` 只在栈非空时合法）。⚠ 它与 lowering 的 `LoopCtx`（`cont` / `exit` / `result`）**故意不同名**：一个答"合不合法"、一个答"跳到哪个块"。

**错误**：`SemError { kind, span }` 是唯一出口，**第一个错误即返回**（不做恢复）。`SemErrorKind` 按规范给的**八类检查**分（name / type / mutability / capability / constant / layout / receiver / entry），外加一类**跳转目标**；每类具体查什么、对应哪些测试点，见 [`spec-mapping.md`](spec-mapping.md) §6.1。⚠ **不可达代码照查**（名字、类型、非 place 目标都报错），只有 place 可变性按 UB 放过。

#### 2.3.2 lowering：AST → IR

**一、怎么遍历：两趟扫 `ast.root` + 一套互相递归的 `lower_*`（前序、按源码顺序）。** 没有 visitor trait、没有表达式栈、也不先建第二棵树再翻译——AST 节点长什么样，就有一组同名函数按它的形状递归下去，**递归就是遍历**，`Module` 是递归途中被就地写满的。起点是扫**两趟** `ast.root`：

| 趟 | 做什么 | 产出 |
|---|---|---|
| 1 | 只**声明**：顶层 `Fn` 与每个 `Impl` 的 `items` 里的 `Fn` 各建一个 `Function` 壳（entry 块与形参 `Value` 就位） | `decls: ItemId → FuncId` |
| 2 | 才**降体**：同一套分派再走一遍，逐个 `lower_fn` | 每个函数的块与指令 |

**两趟是调用点逼出来的**：`Call` 的被调方是 `callee: FuncId`，而 `fn main() { helper(); }` 后面才写 `fn helper` 这种"先调用后声明"、以及互相递归，都要求**函数体还没降的时候名字就已经有 `FuncId`**。第二趟之后收尾：给源码 `main` 补 C 入口包装 `@main`（§2.2.3）。`Struct` / `Const` / `Impl` 自己不产代码——它们的结论在 `TyArena` / `Tables` 里，lowering 只查。

**从 `lower_crate` 到叶子一共六个入口**：两个驱动器（`lower_crate` / `lower_fn`）、遍历入口 `lower_stmt`、三个表达式入口（`lower_place` / `lower_value` / `lower_into`，见二）；块没有独立入口，由 `lower_value` 的 `Block` 臂处理。调用图只有这么深——`lower_crate`（两趟）→ `lower_fn` → `lower_stmt` / 表达式三入口 → 按变体递归到子表达式（逐格见五）；**每个入口的契约就是下面这张表，本节其余部分是它的展开**：

| 入口 | 签名 | 给什么 / 要什么 |
|---|---|---|
| `lower_crate` | `-> Module` | 扫两趟 `ast.root`，返回填满的 `Module` |
| `lower_fn` | `(item: ItemId) -> FuncId` | 降一个函数体：置 `f` / `cur`、给形参与接收者开槽、`lower_value(body)`、收函数尾 |
| （`Block` 臂） | 在 `lower_value_inner` 里 | 块的**值**（尾表达式的值）；块没有值 ⇒ `None`；空块直接 `None` |
| `lower_stmt` | `(s: StmtId) -> ()` | 只做副作用；`let` 的住所（`vars` 里那一项）在这一层落 |
| `lower_place` | `(e: ExprId) -> ValueId` | **一个地址**——指向 `exprs[e].ty_id` 那块内存的 `ptr`，**绝不 `load`** |
| `lower_value` | `(e: ExprId) -> Option<ValueId>` | **一个值**：标量是值本身、聚合是它的地址（二）；值不存在 ⇒ `None`——类型是 `()`，或**任何** `diverges` 为 true 的表达式（`!` 只是其中一类；`g(return 1)` 的 `i32` 也没有值） |
| `lower_into` | `(e: ExprId, dst: ValueId) -> ()` | **没有返回值**：把 `e` 的值写进 `dst` 那块内存——标量一条 `Store`、聚合一笔 `Memcpy`。**前置：`dst` 是"地址已经算好、算它没有任何可观察效果"的指针**（编译器自己开的槽、传进来的 `sret`）——源码里写出来的 place **不**满足（求值顺序，见二、五 `Assign`） |
| 三个表达式入口的共同后置 | — | `cur` 可能已经变了，**递归之后现读**（纪律 2） |

⚠ **变体落在哪个入口，由"调用方要什么"定**——`Tables` 只说得出"这个节点是不是 place"，"要什么"由消费者定（实参位要值、字段 / 下标的基座要地址、`let` 的初值要写进那个槽），所以**同一个节点在不同位点可以走不同的入口**（`x` 在 `1 + x` 里走 `lower_value`、在 `&x` 里走 `lower_place`）：

| 要什么 | 走哪个 | 前置判断 |
|---|---|---|
| **地址** | `lower_place` | `cat == Place` ⇒ 就是那个地址（只可能来自 `Path`(Local) / `Deref` / `Field` / `Index`，以及照抄它们的 `Paren`）；`cat == Value` ⇒ 临时物化（二） |
| **值** | `lower_value` | `cat == Place` ⇒ 自己补一条 `Load`（聚合不补）；`cat == Value` ⇒ 这个变体自己算 |
| **写进一块已经在手的内存** | `lower_into` | **无家聚合**走近路、其余一律走默认臂（二） |

**无家聚合**：`kind ∈ { Struct, Array, ArrayRepeat, Call, Method }` **且类型是聚合**。这五个 kind 的聚合值**天生没有地址可当它的值**——字面量还没写进内存、调用要 `sret` 才有地方写——所以必须先有一块目的地才降得下去；其余聚合值（`p` / `p.x` / `a[i]` / 带值的 `if` / `Block`）本来就有家（二）。

**递归的边界**：每个变体都归三类之一（下表），而**每一层递归调用返回后，上一层只准假定三件事**——这是整个 lowering 唯一的纪律：

1. **拿到一个值**（`Some(ValueId)`），类型是 `exprs[e].ty_id`，且**它支配当前的落笔点**——新块一律是从当前块往后接出来的，**发射顺序就是支配顺序**，先降出来的值在后面永远还在（五里所有"先降 A、再降 B、最后落笔"的顺序都靠这条成立）。
2. **落笔点可能已经变了，甚至没了**：子表达式自己会建块、会封口（`return` / `break` 之后 `cur = None`）⇒ **`cur` 一律在递归之后现读**（`emit` 就是这么写的），**不许在递归之前把它存进局部变量**——这是这类 lowering 最典型的一个 bug（"写回旧块"）。
3. **`None` 读作"没有值可用"**，两种来源：类型是 `()`（本来就没有值），或 `exprs[e].diverges` 为 true（这条路径上不产值）——**分辨靠 `diverges`，不靠 `ty_id`**（`g(return 1)` 的类型是 `i32`）。拿到 `None` 就**不发本层剩下的指令**、把 `None` 往上传（`let x = return;` 就是这种用法；`lower_into` 同理——不写那笔，直接返回）。

| 类 | 变体 | 先要安排好的东西 |
|---|---|---|
| **A 直接转录**（12 个 + `Binary` 的非短路支） | 叶子 `Lit` / `Unit` / `Path` / `Paren`，直译 `Neg` / `Not` / `Cast` / `Ref` / `Deref` / `Field` / `Index` / `Assign` | **什么都不用**：降完子表达式、把返回值当操作数，在当前块补固定几条指令 |
| **B 先建块**（7 个 + `Binary` 的 `&&` `\|\|` 支） | `Block` / `If` / `While` / `Loop` / `Break` / `Continue` / `Return` | **块**（三）：`new_block` 建壳 → `goto` 过去 → `seal` / `close` 收口；其中产值的还要 entry 里一块**槽** |
| **C 先要地址 / 先要身份**（5 个） | `Struct` / `Array` / `ArrayRepeat`（要一块内存才降得下去）；`Call` / `Method`（要 `decls` 里或 `res` 里的那个被调方，聚合返回时还要一块 `sret` 槽） | **目的地地址**或**被调方**——聚合时这五个正好就是上面那个**无家聚合** |

⚠ 四个"要先想一下"的信号词：**要不要开槽**（值跨块汇合）、**要不要建块**（控制流）、**值是不是聚合**（没有值、只有地址——聚合的地址常常现成，见二）、**下游要的是地址还是值**（`&值`、值当接收者 / 基座 ⇒ 临时物化，见二）。前三个决定类，第四个只是当前块里多一条 `Store`（聚合是一条 `Memcpy`）。

两条与 sema 对照才看得出的性质：**sema 自底向上"传类型"，lowering 自顶向下"发指令、向上传值"**——每层要用的一切结论（类型、是不是 place、怎么转换）都在 `Tables` 里现查，不从子节点往回带；**发射顺序就是求值顺序**——Rx 的求值顺序是从左到右，而"往当前块 append 一条指令"天然保序 ⇒ 走完 AST，指令序列已经是执行的顺序，不需要任何调度。

**span 取法**：指令的 span 记的是"**哪段源码让这条指令存在**"（§2.2.2），不是"这条指令等于哪几个字节"——一条表达式可以发 0 / 1 / 多条指令，`p.x` 的 `Gep` 与 `Load` 顶着同一个 span 属正常。三条规则够用：**降谁取谁**（正在降的那个节点的 span）、**隐式的取它服务的那段**、**pass 新造的抄来源**（§2.3.3）。

| 发射点 | 取哪个 span |
|---|---|
| `let` 的 `Alloca` | 绑定名（变量在那儿声明） |
| 其余槽（跨块值、聚合临时家）的 `Alloca` | 需要它的那个表达式 |
| 表达式发出的指令（含 `Cast` 的 `Zext`、`Field` 的 `Gep`+`Load`） | 该表达式节点（`exprs[e].span`） |
| `let` 与赋值的 `Store` | 语句 span |
| 形参与接收者在 entry 的槽与 `Memcpy` | 函数 span（`ParamSig` 里没有 span，§2.2.1） |
| `Call` 前聚合实参的 `Memcpy` | 调用表达式（用户没写这条复制） |
| `new_block` | 产生这个块的语法构造（`if` 的支、循环体、函数体）；entry 取函数体 |
| `end_fn` 收尾的隐式 `ret` | 函数体 |
| `@main` 包装那几条 | 被包的 `__rx.main` 的**名字** span |
| pass 新造的块与指令 | 被替换 / 来源那条（内联抄调用点、mem2reg 的 φ 抄被替换的 `store`，§2.3.3） |

⚠ 与 §2.2.2 一致，**`Span` 恒有值**（字段不是 `Option<Span>`）⇒ 真的没有源码来源的就抄上表里最近的一段。**只许造合法区间**：空区间写 `Span { start, end: start }`；`end` 填 `0` 造出 `start > end` 是 bug——谁拿它切 `src[start..end]` 谁 panic。

走遍 AST 的那个东西是 `LowerCtx`；**每条规则都只做"显然正确"的转录**——一里那些"要先想一下"是**安排块与槽**，不是优化。

```rust
struct LowerCtx<'a> {
    ast:    &'a Ast,        // 只读：按 ExprId 取回节点本身
    src:    &'a [u8],       // 只读：名字文本只能从源码切（Name 里只有一个 Span）
    tables: &'a Tables,     // 只读：exprs[e] 的 ty_id / cat 是"是什么类型、是不是 place"的判据（§1.2.3）；
                            //       fn_sig（每个函数的签名）与 value_to_impl（方法属于哪个 struct）也住这里
    module: &'a mut Module, // ★ 唯一被写的地方：新函数、新块、新指令、新常量、新全局都往这里放
    f:      Option<FuncId>, // 正在降的函数（新块、新指令的归属）；第一趟只声明、不降体 ⇒ None
    cur:    Option<BlockId>,// 落笔点：下一条指令插哪；None = 已封口、现在没地方写（见三）
    vars:   HashMap<BindingId, ValueId>,   // 变量 → 它的住所：let 的住所是 entry 里那条 alloca
    loops:  Vec<LoopCtx>,                  // 循环栈：break / continue 该跳去哪个块
    decls:  HashMap<ItemId, FuncId>,       // 第一趟的产物：函数项 → 它的 FuncId（调用点靠它）
}

struct LoopCtx {
    cont:   BlockId,          // continue 的目标（while 是条件块、loop 是循环头）
    exit:   BlockId,          // break 的目标：循环之后那个块
    result: Option<ValueId>,  // 循环带结果类型时 break 的值存进的那个槽；while 恒为 None
}
```

`ast` / `src` / `tables` 是只读的 `&`、`module` 是唯一的 `&mut`（"谁改了 IR"永远只有一个答案）；`f` 是"在给哪个函数添指令"、`cur` 是"添进哪个块"——两件事，换块不动 `f`。**`f` 与 `cur` 都是 `Option`**：`cur = None` 读作"上一个块封口了、现在没地方写"（见三），`f = None` 只出现在第一趟；**`entry` 不占字段**——它恒等于 `module.funcs[f.unwrap()].blocks[0]`（§2.2.2），按 §2.2.1 那条"纯缓存标量不收、改成方法"的口径做成一个方法。**读变量的规则是一句话**：在 `vars` 里就 `load`；不在表里说明这个绑定零尺寸、没建槽（形参与接收者也进 `vars`）。

**借用规矩四条**（"接口到处是引用"的正解，都是 NLL 下的自然写法，不是技巧）：

1. **只读字段借的是 `'a` 数据、不是 `self`**：读一次 `self.ast` 就把 `&'a Ast` 拷出来了，此后 `match &self.ast.items[i].kind { … => self.lower_fn(…) }` 里的 `&mut self` 不冲突；`declare_fn` 里 `let sig = &self.tables.fn_sig[&item];` 之后照样能调 `&mut self` 的造值方法，同理——这个引用也指向 `'a` 数据。真撞上 `E0502` 再把它拷成局部变量（`FnSig: Clone`，一行）。
2. **`ctx` 自己持有的东西（`module`/`f`/`cur`/`vars`/`loops`/`decls`）借的是 `*self`**：要跨 `&mut self` 调用活着，就先拷出来（`let keys: Vec<_> = self.decls.keys().copied().collect();`），或者只读 `Copy` 载荷（`if let Some(&v) = self.vars.get(&b)`）。
3. **对 `module` 的写入一律走 `self.<方法>()`**：`lower_*` 里不出现 `self.module.` 的**写**，也不持有 `&mut` 切片或元素引用跨调用。**读**不受这条管，也不必绕：`tables` 住 `&'a Tables`、`module.tys` 只是对 `&'a mut Module` 的一次共享重借，两者在同一个表达式里同时出现编得过（借用检查器按字段、按 `(*self.module).<字段>` 路径分开算）——`mangle` 就是两边一起读的例子。
4. **唯一会撞 `E0502` 的形状**：从 `self` 借出来的引用**活过了**一次 `&mut self` 调用（`let r = &self.module.funcs[0]; self.pick(); r.to_string()`）。只当实参用掉（`self.begin_fn(r.to_string())`）不撞——接收者的 `&mut` 在实参算完之前只是"预留"（two-phase borrow）。**出路一致：把要留下的东西先变成自有的**（`String` / `Vec` / `Copy` 标量），别让引用跨调用。

**形参为什么天生就是 `Value`**（`ValueKind::Param` 存在的理由）：它**不是任何指令算出来的**——是调用方按调用约定放进来的，一进函数就已经是一个"有定义、有名字"的值。**落法统一走槽**：形参在源码里是 place（`&x` 要得到地址），所以接收者与形参一律在 entry 里 `Alloca` + 把 `Param` 值写进去——标量一条 `Store`，聚合则把传进来的 `ptr`（指向调用方实参）`Memcpy` 到自己这份；此后读它和读 `let` 绑定是同一条 `Load` 路径（mem2reg 再提升成 φ）。

**二、三个表达式入口：分工、以及为什么不是四个（或一个）。** 契约在一那张表里，这里只说**为什么是三个、不是一个 `lower_expr`**，以及三者之间那条环。

**要什么由调用方定 ⇒"要什么"就该在调用点上看得见。** 同一个节点在不同位点要的形状不同（`x` 在 `1 + x` 里要值、在 `&x` 里要地址、在 `x = 5` 里要"写进去"），而**每个位点事先就知道自己要哪一个**——三个入口于是是三个直接调用，没有一个位点需要"拿到结果再判断它是地址还是值"。合成一个 `lower_expr(e) -> ???` 的话：`???` 只能是"值 or 地址"的联合（外加"没有值"），于是**每个调用点都要现 match 一遍**把它拆回自己要的形状——这次 match 没有信息量，因为答案在调用之前就定了；25 个变体的三套降法也要塞进**同一个** match 的每个臂里（臂里再 match"要什么"），而今天是三个小函数各 match 自己那一撮 kind（5 / 19 / 5）。**取地址与取值的区别本来就不该是运行期的分支**：`lower_place` 的 `-> ValueId` 配上"它一定是 `ptr`"这条断言是编译期的类型，合成一个联合体就把它降级成一次运行期检查。

rustc 的 MIR builder 是同一个形状（`rustc_mir_build/src/builder/expr/` 下的 `as_place` / `as_operand` / `as_rvalue` / `as_temp` / `expr_into_dest`，外加类型检查阶段算好的 `Category`）——**按印象引用、没核对源码原文**。

⚠ **三个入口 + 一个共用核心：那条环在构造上不存在**。`lower_place` 对"值类别的表达式"开槽 + `lower_into`；`lower_value` 与 `lower_into` 遇到**无家聚合**时各自**只调一次 `lower_agg_at(e, dst)`**（就地降进一个已经在手的目的地）——递归只发生在 `lower_agg_at` 往子字段 / 子元素里走的那一跳。⇒ **`lower_value` 与 `lower_into` 之间不再互相调用**，"两处判据必须逐字一致"这条规矩随之作废：即便两边的 `is_homeless_agg` 判得不一样，后果也只是**多一块临时槽 + 一笔多搬的 `Memcpy`**（`lower_value` 现开临时家、`lower_into` 走默认臂），不是挂死。

**`PlaceMut` 那个载荷 lowering 不看**——它只分 place / value 两支，三态是 sema 用来拒负例的：`&x` = `lower_place(x)`（零指令）、`*r` = `lower_value(r)`、`&mut T → &T` 同为零指令（可变性只在 sema 那侧存在，运行期全是 `ptr`）。

**`coercion` 只有两种动作**（它记在**产出那个值的表达式自己**身上——`if` 的分支、数组元素、`break` 的值、接收者，`Identity` 从不进表）：`RefToInner { from }` ⇒ **沿类型链补若干条 `Load`**——`from` 是转换前的引用类型，`ExprInfo.ty_id` 是转换后的引用类型，从 `from.inner` 走到 `ty_id.inner`，每下一层一条 `Load`（与五的"解引用链"是同一件事，只是起点换成"一个值"）；`AutoRef` / `AutoRefMut` ⇒ 点号调用的接收者要的是 `&base`（`base` = 方法签名接收者类型的内层，也就是候选链走到的那一层）：接收者自己的类型就是 `base` ⇒ `lower_place` 取地址（接收者是值就走临时物化）；否则从 `lower_value(recv)` 出发逐层 `Load`，**停在 pointee == `base` 那一层**，别一路剥到底（`&mut Box<Counter>` 上调 `Box` 的 `clone`，要的是 box 槽地址而不是 `Counter` 的地址）。其余（`MutToShared` / `Never`）零指令。⇒ 补动作的地方是 **`lower_value` 的出口一处**，覆盖所有消费者；`lower_place` / `lower_into` 不碰它。⚠ 出口先查 `diverges`：发散节点在补 `RefToInner` 的 `Load` **之前**就返回 `None`（那个 `Load` 只会读占位地址，没有意义）。

**聚合没有值、只有地址**：`Value.ty` 里不许有聚合（不变式 3），所以聚合类型的表达式降出来的是**一个 `ptr`**——本来就有家的（`p` / `p.x` / `a[i]`；带值的 `if` / `Block` 的家就是它们自己那块汇合槽，三）就是那个家；**无家聚合**（一）的家则要现开一块临时槽（字面量就地写进去、调用走 `sret` 写进去）。⇒ **`lower_value` 对聚合不补 `Load`**，消费者拿到地址后自己决定是 `memcpy` 搬走还是接着往下用。

`lower_into` 是**无家聚合**的一条近路：**它的默认臂就是 `lower_value` + 一条复制指令**（标量 `Store`、聚合 `Memcpy`），只有无家聚合才绕开默认臂、**直接降进目的地**——字面量就地写、调用改传 `sret`——省掉"先造进临时槽、再整块搬过去"那一次 `memcpy`。**是近路不是规则**：退化成默认臂必须同样正确。用它时目的地一律是**编译器自己开的槽**（`let` 的槽、字段 / 元素初值的位置、汇合槽、`sret` 返回槽、临时物化的槽）——这正是它那条前置条件。⚠ **源码里写出来的目的地不走它**：`a[i] = v` 的求值顺序是"右值 → 目的地地址 → 存"（`expressions.md` 的求值顺序表），提前算地址就改了顺序 ⇒ `Assign` 自己按那个次序调 `lower_value` + `lower_place`（五）。

**临时物化**（`expressions.md` §Temporary places）。`cat == Value` 而下游要一块**地址**时——字段 / 下标的基座、点号调用的接收者、`&T` `&mut T` 的操作数、赋值的目的地——全走同一条：把值**求一次**，标量 `temp_slot` 开槽 + `lower_into(e, 槽)`，然后一律用**槽的地址**。**只有标量真要开槽**：聚合的值本来就是一个地址（上一段）⇒ 地址现成、零额外指令（`Vec::<i32>::new().push(5)` 的接收者是聚合值 ⇒ 就是把它的槽地址交出去）。⚠ **"求一次"是硬要求**（`make_array(30)[0] = mark(11)` 里 `make_array` 只调一次、副作用只发生一次）——地址从物化这一步拿，**别把子表达式降两遍**。槽开在 entry ⇒ 活到函数尾：规范明确允许"把临时存储留到函数返回"（`expressions.md` 的 Temporary lifetime 段），所以 `let r = &mut make_array()[0]; *r = 99;` 这种跨语句借用天然成立，**不需要任何生命周期机械**。

**值要跨块汇合就过槽**：带值的 `if`、`loop` 的 `break` 值、短路 `&&` `||` 都产出一个"从某条支路来的值"，而 lowering **不造 φ**（那是 mem2reg 的活，§2.3.3）⇒ 一律在 entry 开一个槽，各支路 `store` 进去、汇合后 `load` 出来（聚合则槽的地址本身就是值）。**用槽不需要任何分析就一定对**，mem2reg 紧接着会把这个槽也一并提升掉；完整走查见例 0 的 `max`（§2.3.5）。

**变量在 IR 里长什么样**：一个绑定 = **entry 里一条 `Alloca`（它的家）+ 读 / 写各一条 `Load` / `Store`**。三件事要分开看：

- **开槽恒在 entry，且只开一次**：`let` 写在函数中间也好、写在循环体里也好，槽都在 `blocks[0]`（不变式 5，§2.3.4）。两个理由：`alloca` 的语义是"**再**要一块栈"，写在循环体里就每轮再要一块（循环一百万次 ⇒ 一百万个槽，而那些被取过地址的槽 mem2reg 提不掉）；而后端要靠"entry 里的 `alloca` 就是全部"在**序言里一次算好栈帧**。⇒ **`let` 那一行只落一笔 `Store`**，槽是"给将来的每一轮"用的——这也是 `emit_in` 唯一的用处（`let` 正降到函数中间，它的家却在 entry；能往收口的块里补，靠的是 §2.2.2 把 `insts` 与 `term` 分成两个字段）。**代价**是栈帧按"**所有**绑定之和"算（`if` 里那个槽即便那个分支不执行也占着），不等于"最深路径之和"——多出来的由 mem2reg 收回：地址没被取走的标量槽全消掉，留下的只有取过地址的、以及聚合槽（与 `-O0` 的 clang 同理）。要再省是**槽下沉 / 栈槽着色**那个优化的事，不是 lowering 的策略（[`arch-phase2.md`](arch-phase2.md) #66）。
- **读写不在 entry**：`Load` / `Store` 发在**当前落笔点**（`emit`），循环体里的那句 `store` 每轮执行一次、槽还是同一个。
- **`vars` 只回答"哪个绑定住哪儿"**：`BindingId → Alloca` 的结果；`Load` / `Store` 的 `ptr` 就是它。

⚠ **`vars` 的键必须是 sema 给出的"绑定身份"（`BindingId`），绝不能是名字**：`let x = 1; let x = 2;` 是**两个**不同的绑定、**两条** `alloca`；而循环体里的 `let` 只有**一条** `alloca`（那句 `store` 每轮执行一次，槽是同一个）。"哪一处 `let` 是哪一个绑定"是 `tables.exprs[e].res` 的回答范围（§1.2.3）。

**三、块怎么切：一个落笔点 `cur` + 一条封口规则。** 基本块的定义（§0.2：从第一条进来就一路走到底、末尾一条跳转）**是按执行定义的、不是按语法定义的** ⇒ 它没法按语法切：`while` 的体、`if` 的两支这些"语法上的一个块"，里面只要出现嵌套控制流就早不止一个基本块了（`while c { if x { continue; } f(); }` 的体里有条件跳、`continue`、回边，加上循环自己的条件块与出口块，一共五块）。lowering 反过来做——**不切块，只维护"现在往哪儿写"**：

- `emit` 往 `cur` 上 append；**`cur` 一挪，块就换了** ⇒ 块边界 = 落笔点挪过的痕迹，与语法无关；块不是"一段代码"，是**两个落笔点之间那段发射**。
- **终结一个块 = 封口**：写完终结指令后 `cur = None`。
- 已经封口的块没人能再往里写——`emit` 只在 `cur` 是 `None` 时现开一个不可达块（下面第 2 类）。

块边界只有三种来源：

| # | 什么时候 | 动作 |
|---|---|---|
| 1 | 控制流构造 | `if` / `while` / `loop` / 短路 `&&` `\|\|` 进来时先 `new_block` 把要用的块建壳，再 `goto` 过去 |
| 2 | 封口之后还要继续降 | `break` / `continue` / `return` 之后还有语句 ⇒ `cur` 停在 `None`；下一次 `emit` 现开一个**不可达块**装剩下的代码（语义阶段照样检查过它们，所以照样要降；这个块的终结指令最后留 `Unreachable`） |
| 3 | 落下边 / 回边 | 循环体降完要跳回条件块、`if` 两支降完要跳去 join |

⚠ **第 3 类挂在"降完之后 `cur` 所在的那个块"上，而且只在它还开着的时候才挂**：`while c { break; }` 的体降完时已经封口了，再补一条回边，轻则写出一个到不了的块号，重则**把 `break` 的终结指令覆盖掉**。所以"封口"与"收口"是两个动作：

```
seal(term)    // 断言当前块没封口：写上终结指令，然后 cur = None
close(term)   // 没封口才 seal —— 落下边 / 回边一律用它
```

⇒ `while` 的收尾**不是** `finish_block(body_bb, Br(cond_bb))`（体里一出现控制流，`body_bb` 就早封口了），而是 `close(Br(cond_bb))`——**这一行就是整个"块怎么切"的答案**：

```rust
// `while cond { body }`——进来时 cur 是"循环之前"那块
let cond_bb = self.new_block();
let body_bb = self.new_block();
let end_bb  = self.new_block();
self.close(Terminator::Br(cond_bb));      // 前驱收口：此时 cond_bb 的 id 已经拿到（这条边也用 close，见下）
self.goto(cond_bb);
let c = self.lower_value(cond).unwrap();  // 条件（bool）在 cond 块里降
self.close(Terminator::CondBr { cond: c, then_bb: body_bb, else_bb: end_bb });
self.loops.push(LoopCtx { cont: cond_bb, exit: end_bb, result: None });
self.goto(body_bb);
self.lower_value(body);                   // ★ 体里可以再分块、可以 break / continue
self.close(Terminator::Br(cond_bb));      // 回边：挂在"体降完时所在的块"上，且只在还开着时挂
self.loops.pop();
self.goto(end_bb);                        // 循环之后从这里接着降
```

⚠ **构造入口那条边也用 `close`**：`fn f() { return; while c { g(); } }` 里整个循环落在不可达代码里、`cur` 是 `None` ⇒ 挂不上边、也不该挂——那两处 `close` 都无块可收，循环块于是**没有任何前驱**（§2.3.3 的清理把它整片删掉）。**实现里所有终结指令都走 `close`**——连条件降完那一刻也不保证有块：`if { return 1; true } {}` 的条件末尾就是死代码。`seal` 只作为 `close` 的原语存在。

`loop { body }` 与它只差一处：**没有条件块**——前驱与 `continue` 都直接跳体块（`cont` 就是体块自己），`result` 换成"循环带值"时那个槽。`if` 是同一个形状：建 then / else / join 三壳、`goto(then)`、降体、`close(Br(join))`、`goto(else)`、降体、`close(Br(join))`、`goto(join)`；**没有 `else` 时 else 边直接指向 join**（不必建空块）。

**一个表达式内部也会切块**（短路 `&&`）：`a && b` 的值只能来自两支之一，而两支在不同的块里。`||` 是同一个形状：**只对调 `CondBr` 的两个后继**（槽里先落的都是 `l`，短路时它就是答案）：

```rust
// `a && b`（bool）——一个表达式内部切出三个块
let slot = self.temp_slot(self.bool_ty);          // entry 里一块槽
let l = self.lower_value(a).unwrap();             // ① 在当前块里降 a（a 自己也可能切块）
let rhs_bb = self.new_block();
let end_bb = self.new_block();
self.emit_void(Store { ptr: slot, val: l });      // ② 先按"a 是假"落笔：这条路上 a 就是答案
self.close(CondBr { cond: l, then_bb: rhs_bb, else_bb: end_bb });
self.goto(rhs_bb);
let r = self.lower_value(b).unwrap();             // ③ b 可能自己又是短路（递归下去）
self.emit_void(Store { ptr: slot, val: r });      // ④ 真这条路上把 ② 那笔覆盖掉
self.close(Br(end_bb));
self.goto(end_bb);
self.emit(Load { ptr: slot }, self.bool_ty)       // ⑤ 表达式的值 = 汇合块里的一次 load
```

**封口之后 `cur` 指着的块是"没人跳进来的块"**——`if` 两支都 `return` 的函数是最容易写错的一格：

```rust,ignore
fn f(c: bool) -> i32 { if c { return 1; } else { return 2; } }
```

| # | 走到哪 | 做什么 | 走完 `cur` |
|---|---|---|---|
| 1 | 条件 | `c` 是不可变标量形参 ⇒ 直接当操作数、零指令；建 then / else / join 三壳 | entry |
| 2 | 收口 | `close(CondBr { c, then, else })`；`goto(then)` | then |
| 3 | then | 体是 `{ return 1; }` ⇒ 一条 `close(Ret(Some(1)))` ⇒ **封口**；体降完那句 `close(Br(join))` **无块可收**（这正是 `close` 存在的理由） | **None** |
| 4 | else | 同理 ⇒ `close(Ret(Some(2)))`；两支都降完，`goto(join)` | join（空的） |
| 5 | 函数尾 | 尾表达式的类型是 `!`（sema 给的 `ty_id`）⇒ **不发 `ret`**，把 join 的终结指令留成 `Unreachable` | join |

```llvm
define internal i32 @__rx.f(i1 %0) {
entry:
  br i1 %0, label %then, label %else
then:
  ret i32 1
else:
  ret i32 2
join:
  unreachable
}
```

⚠ 第 5 步的判据是**类型**（函数尾是 `!`），不是"看看 `cur` 是不是空"——`join` 明明是个好端端的块，只是没人跳进来。这种**没有前驱的块**留在 IR 里是合法的，mem2reg 之前有一个删不可达块的小 pass 收掉它们（§2.3.3）。

**四、构造 IR 的入口**：lowering 不直接 push 那几个 `Vec`，一律经 `LowerCtx` 上这几个薄动作（它们包着 `Module` 的 push）；每个动作顺带维持一条 §2.3.4 的不变式。**分三层看，就不是一张平铺的清单**——层与层的调用方向是单向的：遍历层里调用落笔层与造实体层，反过来从不。

*（1）遍历层——跟着 AST 形状走*

| 动作 | 签名 | 做什么 |
|---|---|---|
| `begin_fn` | `(&mut self, name: String, sig: &FnSig, span: Span) -> FuncId` | 建 `Function`（`Internal`，`sig.ret`，`span` 取**函数名**那一处，§2.3.2 的 span 表）+ entry 壳 + 形参 `Value`（聚合返回时 sret 占 `params[0]`）；**不碰 `f`/`cur`/`vars`**。它转调 `start_function` |
| `start_function` / `begin_raw_fn` | `(name, ret: IrTy, sret: Option<TyId>, param_tys: &[IrTy], linkage, var_args, span, with_entry) -> FuncId` | 函数壳的唯一构造点：**sret 先入 `params[0]`**，其余形参下标顺移；`Param.index` 与最终位置一致 |
| `declare_fn` | `(&mut self, item: ItemId) -> FuncId` | 第一趟：铸名（`__rx.f` / `__rx.Point.sum`）+ 查 `fn_sig` + `begin_fn` + 记进 `decls`——分派处只调这一个，`decls` 不会漏记 |
| `wrap_c_main` | `(&mut self, src_main: FuncId) -> FuncId` | 收尾：`begin_raw_fn("main", IrTy::I32, None, &[], Linkage::External, …)`，体是 `call void @__rx.main()` + `ret i32 0`（§2.2.3、§2.3.5 例 A） |
| `lower_fn` | `(&mut self, item: ItemId) -> FuncId` | 第二趟：置 `f`/`cur`（后者指向 entry）、给接收者与形参（零尺寸除外）在 entry 开槽并绑进 `vars`、体交给 `lower_value`、最后收函数尾 |
| `end_fn` | `(&mut self, ret_ty: TyId, tail: Option<ValueId>, span: Span)` | 第二趟的函数尾，`cur` 还开着才收口：`!` ⇒ 什么都不发（留 `Unreachable`）；聚合返回 ⇒ 尾值已经是一个地址（二）⇒ 一条 `Memcpy` 进 `params[0]`、再 `Ret(None)`；`()`/0 字节 ⇒ `Ret(None)`；否则 `Ret(tail)`。**收的是源码返回类型**：`!` 与 `()` 在这里是两回事（发不发 `ret` 不同），而 `IrTy` 把它们都拼成 `Void`（§2.2.1） |

*（2）落笔层——往当前块写一条指令*

| 动作 | 签名 | 做什么 |
|---|---|---|
| `emit` | `(&mut self, kind: InstKind, ty: IrTy, span: Span) -> ValueId` | 有结果的指令：append 到 `cur`（已封口就先现开一个不可达块）+ push `Value { ty }` + 两头互指，返回新 `ValueId`。**结果的类型由调用点给**（`IrTy`，§2.2.1）——`Load` / `Icmp` / `Call` 现推推不出来 |
| `emit_void` | `(&mut self, kind: InstKind, span: Span)` | 无结果的指令（`Store` / `Memcpy` / 返回 `void` 的 `Call`） |
| `emit_in` | `(&mut self, b: BlockId, kind, ty: IrTy, span) -> ValueId` | 发进**指定块**——唯一的用处是 entry 里的 `alloca`（`let` 写在函数中间，它的家却在 entry） |
| `new_block` | `(&mut self, span: Span) -> BlockId` | push 一个 `term: Unreachable` 的空块，**只建壳、不动 `cur`** |
| `seal` / `close` / `goto` | 见上（三） | 封口 / 收口 / 换落笔点——`seal` 写终结指令并清空 `cur`，`close` 只在 `cur` 还开着时 `seal`；`cur()` 在 `cur` 为 `None` 时现开一个不可达块（§2.2.2） |
| `temp_slot` | `(&mut self, ty: TyId, span: Span) -> ValueId` | entry 里一条 `alloca`：跨块值的槽、聚合的临时家（二、三）。**收源码类型、给 `IrTy::Ptr(ty)` 的值**：开多大要 `TyId`，槽的地址是 `ptr` |

*（3）造实体层——不发指令，往 arena 里放东西*

| 动作 | 签名 | 做什么 |
|---|---|---|
| `const_int` / `const_null` | `(&mut self, v: i64, ty: IrTy) -> ValueId` / `(&mut self, ty: IrTy) -> ValueId` | 常量池里推一条 `ConstKind::Int` / `Null`，并直接给出可当操作数的 `ValueKind::Const` 值；**收的是 IR 类型**——`I1` 与 `I32` 的区别正是 `const N: bool = true` 与 `const N: i32 = true` 的区别。`Null` 的 `ty` 必须是 `Ptr(_)` |
| `global_str` | `(&mut self, name: String, bytes: Vec<u8>) -> ValueId` | 私有全局（`@.fmt_int` 这类格式串），`Linkage::Private`；字节序列成为一条 `ConstKind::Bytes`，`Global.ty` = `IrTy::Bytes(N)`；返回它作为裸 `ptr` 操作数的值（`Ptr(unit)`） |
| `declare` | `(&mut self, name: String, ret: IrTy, params: &[IrTy], var_args: bool, span: Span) -> FuncId` | `blocks` 为空的 `Function`（`printf` 这类外部符号；`var_args` 记在 `Function` 上） |

**`undef` 连变体都不留**：`let` 必须有初值（`StmtKind::Let` 的 `init` 不是 `Option`）、没有别处会要一个"无关紧要的值"，而未初始化数据的读取被规范排除（`references.md` 的 Excluded reference executions）⇒ `ValueKind` / `ConstKind` 里都没有这一支。真需要时（比如某个"值无所谓"的位点）加一个变体是一行，那时会有真实用例、也有测试点叫得住。

**已经收口的块还能往里补指令**：`BasicBlock.insts` 与它的 `term` 是两个字段（§2.2.2）⇒ 往 `entry` 追加一条 `alloca` 不碰它的终结指令，哪怕 entry 早就收口了（这正是把终结指令独立成字段换来的好处）。

**`new_block` 只建壳、不切 `cur`，顺序因此固定**：先拿到后继块的 id，才能把当前块的终结指令写出来（`Br(cond_bb)` 要点名一个还没有内容的块 ⇒ 块必须能"先建壳、后填实"）。

**五、每个节点怎么降**（一里那三类的逐格展开）：

**语句与项**（不落在表达式三入口上的那些）：

| AST | 降成 |
|---|---|
| 形参 | 直接是 `Value`（`ValueKind::Param`），**不是槽** |
| `StmtKind::Empty` | 什么都不发 |
| `StmtKind::Let` | **entry 块**一条 `Alloca`（类型 = `let_tys[stmt]`、大小与对齐查 §2.2.1），`BindingId → 槽地址` 写进 `vars`，再 `lower_into(init, 槽)`（标量一条 `Store`、聚合一笔 `Memcpy`；**无家聚合**直接降进这个槽、不走临时槽）。⚠ 初值是 `!` ⇒ 这笔写**不发**（一·3）；**0 字节类型（`()`）连 `Alloca` 都不发**；`mut` 在 lowering 里不留任何痕迹（可变性只在 sema 那侧）。⚠ **`vars` 是平表、键是 `BindingId` ⇒ 遮蔽完全不用管**：`let x = x + 1;` 里那个 `x` 被 sema 解析成**外层**绑定，查表自然拿到外层的槽——**不需要作用域栈、也从不弹出** |
| `StmtKind::Expr` | `lower_value(expr)` 把结果丢掉（`semi` 只影响"是不是块尾"、不影响降法） |
| `ItemKind::Struct` / `Const` / `Impl` | 自己不产代码——结论在 `TyArena` / `Tables` 里，lowering 只查 |
| `ItemKind::Fn` | 两趟：第一趟 `declare_fn`（建 `Function` + entry 壳 + 形参 `Value`，**不碰 `f`/`cur`/`vars`**）、第二趟 `lower_fn`（置 `f`/`cur`、给接收者与形参（零尺寸除外）开槽并绑进 `vars`、体交给 `lower_value`、收函数尾） |

**表达式 25 个变体**，按"先要安排什么"分三张表（类的定义见一）：

*A 直接转录*——降完子表达式，在当前块补固定几条指令：

| 变体 | 入口 | 降成什么（子节点用哪个入口降） |
|---|---|---|
| `Lit`（整数 / `bool`） | value | 常量池里一条 `Const`（类型取 `exprs[e].ty_id`、**值取 AST 节点上的 `value`**——parser 已算好，§2.2.1 模板 2）；**零指令** |
| `Unit` | value | `None`（0 字节，没有值）；**零指令** |
| `Path` | place 或 value | 按 `res` 三种：`Local` ⇒ **先看类型**：0 字节 ⇒ `None`（那种 `let` 没有槽，别去 `vars` 里瞎找）；否则查 `vars`——在里面就 `Load`（**那是内存形态**，§2.3 开头：`alloca` 的地址是一个 SSA 值、每条 `load` 的结果又是一个，所以这不违反 SSA；mem2reg 之后再改成"直接使用那个 SSA 名"，§2.3.5 例 0），不在表里就是那个形参 `Value`（形参天生是值，读它零指令）；`Const` ⇒ 内联成常量（`const_values`）；`Fn` / `Builtin` ⇒ 只在被调位置有意义（当值用是 UB，正例里不出现） |
| `Paren(e)` | 照抄 | 转发给同一个入口，**零指令**（它只传播 `cat`，不改 IR） |
| `Neg` / `Not` | value | 子 `lower_value` ⇒ 一条 `Un`。⚠ 一元 `-` / `!` 收**一层共享 `&`**（`-&mut a` 不收，sema 已挡），而**剥这一层的是运算、不是取值**（`operator-expr.md`：*the scalar load needed by the operation occurs when that operation is performed*）⇒ 操作数类型是 `&T` 时**再补一条 `Load`**：`lower_value` 给的是那个 `ptr`（引用值），不是被指的标量 |
| `Binary`（算术 / 位 / 移位 / 比较） | value | 两侧 `lower_value` ⇒ 一条 `Bin` / `Icmp`。`/` `%` 按 `ty_id` 有没有符号选 `SDiv`/`UDiv`、`>>` 选 `AShr`/`LShr`；序比较同样按操作数选 `Slt…` / `Ult…`，**`bool` 必须走无符号**（LLVM 的有符号 `i1` 把 `true` 当 -1，`icmp slt i1 false, true` 会被折成假）。⚠ **引用操作数同样由运算自己剥**：算术 / 位 / 移位只收**一层共享 `&`** ⇒ 补一条 `Load`；序比较收**任意层**（逐层可变性一致）⇒ **每层一条 `Load`**，比的是目标值、不是地址。⚠ **`==` / `!=` 的操作数是聚合时不是一条 `Icmp`** ⇒ 走结构相等那一族（下面 ⚠）。⚠ **移位量要先掩码**（多一条 `And 31`）：`3i32 << 33u32` 的答案是 **6**（`operator-expr.md`：*shift amounts are masked to their least significant 5 bits*，且"对常量折叠后的普通表达式同样成立"——正例 `codegen/shifts/` 专测这个）——**没掩码的 `shl i32 3, 33` 在 LLVM 里是 poison**，clang 直接把它折成垃圾 |
| `Cast` | value | 子 `lower_value`。⚠ **操作数是 `bool` ⇒ 一条 `Zext`**（`false`/`true` → 0/1 是零扩展）；其余（四种 32 位整数互转）**零指令**。`as` 不在 `coercion` 里，就在这一臂现判 |
| `Ref { mutable, inner }` | value | `lower_place(inner)`——inner 是 place ⇒ **零指令**（`&T` 与 `&mut T` 运行期是同一个 `ptr`；`coercion` 是 `MutToShared` 时同样零指令）；**inner 是值 ⇒ 临时物化**（一条 `Store`：`let p = &mut 20;` 正例里有；与点号调用接收者那一处是同一个动作，见二） |
| `Deref(e)` | place | `lower_value(e)`——引用 / `Box` 的值就是一个 `ptr`，本层不额外发指令（链上那几条 `Load` 见下） |
| `Field { recv, name }` | place | 沿解引用链走到那个 struct，再一条 `Gep`（字段下标 = `struct_def(sid).fields` 里的位置） |
| `Index { recv, index }` | place | 沿解引用链走到数组 / `Vec`：数组的基址就是元素基址；`Vec` 先从头部 `Gep(字段 0)` + `Load` 取出数据指针。下标 `lower_value`，再一条 `Gep(elem_ty, base, index)` |
| `Assign`（`=`） | value（`()`） | **右值 → 目标地址 → 存**：`lower_value(rhs)`、再 `lower_place(lhs)`、最后一条 `Store`（`expressions.md` 的求值顺序表就是这个次序，**不是先算地址**）；聚合右侧改走 `Memcpy`。⚠ **这一格不用 `lower_into` 近路**：它的目的地是源码写出来的 place，而近路要求目的地先算好（二） |
| `Assign`（复合） | value（`()`） | **右操作数 → 目标地址 → 读改写**：`lower_value(rhs)` → `lower_place(lhs)` → `Load` → 一条 `Bin` → `Store`。⚠ **`lhs` 只降一次**（下标若降两遍就是算两遍、副作用也跑两遍）；移位的两侧允许异型，opcode 同样按 `ty_id` 选、**量同样要先掩码**；右侧是 `&T` 时同样由运算补一条 `Load`（见上一行 `Binary`） |

**解引用链**（`Deref` / `Field` / `Index` 共用的那一步）：引用与 `Box` 的值**就是**它指向的地址 ⇒ 整条链只有"从槽里读出来"那一下要 `Load`——先 `lower_value(recv)` 拿基座（是个 place ⇒ 一条 `Load` 把指针读出来；聚合 place ⇒ 它的地址本身就是基座；已经是指针的值 ⇒ 零指令），此后**每再往下一层引用 / `Box` 补一条 `Load`**，直到类型落在目标上。`Vec` 不在链上（`heap.md`：`Vec` 没有内置解引用）⇒ 它只有"头部取出数据指针"那一步。**字段 / 下标的基座从不真开槽**：结构体 / 数组 / `Vec` 的值就是它的槽地址、引用 / `Box` 的值就是它指向的地址（`make_record(50).data[0]` 两步都现成）。

*B 先建块*——进来先建壳、最后收口（三）：

| 变体 | 入口 | 降成什么 |
|---|---|---|
| `Block` | 照抄尾表达式的 `cat` | 逐条 `lower_stmt`；**尾表达式的值用返回值交给上层**（`Option<ValueId>`，见二）。块尾 = 最后一条 `semi: false` 的表达式语句（§1.3.5），它的 `lower_value` 给 `Some` 就是块的值，否则这个块没有值 |
| `If` | value | 三壳 + 两支 + join（三）。**有值 ⇒ entry 里开一块槽**，各支 `lower_into(尾, 槽)`、标量在 join 里 `Load` 出来；聚合时槽的地址本身就是值（二） |
| `While` | value（`()`） | 条件块 / 体块 / 出口块（三） |
| `Loop` | value | 没有条件块：前驱与 `continue` 都跳体块；带值 ⇒ `LoopCtx.result` 那块槽，各 `break` 写它 |
| `Break(e)` | value（`!`） | 有值 ⇒ `lower_into(e, result 槽)`（`LoopCtx.result`）；`close(Br(loops.last().exit))`；返回 `None` |
| `Continue` | value（`!`） | `close(Br(loops.last().cont))`；返回 `None` |
| `Return(e)` | value（`!`） | 标量返回 ⇒ `lower_value(e)` + `Ret(Some(..))`；**聚合返回 ⇒ `lower_into(e, params[0])` 再 `Ret(None)`**（那个槽是调用方给的目的地，二）；`e` 是 `!` 时没有值可返，非 void 函数以 `Unreachable` 收口；返回 `None` |
| `Binary`（`&&` / `\|\|`） | value | 三个块 + 一个过槽的值（三）：`&&` 的两支对调、两笔 `Store` 的值对调即为 `\|\|` |
| `break` / `continue` / `return` 之后的语句 | — | 落进现开的**不可达块**（三·第 2 类）。**不可达代码照样要降**——语义阶段照样检查它 |

*C 先要地址 / 先要身份*：

| 变体 | 入口 | 降成什么 |
|---|---|---|
| `Struct { path, fields }` | value（地址） | `lower_into(e, dst)`：目标槽逐字段 `Gep(0, k)` + 每个字段一条 `lower_into(初值, 字段地址)`。⚠ **求值按源码顺序、下标 `k` 取声明顺序**（`expressions.md`：struct 字段按源码顺序求值、不是声明 / 布局顺序）——两条顺序在这一臂里对齐 |
| `Array([e…])` | value（地址） | 同上，逐元素 `Gep(elem_ty, base, i)`；长度 = 元素个数。**元素按源码顺序求值**，正好是 0、1、2 … |
| `ArrayRepeat { elem, len }` | value（地址） | 元素降**一次**、写 N 遍（`len` 走常量求值，是编译期整数）；`N == 0` 一个字都不写 |
| `Call { callee, args }` | 标量 ⇒ value；聚合 ⇒ 地址 | **被调方**：剥 `Paren` 后看 callee 的 `res`——`Fn(item)` ⇒ `decls[item]`、`Builtin(b)` ⇒ 那一族包装符号，填进 `callee`。实参逐个降：标量 `lower_value`、**聚合传 place 的地址**；**聚合返回 ⇒ 要先有一块目的地当第一个实参**——`lower_value` 自己开临时槽、`lower_into` 近路下就是 `dst`（二）；表达式的值 = 那块目的地的地址。**返回路径按被调方签名的 `ret` 分派**（不是表达式转换后的 `ty_id`——`!` 会被 `Coercion::Never` 改成别的类型）：`()` / `!` ⇒ `emit_void`、表达式无值；聚合 ⇒ `emit_void` + `args[0] = 目的地`；标量 ⇒ `emit_value` |
| `Method { recv, … }` | 同 `Call` | 被调方在**点号调用自己那行**的 `res`（sema 候选链挑出来的）；**接收者是第一个实参**——`coercion` 是 `AutoRef` / `AutoRefMut` ⇒ 目标是 `&base`（`base` = 签名接收者类型的内层）：接收者类型 == `base` 时 `lower_place(recv)`（取地址；接收者是值就走临时物化），否则从 `lower_value(recv)` 出发逐层 `Load`、停在 pointee == `base`；没有 `AutoRef` 时 `lower_value(recv)`；其余同 `Call` |

⚠ **发散：值位置 `None` 传播，place 位置占位**。值消费者全部返回 `Option`（`lower_operand` / `lower_equality` / `lower_boolean_op` / `lower_args` / `lower_recv`），任一跳给出 `None` 就**跳过本层剩下的指令**：`Call` / `Method` 不发调用、`Assign` 不写 `Store`（复合赋值也不读改写）、`[e; n]` 不写槽、算术 / 比较 / `Neg` / `Cast` 不发指令。**子表达式的副作用已经发过**（递归在前、跳过在后）；`&&` / `||` 的右支是例外——它不发 `Store`，但 join 仍 `goto` + `Load`（左支写过槽）。place 位置同样可能发散（`make(return 1).f`、`a[return 0]`）：`lower_place` 一进门就查 `exprs[e].diverges`，先由 `lower_place_effects` 发子表达式副作用（`Path` 无事、`Field` 降 `recv`、`Index` 降 `recv` 与 `index`、`Deref` 降内层、其余降自己），再返回 `const_null` 占位地址——调用方后面的 `Gep` / `Load` / `Store` 落在死块里，IR 仍合法；`Assign` 见 `lhs` 发散就跳过写。

⚠ **内建成员分两种落法**：能在已有内存上直接算出来的**不发调用**（数组长度是常量；`Vec` 的 `len` / `is_empty` 是头部一次 `Load`，`push` / `remove` 另说），其余走 `Call`（`Box::<i32>::new` 就是 `__rx_alloc` + 一次 `Store`，§2.3.5 例 A）。完整的十种内建、按类型生成的 helper 与 ABI 见本节**六**。

⚠ **聚合上的 `==` / `!=` 是同一族的第二件事**（`builtin-traits.md` §PartialEq）：`==` 比的是**目标值**（"references compare their referents rather than their pointer addresses"）⇒ 标量一条 `Icmp`、引用先剥到目标；**聚合不许 `memcmp`**（padding 不算、地址不算：`Pair { flag: bool, x: i32 }` 的 `bool` 后面就有 padding），只能逐字段 / 逐元素递归比。`Box<T>` 比它指的 `T`、`[T;N]` 展开比、`Vec<T>` 先比长度再**循环**逐元素比（`[a,c] == [c,a]`、含 `Box` 与 `Vec` 的 struct 都出现在正例里）——⇒ 这条要**建块**（`Vec` 那个循环），是运算符里除短路 `&&` / `||` 之外唯一要建块的一个；结构相等与 `clone` 一样**按类型生成一份 helper**（`@__rx.__h.eq.<mangle>` / `@__rx.__h.clone.<mangle>`，见六）。

**聚合类型只住在内存里，`Value.ty` 里没有它**：标量（四个整数 / `bool` / `&T` / `&mut T` / **`Box<T>`**）是一个 SSA 值、mem2reg 能提升；聚合（struct / `[T;N]` / **`Vec<T>`**）**或任何被取过地址的**住一个栈槽，访问一律"地址 + `GEP` + 标量 load/store"、mem2reg 不动它 ⇒ mem2reg 永远不会插一个 struct 的 φ，寄存器分配永远不见多字宽的值，后端只需要**一套**"搬字节"的概念；整块聚合的搬家是一条 `Memcpy`。**`Vec<T>` 是 `%Vec = type { ptr, i32, i32 }`**（数据指针 / 长度 / 容量，12 字节 align 4）：**长度必须存**（`len()` 可观测），容量自由（`heap.md`：*Capacity and growth are unobservable implementation choices*）。

**聚合实参 / 返回值：一次定死**（完整论证见 [`arch-phase2.md`](arch-phase2.md) §2.3.1）。**实参用"被调方复制"**：调用方传指向实参 place 的 `ptr`，被调方 entry `alloca` + `memcpy` 进来 ⇒ `fn f(mut x: [i32;3])` 里改 `x` 碰不到调用方。**返回值用 `sret`**：调用方分配目标槽、把地址当隐藏的 `params[0]` 传进去（⇒ **建 `Function` 时就要为它压一个 `Param`**，其余形参下标顺移；`start_function` 已统一处理），被调方写那儿再 `ret void`（**绝不**"被调方在自己栈帧里分配再返回指针"——`g(f())` 时 `g` 的栈帧会覆盖 `f` 已经死掉的那块）。clang 打印成 `sret(%struct.S)` 的那个属性我们**不必打**（只是优化提示）。标量直接按值传；`()` 什么都不传。

**不加 `inbounds`**：元素步进用单下标形式 `gep T, ptr %data, i32 %i`，这要求丢掉 `inbounds` ⇒ **一律发朴素 `getelementptr`**。

**六、内建与 derive：能就地算的就地算，其余走 helper。** 十种 `Builtin` 分派如下（载荷是容器 / 数组 / 被 clone 的类型）：

| `Builtin` | 降成 |
|---|---|
| `GetI32` | `call i32 @get_i32()` |
| `PrintI32(v)` / `PrintlnI32(v)` | `call void @print_i32(i32 v)` / `@println_i32` |
| `ContainerNew(Box<T>)` | `call ptr @__rx_alloc(i32 size(T), i32 align(T))`，再把实参 `store` 进去（聚合实参是 `Memcpy`） |
| `ContainerNew(Vec<T>)` | 头部三笔 `store`：`data = null`、`len = 0`、`cap = 0`；**不分配** |
| `ArrayLen([T; N])` | 常量 `N`（零指令） |
| `VecLen(v)` / `VecIsEmpty(v)` | `Gep` 字段 1 + `Load i32`；`is_empty` 再一条 `Cmp Eq 0` |
| `VecPush(v, x)` | `call void @__rx.__h.vec.push.<mangle>(ptr v, <param T> x)` |
| `VecRemove(v, i)` | `call ...vec.remove...`；标量元素直接返回，聚合元素走 sret |
| `Clone(T)`，`T` 是标量 / `&T` / `()` | **恒等**：标量与引用零指令，`()` 没有值 |
| `Clone(T)`，其余 | `call ...clone...`；`Box<T>` 返回 `ptr`，其余聚合走 sret |

**接收者规则**（`Method` 那一臂）：sema 的 `Builtin::sig` 把接收者声明成 `&T` / `&mut T`，lowering 按接收者上的 `coercion` 决定——`AutoRef` / `AutoRefMut` ⇒ 目标是 `&base`：接收者类型 == `base`（`base` = 该 `&T` 的内层 `T`）就 `lower_place(recv)`，否则从值出发逐层 `Load` 停在 pointee == `base`（`&mut Vec<T>` 的 `push`、`Box<Node>` 的 `total` 都走这一支）；没有 `AutoRef` 时 `lower_value(recv)`。helper 的形参类型恒为 `IrTy::param`：容器 / 聚合是 `Ptr(T)`，元素与标量按值。

**helper 的 ABI 与算法**（符号 `@__rx.__h.<kind>.<mangle>`，`Linkage::Internal`；聚合返回一律 sret）：

| helper | 其余形参（聚合返回时 sret 额外占 `params[0]`，不在本列） | 算法 |
|---|---|---|
| `clone.<T>`（非 `Box`） | `[ptr T]` | 逐字段 / 逐元素把 `src` 克隆进 `dst`；内部一律先问 `needs_deep_clone(ty)`——不需要就整块 `Memcpy`，需要就递归调对应类型的 `clone` helper |
| `clone.Box.<T>` | `[ptr Box<T>]`，返回 `ptr T` | 从 `src` 读出旧指针，`__rx_alloc(size(T), align(T))` 出新块，再按 `needs_deep_clone(T)` 决定 `Memcpy` 还是 `clone` 进新块 |
| `eq.<T>` | `[ptr T, ptr T]`，返回 `i1` | 标量：两条 `Load` + `Cmp Eq`；引用（`&T` / `&mut T`）与 `Box<T>` 都先读出指针、再比**被指的值**（聚合则递归调 `eq`，标量则 `Load` + `Cmp`）；struct / 数组逐字段逐元素**短路**；`Vec<T>` 先比 `len`，再循环逐元素比（计数槽在 entry `alloca` 后**立刻 `store 0`**，不能读未初始化的栈）；**不用 `Memcmp`**（padding 与地址都不算） |
| `vec.push.<T>` | `[ptr Vec<T>, param T]` | `len == cap` 时把容量长到 `cap * 2 + (cap == 0)`、分配并 `Memcpy` 旧元素；把 `x` 写进 `data + len`；`len += 1` |
| `vec.remove.<T>` | `[ptr Vec<T>, i32]` | 先复制出下标处的元素（聚合走 sret），再从 `i+1` 到 `len` 逐元素左移一格，最后 `len -= 1`；越界是 UB，不查 |

`needs_deep_clone(ty)` 是 clone 的一个辅助谓词：标量与 `&T` 为假（指针直接复制），`Box<T>` / `Vec<T>` 为真，struct 与数组递归问字段 / 元素的类型；它只用来把"整块 `Memcpy`"与"逐层递归"分开，不改变语义。

`Vec` 的头部恒为 `%Vec = { ptr data, i32 len, i32 cap }`（§2.3.2 末）：`len` 是一次 `Load` 字段 1，`push` / `remove` 是上面那两个 helper；下标访问取字段 0 得到数据指针，再 `Gep(elem_ty, data, i)`，同样不查越界。

**惰性生成与递归类型**：`Helpers { helpers: HashMap<(kind, TyId), FuncId>, pending: VecDeque<Job>, runtime: HashMap<RuntimeSym, FuncId> }`。`ensure` **先**把函数壳（`begin_raw_fn`：签名 + entry）登记进 map、**再**入队，所以 `clone.Node` 的 body 里遇到 `Vec<Node>` 时，`ensure(clone, Vec<Node>)` 再遇到 `Node` 只会命中已有的 `FuncId`；`drain` 在 `lower_crate` 收尾时把队列弹空。运行时符号走另一张表：`runtime_fn(sym)` 命中 `runtime` 就直接返回，否则建好一份再登记；`RuntimeSym` 是 `Alloc` / `GetI32` / `PrintI32` / `PrintlnI32` / `Printf` / `Scanf`，前四个建包装体，后两个只 `declare`。格式串这类私有全局用 `globals: HashMap<RuntimeGlobal, ValueId>` 缓存（`FmtInt` / `FmtIntNl`）。用到了才发、每个至多一份。

**运行时包装体**（都在首次用到时发进 `Module`，`External`）：

| 符号 | 体 |
|---|---|
| `@get_i32` | `%p = alloca i32`；`scanf(@.fmt_int, %p)`；`load %p` |
| `@print_i32` / `@println_i32` | `printf(@.fmt_int, v)` / `printf(@.fmt_int_nl, v)` |
| `@__rx_alloc(size, align)` | `p = malloc(size)`，返回 `p`（REIMU 的 `malloc` 已满足对齐；`align` 参数按 ABI 保留） |
| 声明 | `declare i32 @printf(ptr, ...)`、`declare i32 @scanf(ptr, ...)`、`declare ptr @malloc(i32)` |
| 格式串 | `@.fmt_int = private constant [3 x i8] c"%d\00"`、`@.fmt_int_nl = private constant [4 x i8] c"%d\0A\00"` |

**`@main` 包装**：源码 `fn main` 铸造为 `@__rx.main`（`Internal`，返回 `void`）；收尾再发一个 `@main`（`External`，`() -> i32`），体是一条 `call void @__rx.main()` + `ret i32 0`。递归调用 `main()` 只会看到 `@__rx.main`，与 C 入口不冲突。

#### 2.3.3 mem2reg

**前置条件只有一个谓词 `is_promotable`**：一个 alloca 可提升 ⟺ 它的类型是标量 **且** 它的 `ptr` 值的使用**只有 `Load`/`Store`**（没进过调用、没当过 `GEP` 的基址、没被 `store` 出去）。不满足就**留在内存里**——`Vec` / 被取地址的局部自动落选。

**入口先删不可达块**。`Cfg::build` 从入口做 DFS，只给可达块分配非零 RPO 编号。`remove_unreachable` 据此从函数的块列表移除不可达块，随后 `mem2reg` 用剩余块重建 CFG，供支配树和支配边界计算使用。

算法是教科书流程：支配树（Cooper–Harvey–Kennedy 迭代法）→ 支配边界 → 在定义块的迭代 DF 上放 φ → 沿支配树 DFS rename（每个 alloca 一个"当前定义"栈）→ 把死掉的 `Alloca`/`Load`/`Store` 打成墓碑。

`src/passes/mem2reg.rs` 的 `run` 依次清理不可达块、构建使用表与支配树、选择可提升的槽、放置 φ 并重命名。`src/passes/dom.rs` 的 `Dominators` 提供直接支配点与支配边界。

mem2reg 的**正确性标准**：它**必须保持**下面的不变式 6（用的定义支配用点）——内存形态下这条是白拿的，SSA 形态下要靠 φ 的放置保住。

#### 2.3.4 写下来的不变式（`ir/verify.rs` 逐条查）

1. 每个 `Value` **恰有一个**定义处；`inst.result` 与 `ValueKind::Inst` **互相一致**。⚠ `Nop` 例外：墓碑的 `result: None`，它原先定义的值（如果还在 `values` 里）必须**没有任何用点**
2. 每个块恰有一个终结指令，且它的目标 `BlockId` 指向**活着的**块（建壳-填实，§2.2.2）。⚠ **"从入口可达"不是不变式**：lowering 会留下不可达的块（§2.3.2 三），它们由 mem2reg 入口那一步删掉（§2.3.3）
3. **每个 `Value.ty` 是 `I1` / `I32` / `Ptr(_)` 之一**：聚合只住内存，`Void` 不产生值（无结果的指令走 `emit_void`，`Call.result = None`）（§2.2.1、§2.3.2）
4. **每条 `Phi` 都排在所在块 `insts` 的最前面**（φ 之后才许出现非 φ 指令；§2.2.2 没有单独一列，这条前缀性质由 verifier 查）
5. **所有 `Alloca` 都在 `blocks[0]`**（entry）——后端"序言里一次性算栈帧"靠这条
6. 每个用点都被它的定义**支配**（内存形态下白拿；mem2reg 必须保住）
7. `uses` 与 `InstKind::operands()` / `Terminator::operands()` 一致（`debug_assert` 下查）
8. **每条 `consts[i]` 自洽**（`kind` 与 `ty` 不许打架，§2.2.2）：`Int` 只挂 `I1` / `I32`，挂 `I1` 时值 ∈ {0, 1}；`Zero` 不挂 `Void` / `Ptr`；`Null` 只挂 `Ptr(_)`；`Bytes(v)` 的 `ty` 恰是 `Bytes(v.len())`；`Aggregate(elems)` 的 `ty` 是 `Aggregate(t)`，`elems` 逐位与 `t` 的元素类型同型、长度与 `t` 的元素数相等

**它抓的是"某一组输入上输出错"这类故障**（脏掉的 use-def、incoming 块已被删的 φ）——那正是 `optimization` 判据（优化不许改变行为）要防的东西。**每个 pass 入口 `debug_assert` 调一次**。

#### 2.3.5 交付判据与走查例子

**交付判据**：在没有自写后端的情况下，用 clang 编译我们发出的 `.ll` 跑通一批测试——"前端 + 中端是否正确"因此成为可以提前独立验证的问题：

```
make ll-run IR=<我们的 .ll>  INPUT=<.in 文件>
```

`semantic` 与 `codegen` 的正例**是同一批源文件**（逐字节相同，只是目录不同）⇒ 把语料编成 clang 接受的 `.ll`、跑出的 stdout 对得上，阶段二即交付；进阶段三就只剩"汇编生成得对不对"。

**例 0：逐句走查**（先看这个，例 A 是同一个机制的完整版）。两个函数——一个带形参和返回值、一个带 `let` 和 `if`：

```rust,ignore
fn max(a: i32, b: i32) -> i32 {
    if a > b { a } else { b }
}

fn main() {
    let x = max(1, 2);
    if x < 3 { println_i32(x); }
}
```

**① `max`——形参先落槽。** `a` / `b` 是形参 ⇒ entry 里各开一条槽、把 `Param` 值 `Store` 进去（§2.3.2）；读它们走 `Load`。这里的 `if` 是**有值的表达式**（函数尾），值要跨块汇合 ⇒ lowering 给它再开一条槽带出来，**不自己造 φ**（与 `LoopCtx.result` 同一个手法）：

| # | 走到哪 | 做什么 | 走完 `cur` |
|---|---|---|---|
| 1 | `declare_fn` → 第二趟 | 第一趟建函数 + entry 空壳，两个形参各是一个 `Value { kind: Param, ty: i32 }`；进第二趟时 `f`/`cur` 置成这个函数与 entry | entry |
| 2 | 槽 | entry 里给 `a` / `b` 各一条 `Alloca` + `Store`，再给有值的 `if` 开一条值槽 | entry |
| 3 | 条件 | `new_block` ×3 建 then / else / join 空壳；降 `a > b`：两条 `Load` + 一条 `Icmp` | entry |
| 4 | 收口 | `close(CondBr { cond, then, else })`；`goto(then)` | then |
| 5 | then | 体是 `a` ⇒ 一条 `Load` + 一条 `Store` 写进值槽；`close(Br(join))` | else |
| 6 | else | 同理，`Load` `b` 再 `Store`；`close(Br(join))` | join |
| 7 | join | 函数尾就是这个值 ⇒ `Load` 出槽、`close(Ret(Some(那个 load)))` | — |

```llvm
define internal i32 @__rx.max(i32 %0, i32 %1) {   ; %0 = a, %1 = b
entry:
  %2 = alloca i32, align 4            ; a 的槽
  store i32 %0, ptr %2, align 4
  %3 = alloca i32, align 4            ; b 的槽
  store i32 %1, ptr %3, align 4
  %4 = alloca i32, align 4            ; if 的值槽
  %5 = load i32, ptr %2, align 4
  %6 = load i32, ptr %3, align 4
  %7 = icmp sgt i32 %5, %6            ; a > b
  br i1 %7, label %bb1, label %bb2
bb1:                                  ; then
  %8 = load i32, ptr %2, align 4
  store i32 %8, ptr %4, align 4
  br label %bb3
bb2:                                  ; else
  %9 = load i32, ptr %3, align 4
  store i32 %9, ptr %4, align 4
  br label %bb3
bb3:                                  ; join
  %10 = load i32, ptr %4, align 4
  ret i32 %10
}
```

**mem2reg 之后**——槽被提升，`join` 里长出 φ，**它的两个入边正是那两个形参值**：

```llvm
define internal i32 @__rx.max(i32 %0, i32 %1) {
entry:
  %2 = icmp sgt i32 %0, %1
  br i1 %2, label %bb1, label %bb2
bb1:
  br label %bb3
bb2:
  br label %bb3
bb3:
  %3 = phi i32 [ %0, %bb1 ], [ %1, %bb2 ]
  ret i32 %3
}
```

**② `main`——`let` 与"没有值的 `if`"**：

| # | 走到哪 | 做什么 | 走完 `cur` |
|---|---|---|---|
| 1 | `declare_fn` → 第二趟 | 第一趟建函数 + entry 空壳（`main` 无参）；进第二趟时 `f`/`cur` 置成这个函数与 entry | entry |
| 2 | `let x = max(1, 2)` | entry 里一条 `Alloca` 当 `x` 的家；降初值：实参是常量、直接当操作数 ⇒ 只有一条 `Call`；一条 `Store` 落笔 | entry |
| 3 | `if` 的条件 | `new_block` ×2 建 then / join；降 `x < 3`：`x` 在 `vars` 里 ⇒ `Load` 一次 + `Icmp` | entry |
| 4 | 收口 | `close(CondBr { … })`；`goto(then)` | then |
| 5 | then | `println_i32(x)`：`Load` + `Call`；`close(Br(join))` | join |
| 6 | 函数尾 | 尾表达式是 `()` ⇒ `close(Ret(None))` | join |

```llvm
define internal void @__rx.main() {
entry:
  %0 = alloca i32, align 4            ; x 的家（Alloca 恒在 entry）
  %1 = call i32 @__rx.max(i32 1, i32 2)
  store i32 %1, ptr %0, align 4       ; x = max(1, 2)
  %2 = load i32, ptr %0, align 4      ; 条件里读 x
  %3 = icmp slt i32 %2, i32 3         ; x < 3 ⇒ bool
  br i1 %3, label %then, label %join  ; 真去 then、假去 join
then:
  %4 = load i32, ptr %0, align 4      ; 实参里再读一次 x
  call void @println_i32(i32 %4)
  br label %join
join:
  ret void
}
```

**两个 `if` 的差别就是"有没有值"**：`max` 里它是函数尾、有值 ⇒ 开槽 + φ；`main` 里它是语句、类型 `()` ⇒ **不开槽、join 里也没有 φ**（而且 `x` 只有一处定义、支配两个使用点 ⇒ 提升后连 φ 的资格都没有）。同一个语法形式、不同的 IR 形状，判据是 sema 给的 `tables.exprs[e].ty_id`。

**例 A：struct + 方法 + `Box`**（sema 如何走到、侧表填了哪些格，完整走查看 [`arch-phase2.md`](arch-phase2.md) §2.5）：

```rust,ignore
struct Point { x: i32, y: i32 }
impl Point { fn sum(&self) -> i32 { self.x + self.y } }

fn main() {
    let p = Point { x: 3, y: 4 };
    let b = Box::new(5);             // 合法写法是 Box::<i32>::new(5)，从简
    println_i32(p.sum() + *b);       // 输出 12
}
```

降下来的完整形态（`p` 是聚合 ⇒ 住内存；`b` 是标量 ⇒ 也先住内存，mem2reg 之后变成 SSA 值）。**值的名字按 `ValueId` 编号发**（`%0, %1, …`）——IR 里不存源码变量名（§2.2.2「不存更多」），源码的对应关系只体现在注释里：

```llvm
target datalayout = "e-m:e-p:32:32-i64:64-n32-S128"
target triple = "riscv32-unknown-none-elf"

%struct.Point = type { i32, i32 }

@.fmt_int_nl = private unnamed_addr constant [4 x i8] c"%d\0A\00"

declare i32 @printf(ptr, ...)
declare ptr @malloc(i32)

define ptr @__rx_alloc(i32 %0, i32 %1) {          ; Box / Vec 的分配器：malloc 包一层
entry:
  %2 = call ptr @malloc(i32 %0)
  ret ptr %2
}

define void @println_i32(i32 %0) {
entry:
  %1 = call i32 @printf(ptr @.fmt_int_nl, i32 %0)
  ret void
}

define internal i32 @__rx.Point.sum(ptr %0) {     ; impl Point { fn sum(&self) -> i32 }
entry:
  %1 = getelementptr %struct.Point, ptr %0, i32 0, i32 0    ; self.x
  %2 = load i32, ptr %1, align 4
  %3 = getelementptr %struct.Point, ptr %0, i32 0, i32 1    ; self.y
  %4 = load i32, ptr %3, align 4
  %5 = add i32 %2, %4
  ret i32 %5
}

define internal void @__rx.main() {        ; fn main()
entry:
  %0 = alloca %struct.Point, align 4              ; let p = Point { x: 3, y: 4 };
  %1 = getelementptr %struct.Point, ptr %0, i32 0, i32 0
  store i32 3, ptr %1, align 4
  %2 = getelementptr %struct.Point, ptr %0, i32 0, i32 1
  store i32 4, ptr %2, align 4
  %3 = alloca ptr, align 4                        ; let b = Box::<i32>::new(5);
  %4 = call ptr @__rx_alloc(i32 4, i32 4)
  store i32 5, ptr %4, align 4
  store ptr %4, ptr %3, align 4
  %5 = call i32 @__rx.Point.sum(ptr %0)           ; p.sum()：lower_place(p) 的结果直接当实参
  %6 = load ptr, ptr %3, align 4                  ; *b
  %7 = load i32, ptr %6, align 4
  %8 = add i32 %5, %7                             ; p.sum() + *b
  call void @println_i32(i32 %8)
  ret void
}

define i32 @main() {                              ; C 入口包装，见下第 1 条
entry:
  call void @__rx.main()
  ret i32 0
}
```

同一份程序 mem2reg 之后——只有 `__rx.main` 变了：`%0` 的类型是聚合、不提升；`%3` 的指针只被 `load`/`store` 用过、被提升掉：

```llvm
define internal void @__rx.main() {
entry:
  %0 = alloca %struct.Point, align 4
  %1 = getelementptr %struct.Point, ptr %0, i32 0, i32 0
  store i32 3, ptr %1, align 4
  %2 = getelementptr %struct.Point, ptr %0, i32 0, i32 1
  store i32 4, ptr %2, align 4
  %3 = call ptr @__rx_alloc(i32 4, i32 4)         ; %b 的 alloca / store / load 三条全没了
  store i32 5, ptr %3, align 4
  %4 = call i32 @__rx.Point.sum(ptr %0)
  %5 = load i32, ptr %3, align 4
  %6 = add i32 %4, %5
  call void @println_i32(i32 %6)
  ret void
}
```

**这份形状就是 printer 的事实规格**（逐条对照 [`tests/custom/hello.ll`](../tests/custom/hello.ll)，我们唯一跑通过的样本），四条钉死：

1. **`main` 是"内部源函数 + C 入口包装"两层**：源码 `main` 可以被递归调用，规范要求那种调用"target the internal source function and use its ordinary unit-returning calling convention" ⇒ 不能把 `@main` 直接当源码函数用。
2. **内建包装由我们自己发**（`__rx_alloc` 是 `malloc` 包一层，加三个 `print*` / `get_i32` 包装），**只发用到的**——**由 lowering 在首次用到时发进 `Module`**（§2.2.3），printer 与后端都只是照打/照译：backend 规范明确允许 call REIMU `malloc`；发出的 `.ll` 自足，一条 `clang` 命令就能跑，不需要额外的 `runtime.s`。
3. **不透明 `ptr`**（不是 `i32*`）；`alloca` / `load` / `store` **一律带 `align`**；`triple` 与 `datalayout` 逐字如上。
4. **全局名是 mangle 后的 `String`**（规则与防撞证明在 §2.2.3）：源码来的符号一律 `__rx.` + 名（方法再带所属类型名，`__rx.Point.sum`）；ABI 那批逐字照抄。

**例 B**（`Vec` 索引的元素地址链、聚合搬家与 `Memcpy` 的打印选择）与例 A 的逐格走查见 [`arch-phase2.md`](arch-phase2.md) §2.5。

---

## 3. 阶段三：后端（交付 CodeGen）

后端吃阶段二的 `Module`（SSA），吐 GNU 风格 RV32IM 汇编。它**不经过 `.ll` 文本**：`printer` 与 `backend` 是 `Module` 的两个平级消费者（§0.1）。本阶段只要求正确，不做指令调度，也不看周期数。

**实现状态**：M4 已接入 23 色单轮图着色、spill 读写和物理寄存器写回。验证结果与后续安排见 [`plan.md`](plan.md) §0。

### 3.1 内部架构

```
Module ──► select ──► MFunction ──► phi ──► regalloc ──► frame ──► emit ──► .s
            指令选择      MIR        消 phi   栈槽/图着色     定帧      文本
```

`select`、`phi`、`regalloc`、`frame` **逐函数**跑；`emit` 最后把整个模块（函数体 + 全局数据）一次打印成文本。没有函数体的声明（`blocks.is_empty()`）不参与流水线，只在调用点按符号名引用。

| 文件 | 职责 | 输入 → 输出 |
|---|---|---|
| `mod.rs` | 编排流水线 | `&Module` → `String` |
| `mach.rs` | MIR 类型、`MOp` / `MTerm` 的寄存器访问接口 | 被所有后端模块共用 |
| `select.rs` | IR → MIR：指令选择、地址折叠、调用 / 终结指令下降 | `&Module` + `FuncId` → `MFunction` |
| `phi.rs` | 临界边拆分 + 并行复制，清空 `MPhi` | `&mut MFunction` |
| `regalloc.rs` | 单轮图着色、spill 读写、写回物理寄存器 | `&mut MFunction`，填 `Frame.spill` / `callee_saved` |
| `frame.rs` | 对齐最终帧大小、展开大偏移栈访存 | `&mut MFunction` |
| `emit.rs` | 汇编文本、伪指令展开、分支松弛、数据段 | `&Module` + `&[MFunction]` → `String` |
| `abi.rs` | 物理寄存器名与调用约定常量 | 常量表 |

**分配器是可替换的一步**。M1 的栈槽基线把每个 vreg 都放在栈上，只求正确；M4 的图着色把同一批 vreg 映到物理寄存器，溢出时才回栈。两者对下游的契约相同：`regalloc` 返回时指令里只剩 `Reg::P`，`Frame.spill` 里有槽的 vreg 由分配器自己插入 `Load` / `Store`。`phi`、`frame`、`emit` 不需要知道用的是哪一种。

### 3.2 维护的数据结构

**MIR（machine IR，机器 IR）**是选择之后、分配之前的表示。它仍用虚拟寄存器，但已经是“每条指令做什么”的形状；phi 消除之后不再是 SSA。一个 IR 基本块通常对应一个 `MBlock`，临界边拆分可能额外插入只有一条 `Jump` 的块。

```rust
MFunction { name, blocks: Vec<MBlock>, params: Vec<VReg>, next_vreg, frame, has_calls }
MBlock    { phis: Vec<MPhi>, insts: Vec<MOp>, term: MTerm, preds: Vec<MBlockId>, succs: Vec<MBlockId> }
MTerm     = Jump | CondBr | Ret { has_value: bool } | Unreachable
MPhi      { dst: VReg, incoming: Vec<(MBlockId, Operand)> }
```

- **`MBlockId`**：`MFunction.blocks` 里的下标，**不是** IR 的 `BlockId`；选择阶段用一张 `HashMap<BlockId, MBlockId>` 换算。所有 id 都是 `usize`，与 IR 的 arena id 一致。
- **`VReg`**：虚拟寄存器。**`VReg(v.0)` 的名字就是 IR 的 `ValueId`**（`v.0 < module.values.len()`）；选择阶段新造的临时值从 `next_vreg` 起编号。调试时能把 MIR 直接对回 IR，不需要额外的 `HashMap<ValueId, VReg>`。
- **`PReg`**：物理寄存器 `x0..x31`；`Reg::V` 是分配器要决定去向的虚拟寄存器，`Reg::P` 是物理寄存器。分配前 `Reg::P` 只出现在 ABI 规定的位置（入口形参、返回值、`sp`、`zero`、调用 clobber），分配后所有 `Reg::V` 被替换成 `Reg::P`。`Operand` 只在 `MPhi.incoming` 里出现，表示“寄存器或立即数”。
- **`Frame`**：`alloca: HashMap<VReg, StackSlot>` 把每个 `alloca` 结果值映到固定槽；`spill: HashMap<VReg, u32>` 把溢出 vreg 映到相对调整后 `sp` 的字节偏移；`callee_saved` 是实际用到的 s 寄存器；是否保存返回地址由 `MFunction.has_calls` 决定；`size: u32` 是整个栈帧的最终字节数，包含各区和对齐填充，按 16 字节对齐。`size` 由定帧阶段填写，发射器用它调整 `sp`、定位传入的栈参数。
  `alloca` 与 `spill` 不是同一件事：`alloca` 是程序里 `Alloca` 指令要的那块内存，其结果是**地址**（地址值本身也可能被 spill）；`spill` 是分配器给一个**值**找的存放处。同一个 vreg 两者可以同时有——它指向的槽，和存放它自己的槽。
- **`StackSlot`**：当前只有 `offset: u32`（相对 alloca 区起点）和 `size: u32`（对象字节数），没有 `align` 字段；alloca 对齐要求从 `TyArena` 读取，布局时计入槽间填充。
- **`Frame.outgoing`**：本函数调用其他函数时所需的最大栈实参区字节数，在选择每个调用时更新。alloca 先记录区内偏移，实际地址在发射时用 `sp + outgoing + 52 + slot.offset` 换算；spill 偏移已经相对 `sp`，不再加这个前缀。

`MOp` 按用途分四组（完整字段见 `mach.rs`）：

| 组 | 变体 | 说明 |
|---|---|---|
| 算术 | `AluRR` / `AluRI` | 三地址 ALU；`AluRI` 的 `imm` 是有符号 12 位 |
| 访存 | `Load` / `Store` | `Word` 走 `lw/sw`，`ByteU` / `Byte` 走 `lbu/sb` |
| 调用 | `Call { callee, reg_args }` | 按符号名直接调用；reg_args 记录实际使用的参数寄存器数量（0–8），返回后继续执行本块后续指令 |
| 伪指令 | `Copy` / `Li` / `La` / `AddrOfSlot` / `LoadIncomingArg` / `StoreOutgoingArg` | 分配或发射时才落地 |

`MTerm` 单独表示块的终结指令：`Jump` 带一个目标，`CondBr` 带两个目标及两个比较寄存器，`Ret` 返回，`Unreachable` 标记不可达。`MBlock::new` 用 `Unreachable` 占位，选择结束时写入实际终结指令。块内执行顺序是 `insts` 后接 `term`；phi 复制直接追加到 `insts`。`MTerm::successors()` 返回去重的后继列表。

**use/def 分两个入口**：只读的 `MOp::for_each_use_def` 依次报告每条指令读、写的 `Reg`（含隐式操作数），活跃性与干涉图走它；可变的 `MOp::for_each_reg_mut` 按 `RegRole::{Use, Def}` 报告**显式寄存器字段**的 `&mut Reg`，栈槽基线与 spill 重写走它。`MTerm` 提供同名接口，条件分支报告两个 use、没有 def。正向收集块级 use/def 和发射时先访问 `insts`，再访问 `term`；逆向建图先处理 `term`。隐式操作数只在只读侧出现：

- `Call` 隐式 use 前 `reg_args` 个参数寄存器，def 是全部 caller-saved（`ra`、`t0-t6`、`a0-a7`），表示调用可破坏它们的旧值；返回值由紧随其后的 `Copy result, a0` 定义。
- `Ret { has_value: true }` 隐式 use `a0`；void 与通过 sret 返回的聚合记为 false，不读取 `a0`。隐式物理寄存器不参与可变访问接口。
- `AddrOfSlot` / `LoadIncomingArg` / `StoreOutgoingArg` 隐式读 `sp`。
- `zero` 作为普通物理寄存器出现在 use 里，不特殊处理。

**caller-saved / callee-saved**：前者是调用会破坏、由调用者自己负责保存的寄存器（`ra`、`t0-t6`、`a0-a7`）；后者是被调函数必须原样恢复的寄存器（`s0-s11`）。**物理寄存器约定**：当前着色使用 23 个寄存器，排除 `zero` / `ra` / `sp` / `gp` / `tp` 与 `t0` / `t1` / `t2` / `t6`。`t0/t1/t2` 为 spill 收尾预留。`t6` 供定帧与发射阶段展开大栈偏移。`a0-a7` 负责传参和返回值，`ra` 在 `has_calls` 时保存。

**帧布局**（目标布局；以下 `sp` 均指函数入口减去 `frame.size` 后的值，从低地址到高地址）：

| 偏移 | 内容 |
|---|---|
| `sp + 0` | outgoing args：所有调用里最多的栈实参，每个 4 字节 |
| `sp + outgoing` | callee-saved 保留区：固定 13 个槽（`s0-s11` + `ra`），共 52 字节 |
| `sp + outgoing + 52` 起 | alloca 区：每个对象先对齐槽起点，再定偏移 |
| 其后 | spill 槽：分配阶段追加 |
| — | `frame.size` = 以上总和向上取整到 16 |

alloca 按对象的类型对齐排列，`bool` 可以紧凑占 1 字节；进入 spill 区前补齐到 4，每个 spill 槽占 4 字节。各区大小包含布局填充。callee-saved 区固定预留 13 个槽，不随实际用量改变。

传入的栈参数属于**调用者的帧**，不计入本函数的 `size`。第 `i` 个参数（`i >= 8`，从 0 编号）位于 `callee_sp + frame.size + 4 * (i - 8)`；调用者写在自己的 `sp + 4 * (i - 8)`。

### 3.3 运行机制

#### 3.3.1 指令选择

M2 目标选择器维护下列信息；当前 M1 为急切下降，已建立块映射与入口全局地址，折叠相关表尚待启用：

| 字段 | 用途 |
|---|---|
| `block_index: HashMap<BlockId, MBlockId>` | 终结指令与 phi incoming 换算块号 |
| `def_block[v]` | v 的定义在哪个 IR 块；参数记在 entry，phi 记在自己块 |
| `use_count[v]` | 指令、终结指令、phi incoming 的总使用次数 |
| `phi_used[v]` | v 是否出现在某个 phi 的 incoming 里 |
| `outside[v]` | v 是否有定义块之外的使用 |
| `out.frame.outgoing: u32` | 调用者栈实参区字节数：`max(args.len().saturating_sub(8)) * 4` |

当前 alloca 记录区内偏移，`outgoing` 可随调用下降取最大值；选择结束时将调用区与固定保存区计入 `frame.size`。mem2reg 留下的 `Nop` 墓碑直接跳过，不当作定义。

**急切下降与延迟下降。** `Load`、`Store`、`Call`、`Memcpy` 带内存副作用，按源码顺序**立即**下降；它们的操作数递归下降纯值链。纯值（`Binary` / `Unary` / `Cmp` / `Zext` / `Gep` / `Alloca`）**按需延迟**：只有被急切指令读到、或到了强制落地边界，才发出定义。纯值不碰内存，跨过一条 `store` 不改变块内内存顺序。

每个块的处理顺序：

1. 按源码顺序下降所有急切指令；
2. 对本块定义的纯值，若 `phi_used[v] || outside[v]` 且尚未落地，在终结指令之前**强制落地**——phi 复制会插在前驱末尾，值必须在那里可用；
3. 下降终结指令（`CondBr` 可能把 `Cmp` 折进分支）；
4. 写入 `MBlock.term`：`Br` → `Jump`，`CondBr` → `CondBr`（两目标相同则归一成 `Jump`），`Ret` → `Ret`（返回值复制追加到 `insts`），`Unreachable` → `Unreachable`（发射时展开成自循环）。

**CFG 边在构造时填好。** 选块前先把每个 IR 块建成空 `MBlock`、填满 `block_index`；下降终结指令时用 `block_index` 换算目标，从 `term.successors()` 填 `succs`，并把当前块推进每个后继的 `preds`。`CondBr` 两目标相同已在第 4 步归一成 `Jump`，不会产生重复边。此后到 phi 之前没有改写边的 pass，不需要重建 CFG。

**树边界。** SSA 的 def-use 就是值依赖图，选择器不另建 DAG。一个纯值在下面三种情况下是“树的叶子”，只落地一次、父模式把它当寄存器引用；否则允许递归折进父模式：

- `use_count[v] > 1`；
- v 在定义块之外被使用（`outside[v]`）；
- v 被某个 phi 使用（`phi_used[v]`）。

落地由 `materialized: Vec<bool>`（按 `ValueId` 下标）记录；`materialize(v)` 先查它，已落地就返回 `VReg(v.0)`。跨块值一律直接返回 `VReg(v.0)`，不在使用块里补发定义——定义块负责落地（`Load` / `Call` 由急切下降，纯值由第 2 步）。

**规则表。** 每条规则有 `op`（根 IR 操作）、`cost`（指令条数）与 `try_match`；`choose_tiling(v)` 对树做记忆化，v1 按优先级取第一条匹配（maximal munch），将来要换 DP 只改这个函数。常数能否折成 `AluRI` 由 `try_match` 当场判断；放不进 12 位就走 `AluRR`。

主要映射（完整表见 [`spec-mapping.md`](spec-mapping.md) §8）：

| IR | 条件 | MIR |
|---|---|---|
| `Binary Add/Sub/And/Or/Xor` | 常量可容于 12 位 | `AluRI`；`Add/And/Or/Xor` 先把常量换到 rhs，`Sub` 常数归一成 `Add` + `-rhs` |
| 同上 | 否则 | `AluRR` |
| `Shl/LShr/Ashr` | 计数是常数且在 `[0, 31]` | `AluRI`（5 位立即数） |
| `SDiv/UDiv/SRem/URem` | 可优化的常量除数 | 移位、掩码或乘积高位序列，见下文 |
| `Mul/SDiv/UDiv/SRem/URem` | 常规下降 | `AluRR`（无立即数形式） |
| `Unary Neg` | — | `sub rd, zero, rs` |
| `Unary Not` | `i1` / `i32` | `xori rd, rs, 1` / `xori rd, rs, -1` |
| `Cmp Slt/Ult` | — | `slt/sltu` |
| `Cmp Sgt/Ugt` | — | 交换操作数后 `slt/sltu` |
| `Cmp Sle/Ule` | — | 交换后 `slt/sltu`，再 `xori rd, rd, 1` |
| `Cmp Sge/Uge` | — | 不交换，`slt/sltu` 后 `xori rd, rd, 1` |
| `Cmp Eq/Ne` | — | `xor` + `sltiu rd, rd, 1` / `sltu rd, zero, rd` |
| `Load/Store i32` | 偏移可容于 12 位 | `Load Word` / `Store Word` |
| `Load/Store i1` | — | `Load ByteU` / `Store Byte` |
| `Alloca` | 未被强制落地 | 折成 `sp + slot` |
| `Gep` | 未被强制落地 | 折成基址 + 静态偏移 |
| `Phi` | — | `MPhi` |
| `Br/CondBr/Ret/Unreachable` | — | `term` 保存 `Jump` / `CondBr` / `Ret` / `Unreachable`；返回值复制在 `insts` |

**常量解析与 ALU 发射。** `Selector` 持有 `&Module`，把 IR 值解析成 `Operand`：`const_i32` 只读常量池（`Int` / `Zero` / `Null`），`operand` 给出 `Imm` 或 `Reg::V(VReg(v.0))`，`reg_of` 把常量落成寄存器。`emit_alu` 做交换律归一，按右操作数的形态分派。`Imm` 分支把寄存器和常量直接交给 `emit_const_division`；常规 ALU 指令和除法展开共用 `emit_alu_rr` 和 `emit_alu_imm`。`emit_alu_imm` 处理 `Sub` 取负、立即数范围和寄存器回退。

常量在 IR 里已是 32 位比特：`ConstKind::Int` 是 `i32`；`Zero` / `Null` 取值 0；`Bytes` 只出现在全局。`Operand::Imm` 用于选择时的操作数及 `MPhi.incoming`。phi 消除时常量入值直接发 `Li`。ALU 的立即数走 `AluRI.imm`，越界的常量先落地成寄存器。

**常量除法和取模。** 选择器按操作区分有符号值与无符号位模式。除数幅值为 2 的幂时发移位或掩码，有符号商在右移前给负被除数加偏置。例如 `-9 / 8` 发加 7 与算术右移 3，得到 `-1`。其他常量在编译时求倒数乘数和移位量，MIR 用 `AluRR` 的 `Mulh` / `Mulhu` 取乘积高 32 位，在商的虚拟寄存器中完成修正与移位。需要余数时用 `x - q * d`，其中有符号运算先按正的除数幅值计算，负除数只翻转商。除以 `1` 或 `-1` 直接复制或取负，余数为零。运行时除数和零走普通选择路径。算法与边界见 [`spec-mapping.md`](spec-mapping.md) §8.2。

**`CondBr` 的 cmp 融合**：条件 `Cmp` 的 `use_count == 1` 且未被迫落地时，直接发一条 `CondBr`，谓词映射为 `Eq→beq`、`Ne→bne`、`Slt/Ult→blt/bltu`、`Sge/Uge→bge/bgeu`；`Sgt/Ugt` 交换操作数后用 `Slt/Ult`，`Sle/Ule` 交换操作数后用 `Sge/Uge`。分支指令没有立即数形式：常数 0 用 `P(zero)`，其它常数先 `Li` 到临时；条件不是可融合的 `Cmp` 时，落地成 0/1 再发 `bne reg, zero`。

**GEP**：按 `pointee` 与 `steps` 走类型。第 0 个下标乘 `size_of(pointee)`；之后的下标在当前聚合里取：struct 用 `StructDef.offsets[i]`，array 用 `i * size_of(elem)`，vec 按 `{ptr, i32, i32}` 的 0/4/8 字段偏移。静态项累计进 `lw/sw` 的 12 位偏移；遇到 `Value` 下标时先把已累计的静态偏移加到基址，再生成动态项（2 的幂用 `slli`，否则 `li + mul`），之后的静态偏移从选中元素重新累计。走法细节见 [`spec-mapping.md`](spec-mapping.md) §8.3。

**入口参数**：函数体开头为每个参数发定义——前 8 个 `Copy { dst: VReg(param), src: P(a0+i) }`，其余 `LoadIncomingArg { dst, index: i-8 }`。所有参数复制必须排在 entry 第一条 IR 指令之前：聚合形参的 entry `Memcpy` 本身会调用 `memcpy`，覆盖 `a0-a7`。

**调用**：前 8 个实参 `Copy` 到 `a0..a7`，其余 `StoreOutgoingArg { index: i-8 }`；然后 `Call`；非 void、非 sret 时 `Copy result, a0`。sret 在 IR 里就是 `args[0]`，后端照常发一个 void call；`Memcpy` 发 `memcpy` 符号调用（`dst→a0`、`src→a1`、长度→`a2`）。出现 `Call` / `Memcpy` 时置 `has_calls`。

**全局地址**：预处理扫所有 `ValueKind::Global` 的使用，在 entry 的入口参数复制之后、第一条 IR 指令之前统一发 `La`；之后所有块（包括 phi incoming）都引用这个 vreg。entry 支配全部可达块。

#### 3.3.2 phi 消除

选择阶段把 IR 的 `Phi` 原样保留成 `MPhi`；phi 消除在**选择之后、分配之前**跑。对每个带 phi 的块 `B`：

```
phis = take(B.phis)  # 取出后由本次处理持有
for P in B.preds（快照）:
    copies = phis.map(|phi| (phi.dst, incoming_of(phi, P)))
    insts = sequentialize(copies)
    if insts 为空: continue
    if P.succs.len() > 1:
        P' = split_edge(P, B)       # 只含一条 Jump B 的新块
    else:
        P' = P
    P'.insts.extend(insts)  # 执行时位于独立的 term 之前
```

**判据是前驱的后继数**：复制插在 `P` 的终结指令之前；`P` 有多条出边时，复制会在每条边上都执行。`B.preds` 是否为 1 不改变这一点。`split_edge` 把 `P` 的终结指令改指向 `P'`（`Jump` 直接改，`CondBr` 改 then 或 else）。

`run` 每次只处理一条前驱边的复制；`sequentialize` 持有 `Vec<(VReg, Operand)>`，返回指令列表；`split_edge` 同步更新前驱的跳转目标、`succs`、目标的 `preds`，并追加边块。phi 的 incoming 由已取出的列表按原前驱号消费。

**并行复制**用 cycle-breaking 的 sequentialize：

1. 删掉 `dst == src` 的复制；全部删完的边不插指令、不拆边。
2. 建立寄存器源使用计数表 `source_uses`（零计数不保留）。扫描待处理列表，找目标不在计数表中的复制，发出并删除；寄存器源计数减一，立即数不计数。
3. 只剩环时，取一条 `d <- s`，新造临时 `t`，发 `t <- s`，把待处理复制里的源 `s` 全替换成 `t`，并把 `s` 的使用计数整体转移给 `t`，继续。
4. 生成的 `Copy` 是伪指令；分配阶段 coalescing，同色复制直接消失。

例：`{a <- b, b <- 5}` 先发 `a <- b`，再发 `b <- 5`。例：`{a <- b, b <- a}` 是环，先 `t <- b`，把待处理复制里作为源的 `b` 换成 `t`，再发 `b <- a`、`a <- t`。

#### 3.3.3 寄存器分配

**M1 栈槽基线。** 每个 vreg 一个 4 字节栈槽。每条指令前把 `Reg::V` 的源载入保留 scratch（`t0` / `t1`），结果先写 `t2` 再存回槽；`Reg::P` 不经槽，直接使用。`Copy` 到 `a0..a7`、`Ret` 前的 `a0`、`Call` 结果的 `a0` 都走物理寄存器路径。这一版不建活跃性、不做 coalescing，只保证正确；它是图着色出问题时的对照组。

**M4 图着色。** 输入是消完 phi 的 MIR，目标输出是只剩 `Reg::P` 的 MIR。

每块的 `BlockLiveness` 保存 `uses`、`defs`、`live_in` 和 `live_out`，求解后建图只使用 `live_out`。`InterferenceGraph` 保存编号分界线 `vregs_num`、邻接表、简化阶段的 `active` 标记和可分配物理寄存器表，统一提供编号转换和双向连边。虚拟节点用 `VReg.0`，物理节点用 `vregs_num + PReg.0`。邻接表有 `vregs_num + 32` 项；每轮建图从 `next_vreg` 重新取分界线。

1. **活跃性**：按块算 use / def，沿 `succs` 迭代到不动点，得到 `live_in` / `live_out`（每个块入口 / 出口处还活着的寄存器集合）。`Call` 的 def 是全部 caller-saved，所以跨调用存活的值天然与它们冲突。
2. **干涉图**：物理节点预着色。块内从后往前：`live = live_out`，先加入终结指令的 use；对每条普通指令的 def `d` 与 `live` 中的其他节点连双向边，再执行 `live -= defs; live += uses`。保留虚拟节点之间，以及虚拟节点与可分配物理节点之间的边。定义可以复用在本指令处死亡的源寄存器（RISC-V 三地址指令先读后写）。
3. **simplify / select**：`color_function(&MFunction, &[PReg])` 每轮用传入的寄存器列表建图和着色。列表决定参与干涉的预着色节点、颜色数 `K` 和选色顺序，当前入口传入预留 `t0/t1/t2` 后的 23 色列表。建图时将实际出现的虚拟节点标为 `active = false`。反复移除度数 `< K` 的节点，节点入队时标为 `true`。工作表为空时按编号压入下一个待处理节点作为 spill 候选，同时标为 `true`。结果的 `colors` 按 vreg 编号索引，`spilled` 列出本轮无色的 vreg。
4. **coalescing（合并复制两端）**：对 `Copy { dst: V, src: V }` 合并两端。`src` 是普通 vreg 时用 Briggs 判定（合并后邻居数 `< K`）；`src` 是预着色的 `a0..a7` 时用 George 判定。同色复制在发射时消失。
5. **spill**：帧大小补齐到 4 字节后，为 `spilled` 中的值追加栈槽。每条指令前用 `t0/t1` 载入不同的 spill 源，同值的重复读取共享一次加载。spill 目标改为 `t2`，指令结束后写回栈槽。条件分支的 reload 追加到块末尾。访存保留相对 `sp` 的字节偏移，供定帧阶段处理。
6. **收尾**：按着色结果把剩余的 `Reg::V` 改写成 `Reg::P`。统计实际写到的 callee-saved 寄存器，填入 `Frame.callee_saved`，交给定帧与发射阶段。

#### 3.3.4 定帧与发射

**定帧**在分配之后将累计的 `Frame.size` 补齐到 16 字节，并使用分配器统计的 `callee_saved` 集合。相对 `sp` 的 `Load` / `Store` 若超出有符号 12 位偏移，定帧在访存前用 `t6` 计算地址，再以 `0(t6)` 访存。`alloca` 槽偏移在选择阶段定下，spill 槽在其后追加。

例如 `outgoing = 8`、一个 4 字节 alloca、两个 4 字节 spill：各区依次为 `[0,8)`、`[8,60)`、`[60,64)`、`[64,72)`，末尾填充至 80 字节，故 `size = 80`。进入函数执行 `sp -= 80`，返回前执行 `sp += 80`；第一个传入的栈参数在当前 `sp + 80`。即使没有 alloca / spill，固定 52 字节保留区也会使帧至少为 64 字节。

**prologue / epilogue**：函数符号在 prologue 之前，entry 块另有局部标签——调用走 prologue，跳回 entry 不重跑 prologue。入口执行 `addi sp, sp, -size`，返回前执行 `addi sp, sp, size`（各自超出 12 位时先材料化大小，再用 `sub` / `add`）；保存 / 恢复用固定偏移 `outgoing + 4*k`（`ra` 在 `outgoing + 48`），只存取实际用到的 s 寄存器，并在 `has_calls` 时存取 `ra`。

**发射接口**：沿用 `module → emit_function → emit_block → emit_inst`。块标签按 `.L{函数名}_BB{MBlockId.0}` 生成，定义与跳转共用 `block_label`；`MBlock` 不保存文本名字。`emit_inst` 接收最终 `Frame`；立即数、栈地址、栈访存与保存寄存器分别由共用辅助函数展开。大帧调整将有符号偏移材料化到 `t6`，用 `add sp, sp, t6` 完成。

**伪指令落地**：

| 伪指令 | 发射 |
|---|---|
| `Li` | 12 位内 `addi rd, zero, imm`；否则 `lui` + `addi`，`hi = (imm as u32).wrapping_add(0x800) >> 12`，`lo = sign_extend12(imm & 0xFFF)` |
| `La` | `lui rd, %hi(sym)` + `addi rd, rd, %lo(sym)` |
| `Copy` | 同色省略；异色 `addi dst, src, 0`；立即数由独立的 `Li` 处理 |
| `Call` | `lui ra, %hi(callee)` + `jalr ra, %lo(callee)(ra)` |
| `AddrOfSlot` | `off = outgoing + 52 + slot.offset`；`addi rd, sp, off`，超范围先 `Li t6` + `add` |
| `LoadIncomingArg` | `lw dst, frame.size + 4*index(sp)`；超范围先算地址 |
| `StoreOutgoingArg` | `sw src, 4*index(sp)`；超范围先用 `t6` 算地址 |
| `Jump` | `jal zero, target` |
| `CondBr` | `b<inv> rs1, rs2, skip; jal zero, then; skip: jal zero, else` |
| `Ret` | 先恢复保存寄存器与 `sp`，再 `jalr zero, 0(ra)` |
| `Unreachable` | 局部标签自环 `L: jal zero, L` |

**分支范围**：当前所有条件分支统一用反向短跳跨过一条 `jal`，两个 CFG 目标均由 `jal` 到达；短跳标签是本块标签加 `_else`。`jal` 仍受约 ±1 MiB 范围限制。按实际距离选择短形式留待后续优化。

**数据段**：当前全局对象仅包含运行时格式串，初始化器为 `ConstKind::Bytes`。`emit_global` 输出 `.section .rodata` 与 `.p2align 0`，每个对象先输出标签，再按每行最多 16 字节输出十进制 `.byte`；字节包含原有的终止零，不额外补零。空全局表不输出数据段；`External` 全局加 `.globl`。源码 `const` 使用编译期求值结果，不分配全局存储；当前不发射 `.data` / `.bss` 或聚合全局。

**输出形式**：GNU 风格文本；`ret` 发 `jalr zero, 0(ra)`、`mv` 发 `addi`，不用别名伪指令；`%hi` / `%lo` 是重定位语法，不是别名。

#### 3.3.5 走查例子

```rust
fn f(a: i32, b: i32) -> i32 {
    let mut x = a + 1;
    if b < 3 { x = x + b; }
    x
}
```

mem2reg 之后：

```
entry:  %x0 = add i32 %a, 1
        %c  = icmp slt i32 %b, 3
        br i1 %c, label %then, label %join
then:   %x1 = add i32 %x0, %b
        br label %join
join:   %x  = phi i32 [ %x0, %entry ], [ %x1, %then ]
        ret i32 %x
```

选择之后（`v_x0` 等是 `VReg` 的简写；`%b < 3` 折进 `CondBr`，常数先 `Li`）：

```
entry:  addi v_x0, v_a, 1
        li   v_k3, 3
        condbr Slt v_b, v_k3, then, join
then:   add  v_x1, v_x0, v_b
        jump join
join:   phi  v_x = [(entry, v_x0), (then, v_x1)]
        ret  v_x
```

phi 消除：`entry` 有两条出边，先把 `entry→join` 拆成 `entry_join`；`then` 只有一条出边，复制直接插在它的 `Jump` 前：

```
entry:      ... condbr Slt v_b, v_k3, then, entry_join
entry_join: copy v_x, v_x0
            jump join
then:       add  v_x1, v_x0, v_b
            copy v_x, v_x1
            jump join
join:       ret  v_x
```

分配：若 coalescing 把 `v_x0` / `v_x1` / `v_x` 合成同一个 s1，两条 `copy` 都是同色，发射时消失；`a` / `b` 在 `a0` / `a1`，`v_k3` 在 `t0`。最终：

```asm
f:
    addi sp, sp, -64
    sw   s1, 4(sp)
    addi s1, a0, 1
    li   t0, 3
    blt  a1, t0, .Lthen
    jal  zero, .Lentry_join
.Lthen:
    add  s1, s1, a1
    jal  zero, .Ljoin
.Lentry_join:
    jal  zero, .Ljoin
.Ljoin:
    addi a0, s1, 0
    lw   s1, 4(sp)
    addi sp, sp, 64
    jalr zero, 0(ra)
```

（`outgoing = 0`，callee-saved 区从 `sp+0` 起，`s1` 的槽是 `+4`，帧大小 64。）

### 3.4 后端不变式

- 每个 `MBlock.term` 恰好保存一条终结指令，`insts` 只含普通指令；`preds` / `succs` 与 `term` 一致。
- 每条 `MPhi` 的 incoming 块都在 `preds` 里；phi 消除之后所有 `MPhi` 为空。
- 分配之后指令里不再出现 `Reg::V`；溢出值只在 `Frame.spill` 的槽里。
- 栈实参区满足每条 `StoreOutgoingArg` 的 `4 * (index + 1) <= outgoing`；`Frame.size` 是 16 的倍数，覆盖固定保存区、全部 alloca / spill 和填充。
- `alloca` 槽偏移在定帧之后不再改变；`spill` 槽不会与它们重叠。

---

## 4. 阶段四：优化

### 4.1 内部架构

`passes/` 下每个 pass 一个文件，统一作用于阶段二的内存 IR。`passes::optimize` 依次运行 `mem2reg`、内联、尾递归、常量折叠与 CFG 清理、DCE。寄存器分配在后端执行。

`Module` 提供建块、设置终结指令、登记指令及 SSA 结果、在块首插入 `phi`、登记常量和映射函数操作数的接口。`Instruction::make_nop` 同时清空指令种类和结果。优化排期见 [`plan.md`](plan.md) §1.4。

### 4.2 维护的数据结构

| pass | 需要的数据 |
|---|---|
| mem2reg | 支配树 / 支配边界（算 φ 插入点） |
| 常量传播 | 常量格（`Vec<Option<ConstVal>>`，与 value arena 同序） |
| DCE | 按 `InstId` 索引的存活标记、工作列表、`ValueKind::Inst` 指向的定义 |
| 内联 | 按 `FuncId` 索引的候选表、调用点的值映射、调用方的实参转发关系 |
| 尾递归 | 自调用的块和指令 ID、原形参到循环头 `phi` 结果的映射 |
| 寄存器分配 | CFG + 活跃区间 + 冲突图 |
| 循环优化 | 自然循环识别（回边 + 支配关系） |

**优化目标是 REIMU 的 `Total cycles`**。权重表（`load`/`store` 各 **64**，`divide` 20，`branch` 10，`multiply` 4，`jalr` 2，`jal` 与算术各 1）⇒ **减少内存访问和分支的收益远大于减少算术指令**；mem2reg 与寄存器分配砍的正是**访存**。

### 4.3 运行机制与例子

**内联候选筛选**在 `mem2reg` 后运行，接受最多 16 条有效指令的单基本块叶子函数，`Nop` 跳过。形参允许 `i1`、`i32` 和指针，返回允许 `i1`、`i32`、无 `sret` 的 `void`，且终结指令必须是对应的 `Ret`。指令白名单包括 `Binary`、`Unary`、`Cmp`、`Zext`、`Load`、`Store`、`Gep`、`Memcpy`。

**调用点展开**按原顺序复制指令，映射形参与实参，并为中间结果分配新的 `ValueId`。例如 `%r = call @inc(%x)` 可展开成 `%r = add i32 %x, 1`，复制出来的 `add` 直接定义原来的 `%r`。返回常量时把原结果登记为常量。直接返回实参时，等调用方所有块重建后统一改写指令和终结指令的用点。展开完成的 `Call` 槽位置为 `Nop`。

**尾递归消除**扫描固定参数、形参与返回值均为 `i1` 或 `i32`、无 `sret` 和遗留 `Alloca` 的函数。块尾最后一条有效指令须为自调用，且同块 `Ret` 直接返回其结果。新入口跳到原入口，原入口作为循环头。比如 `return f(n - 1, b, a)` 对应一条回边，循环头的参数 `phi` 分别接收 `n - 1`、本轮的 `b` 和本轮的 `a`。新入口边仍传原形参，其他返回路径沿用原终结指令。

**标量算术折叠**对整数加、减、乘和取负按 32 位回绕。除法和取模遇到除数为零或有符号最小值与 `-1` 的组合时保留原指令。成功求值后才改写结果和原指令。

**常量分支折叠**先按函数将条件已知的 `CondBr` 改成 `Br`，再用新的 CFG 清理不可达块。每个存活块的 `phi` 按实际存活的前驱边数保留入项。例如同一前驱的两条边合成一条后，对应的两个入项只留一个。

**死代码消除**在 CFG 清理后运行。收集起点和清扫指令都沿 `Function.blocks → BasicBlock.insts` 遍历，块和指令的 arena 供按 ID 查找。`Call`、`Store`、`Memcpy` 及终结指令的值操作数提供起点，工作列表通过 `ValueKind::Inst` 追踪定义。剩余的死指令置为 `Nop`，同时清掉结果。例如剪掉调用 `println_i32(v)` 的分支后，若 `v` 仅供该调用使用，DCE 会删掉定义 `v` 的计算链。

**本阶段要满足的测试点**：`optimization` 13 个 workload × 39 组 io（每个 workload 三组输入：`.small` / `.large` / `.large-variant`）。workload 是算法级的——`quicksort`/`merge-sort`/`prime-sieve`/`matrix-multiply`/`floyd-warshall`/`graph-bfs`/`jacobi-stencil`/`knapsack`/`recursive-heap-tree`/`integer-mixing`/`scalar-optimization`/`large-control-flow`/`live-state-calls`+`loop-state-merges`。

**这里没有性能阈值**（唯一的硬约束是 "timeout = 失败"）⇒ 判据是 **"优化不许改变行为"**：三组输入（小 / 大 / 大的变体）逼出**只在某个规模或某条路径上才暴露的错误优化**。`live-state-calls` 与 `loop-state-merges` 这两个 workload 名字已经把考点写在脸上——**跨调用的活跃状态**与**循环回边的 φ 合流**，正是 §4.2 那两张表（活跃区间、支配树）出错时最先崩的地方。
