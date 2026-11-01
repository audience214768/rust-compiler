# 编译器项目计划

> **依据**（三份，缺一不可）：
> 1. **课程安排**在 [`tasks.md`](tasks.md)（只由你手动改）；
> 2. **语言定义**在 [`../../rx-compiler-specification`](../../rx-compiler-specification)（**今年已发布**，[在线版可全文搜索](https://acmclasscourse-2025.github.io/rx-compiler-specification/)）；
> 3. **判分 oracle** 在 [`tests/official/`](../tests/official/)（**804 个用例 / 98 个 manifest / 五个 stage**）——它才是"做成什么样算过"的最终口径，**与规范冲突时以它为准**。
>
> **架构与运行流程**在 [`arch.md`](arch.md)；**规范里搜不到的施工图**（后缀切分算法、上下文切分、93 条产生式→函数映射、优先级 bp 表、UB 边界、测试点→检查项对照、定型规则表）在 [`spec-mapping.md`](spec-mapping.md)。本文只留**任务安排**、**判分口径参考**（§2）与**疑问难点**（§3）。
> **推导与决策归档**在 [`arch-phase1.md`](arch-phase1.md)（前端）/ [`arch-phase2.md`](arch-phase2.md)（中端）——写对应阶段时**不必先读**，被问"当初为什么这么定"时按编号回查。
> **产出物**：从源程序生成优化后的 RISC-V 汇编（RV32IM）。**LLVM IR 是强制的中间表示**，不是建议。
> ⚠ `../Compiler-Design-Implementation` 的 `testcases/` 与 `tools/local_judge.py` 是**上一届 Mx\* 语言**的旧材料（测试点全是 `.mx`），对今年的 Rx **不可复用**，只能参考脚本形态。

| 项 | 内容 |
|---|---|
| 源语言 | **Rx**——Rust 2021 的子集，规格自足 |
| 前端 | **手写 lexer + 递归下降 parser**（Rust）。决策见 [`arch.md`](arch.md) §1.1 |
| 中间表示 | **必须用 LLVM IR**，必须能发出 Clang/LLVM 22 接受的文本 `.ll` |
| 后端 | **自写**：从 LLVM IR 生成 RISC-V 汇编。Clang 只能用于验证，**不能替代后端** |
| 目标平台 | little-endian **RV32IM / ILP32**，REIMU 模拟器，`--memory=256M --stack=1M` |
| 实现语言 | **Rust**（edition 2024，本机 1.94.1） |
| 判分 oracle | [`tests/official/`](../tests/official/) 的 98 个 manifest，按 `stage` 分阶段判。官方运行器随模板提供（`scripts/test.py` + `config.mk`），但它**跳过 `lex`/`parse`** ⇒ 那两段由自写的 `scripts/stage_test.py` 补上（§2.1） |
| 内建 I/O | **`get_i32` / `print_i32` / `println_i32`**（snake_case；规范书与测试点一致） |
| 必做优化 | 寄存器分配、内联、死代码消除、常量传播、尾递归优化、除法模数优化——**依据是 [`tasks.md`](tasks.md)**，不是测试点（测试点里没有任何时间阈值，见 §3.1 Q6） |
| 协作约束 | `CLAUDE.md`：**不能整段使用 AI，可以用 AI 辅助设计 + debug**——边界见 §4.2 |

语言规模：**121 条产生式 = 28 条词法 + 93 条语法**。子集排除：enum、元组/元组结构体、模式匹配、用户 trait 与 trait 约束、宏、任意属性、`unsafe`、模块与导入解析、闭包、浮点、**字符/字符串字面量**。
**必须解析但可以丢弃**：顶层 `use` 声明（整条丢弃）与生命周期语法（不检查/不推断）。

---

## 0. 现在做这一步

**当前步：IR 阶段**——语义收口（M1–M4，`semantic` 236 条全绿）之后动的是中端：`src/ir/`（`lower.rs` + `builtins.rs` + `printer.rs`）与 `main.rs` 的 `--emit-ll` 旁路都在，**printer 已能产出 clang 接受的 `.ll`**（本机 `ir` 60/60，115 组 io 全过）。**现在有的**：IR 数据层（`IrTy`、sret 占 `params[0]`、`linkage`/`var_args`、`ConstKind::Null`、统一的 `start_function` 与 `declare`/`const_*`/`global_str`）、sema 的 `RefToInner { from }`、`lower_value` 出口的转换、内建/derive 的骨架（`HelperKind`、`ensure` 先登记壳再入队、`ty_mangle`、`FnBuilder`；`RuntimeSym` 惰性表，`@__rx_alloc` 连同 `@malloc` 声明已能发）、形参与接收者落 entry 槽、控制流 lowering（`if`/`while`/`loop`/`break`/`continue`/`return`，汇合槽 + `cur: Option<BlockId>` 状态机）、调用 lowering（`lower_call`/`lower_method` 按 `res` 分派；用户函数走 `Callee::Direct` 与 sret，接收者按 `AutoRef` 借址；`Helpers` 挂在 `LowerCtx` 上，`program` 收尾 `drain`）、三个 IO 运行时包装（`@get_i32`/`@print_i32`/`@println_i32`，共享 `@printf`/`@scanf` 与格式串）、`@main` C 入口包装、四类 helper body（clone/eq/push/remove）与 `Helpers::call` 全部分派、聚合 `==`/`!=`。**printer 已闭环**：两趟编号、operand 解析、单遍函数分派（`declare`/`define` 按 `blocks.is_empty()`）、`@memcpy` 按需声明；一元 `-`/`!` 也已发 `Unary`。**中端已闭环**：短路 `&&`/`||` 走独立 CFG（入口槽 + rhs/join 块）；方法接收者按签名类型剥一层 `&` 得 `base`，再逐层 `Load` 停在 pointee == `base`；移位计数（含复合赋值）统一 `and 31`；`eq` 计数槽在入口清零；bool 比较用无符号谓词（LLVM 对有符号 i1 把 `true` 当 -1）。`semantic` 236/236、`ir` 60/60（115 组 io）全绿。入口形状已定：**两趟扫 `ast.root`**——第一趟 `declare_fn` 声明全部函数（建 `Function` + entry 壳 + 形参 `Value`），第二趟 `lower_fn` 降体，最后 `drain` + 给源码 `main` 补 C 入口 `@main`（见 [`arch.md`](arch.md) §2.3.2）。

**评测接口刚换了代**（2026-10-12 合入 `upstream/main` 的 `6922413`）：`config.mk` 从**四条命令变五条**（多一个 `IR`），多出一个独立的 **`ir` stage（60 条）**，`BUILD` 要留 `{runtime}`、`RUN` 要 `-f {output},{runtime}`。⇒ **W5–W8 的验收判据从"clang 收下"变成"clang -O0 收下且 stdout 逐字节相符"**，见 §2.0 / §2.1。

**第一次提交已经跑过**：`BUILD` 挂在参考实现的 riscv32 target 上（§2.2 的 E0463），`config.mk` 已按实测结果重写——参考实现整体删掉，`IR` 接到 `--emit-ll`。⇒ **下一次提交的预期是 `semantic` 236/236，其余三段 0**（中端还没写）；那 236 是本站第一个真实战果，也是"退出码口径在判分机上成立"的验证。

| 门 | 现在 |
|---|---|
| `cargo test` | 68 |
| `make lex-test` | **53/53** |
| `make parse-test` | **442/442** |
| `make sema-acc` | **69/69** |
| `make sema-test` | **236/236**（69 正 + 167 负） |
| 判分机 `semantic` | 待复交（本地同码已 236/236） |
| 判分机 `ir` / `codegen` / `optimization` | **0**——中端与后端还没写 |

⚠ **量数前先 `cargo build`**：`make sema-acc` / `make sema-test` 跑的是 `target/debug/my-compiler`，Makefile 里没有 `cargo build` 依赖。

### 0.1 M1 定型（表达式与类型）

**一个模块、七个子步**。

**为什么合并**：期望类型**不是**"定型之后的第二步"，它是定型的**一半输入**——`let x: u32 = 1;` 里那个 `1` 的类型，只能靠期望类型定出来。按原来的切法，各臂先只做"不需要期望类型的那一半"，剩下的一半连同 LUB 推到下一个阶段，代价是发明一套过渡态（臂留 `None` + 消费方跳过 + 一张"暂时放过"表），**同一条规则被劈成两半写在两个阶段**——这就是"破碎"的来源。合并后**规则写在它所属的臂里**：块尾穿透写在 `check_block`、`if` 的合并写在 `If` 臂、数组元素的期望写在 `Array` 臂，不再有"半成品臂"。

**哪些表达式能独立定型、哪些非得靠穿透**（判据见 [`spec-mapping.md`](spec-mapping.md) §7；M1 名下的负例全靠它，lowering 的 load/alloca 尺寸也建在它上面）：

| 类别 | 表达式 | 没有期望类型时 |
|---|---|---|
| 自证 | 字面量（裸整数按 `i32` 兜底）、`()`、`bool` | ✅ 定得出 |
| 查表 | 路径、字段、下标、解引用、调用 | ✅ 定得出（查签名 / 结构 / 内置表） |
| 位点上直接可得 | let 注解、`return` 与函数尾、实参、字段初值、赋值右操作数 | ✅ **不用穿透**——目标类型在这个位点就拿得到 |
| **传导（非得靠穿透）** | **括号、块尾、`if` 两分支、`loop` 的 `break` 值、数组元素** | ⚠️ **只有这五种**；没有期望类型时靠 `i32` 兜底 + LUB 合并 |

⇒ 规范的传播清单（`types.md` §Coercion sites）正好就是那五种传导形式，全是"类型来自子结构"的一类。把它们和定型拆开做，等于 `check_block` / `If` / `Loop` / `Array` / `Paren` 五个臂各写两遍。

**两个新工具，先写好并用单测钉住**（都只吃 `TyId` 吐 `TyId`、不碰 AST，所以能脱离整棵树单独测；实际挂在 `TyArena` 上——要看类型的**结构**，即 `self.kinds`，见 arch-phase2.md #33）：
- `coerce(from, to) -> Option<Coercion>`：`types.md` 允许清单五行 + 内置解引用三步（`&U→U`、`&mut U→U`、`Box<U>→U`，可重复）；**不做** `Vec` 解引用、**不隐式借** `Box`。**已落**（连 `derefs_to` 帮手，两个单测）。
- `lub(&[TyId]) -> Option<(TyId, Vec<Option<Coercion>>)>`：`types.md` 三步算法（`!` 忽略；换目标要求"之前所有结果也能调过去"；不找第三个类型；全 `!` ⇒ `!`）。**已落**：返回值带上"每个非 `Never`、非目标的输入要做的调整"，`Array` / `If` / `Loop` 三个臂据此回填那些表达式已写下的 `ty_id` / `coercion`；`None` 现在只表示"输入为空"（单测钉着规范表上的几种情形）。

**三条通信纪律**（整个 M1 通用）：
1. **单点写表**：结论只在 `check_expr` 的**出口**写一次（`typed` 写 `ty_id`，出口顺带写 `coercion`）；各臂只算类型、**返回**给父节点——父节点用返回值，**不读表**。`None` 只为"还没写"存在（`sized_like` 的预填值：裸 `TyId` 没有诚实的预填值，拿真类型预填会把"忘写"伪装成它）；`()` 就是普通的 `Some(unit_ty)`（`TyKind::Unit` 已存在、`intern` 去重，`Never` 同理），**不是 `None`**。
2. **签名带期望类型**：`check_expr(e, expected: Option<TyId>) -> Result<TyId, SemError>` 在 M1.1 就立起来；位点随各臂落地——"位点上直接可得"的五类在 M1.2–M1.5，"五处穿透"在 M1.6。`check_block(块表达式, expected) -> Result<TyId, SemError>` 同理——**块类型用返回值传、不另建表**（块就是 `ExprKind::Block { stmts }` 表达式，它的表行归 `Tables.exprs`）。**不造 `TyKind::Unknown` 哨兵**：哨兵会渗进 `layout_of` / `coerce` / `lub`，每个消费方都要记得排除它。
3. **`NotCallable` 是硬查**：`None` / `Const` / `Local` 三种 callee 一律报错（`Const` 与 `Local` 都一定不是可调物——函数当值是 UB，局部量装不了函数），判据集中在 `sig_of` 一处，别在臂里再列一遍。**别写全局 `assert`**（`ast.types` 里有从根不可达的孤儿节点），要断言就限定在"从被检查的 item 可达"的范围。

| 步 | 做什么 | 还差的负例 | 经手 |
|---|---|---|---|
| **M1.1 机制与两个纯函数** | ① `check_expr` / `check_block` 改成返回类型 + 单点写表；② 块 / 语句规则：块值 = 最后一条 `semi:false` 的表达式语句，末尾带 `;` ⇒ 丢值，非末尾无 `;` ⇒ 必须 `()` 或 `!`，全路径早退（`return` / `break` / `continue`）⇒ `!`；③ `cur_ret` + `return` / 函数尾按声明返回类型检查；④ `LoopInfo` 骨架（取代 `Vec<LoopKind>`；lowering 侧那张 `LoopCtx` 是另一回事）；⑤ `coerce` / `lub` 两个纯函数 + 单测；⑥ 崩溃四点 | ——（机制步，本身不清负例；正例开始回升） | **全部已落**——②③ 随 M1.6 一起收口 |
| **M1.2 名字、字面量、签名** | `item_sig`（含 recv）、`Tables.let_tys`、`BindingId → TyId` 访问器；`Path` 出类型（`Local` / `Fn` / `Const` / `Builtin` 四种）；`Lit` 改用 `eval_int_literal(…, expected)`；**ctor 成员落成真值**（`resolve_value_path` 的 ctor 分支按尾名 `new` / `clone` / `len` / `push` 查表，未命中收紧成报错）——**查的那张表就是 `Builtin::sig()`，已落，只剩分支接线**；**let 位点检查**（声明类型 vs 初值，带 expected）；`main` 签名三查（值参数 / 泛型参数 / 非 unit 返回；**显式 `-> ()` 必须接受**）；顺手把 `ArrayRepeat` 改用 `array_len`（一行） | ——（这一批负例已清） | **已落**：ctor 分支接线、`main` 签名三查、`ArrayRepeat` 改 `array_len`、`item_sig` 预扫（`check_fn_sigs`：每个函数连 `recv` 一起解析落表，`Path` 的 `Param` / `Recv` 与调用点都读它）、let 位点的 expected（随出口转换）、`Tables.let_tys`（`Let` 语句臂写下、`BindingId::Let` 读它，不再从初值反推） |
| **M1.3 调用与成员** | `Call` 全量：`Fn` → 签名（实参逐个按 expected 查）→ 返回类型，**arity 要算上接收者**（`recv` 是单独字段不在 `params` 里 ⇒ 应到实参数 = `params.len() + recv.is_some() as usize`）；`Builtin` → **`Builtin::sig()`**；`Local` / `Const` 当被调一律 `NotCallable`（函数当值是 UB ⇒ 局部量永远装不了函数，**不用查它的类型**）；错误分清 `NotCallable` / `ArgCountMismatch` / `TypeMismatch`。**方法查找并进这步**：接收者候选链（解引用引用与 `Box`，每个候选试 `T` / `&T` / `&mut T`），命中即定型（含内置成员 `push` / `len` / `remove` / `clone`、derive 成员、用户 `impl` 方法）；无候选 ⇒ `NoSuchMethod`；`&mut self` 要可变 place——**可变性判据在 M2**，这里先把"解析到谁"记对；**点号只找方法、双冒号只找关联函数**（三条假绿正因此）。算法见 [`spec-mapping.md`](spec-mapping.md) §7.6 | ——（这一批负例已清） | **已落**：`Call` 两支 + arity 补接收者 + 内建表 + 候选链（**严格按位：候选 `C` 命中 ⟺ 声明接收者类型恰是 `C`**；`&mut` 候选带可变性检查；autoref 形态记进接收者的 `coercion`） |
| **M1.4 运算符九组** | 九组规则按 `operator-expr.md`（表见 [`spec-mapping.md`](spec-mapping.md) §7.2）：算术 / 位 / 移位 → 左侧整数；比较 / 逻辑 → `bool`；`as` → 目标类型（**不给操作数期望类型**）；赋值与复合赋值 → `()`。三个例外照抄语料：移位两侧**可以不同型**、算术允许**一层 `&`**、序关系的 `&` / `&mut` **方向敏感**。错误分 `OperandTypeMismatch` / `InvalidOperatorOperand` / `ConditionNotBool` / `InvalidCast` | `scalar-reference-operators` 4、`boolean-and-short-circuit` 4、`integer-arithmetic` 3、`shifts` 2 = **13** | **已落**：三个助手（`peel_shared` / `scalar_operands` / `orderable`）撑起六组各 1–4 行，一元 `-` / `!` 走同一个助手，`if` / `while` 条件改传 `Some(Bool)`（顺带清掉 `rej-no-integer-truthiness`）。**复合赋值的类型规则**（§0.4 的 P1-6）随后补上：算术 / 位运算组按 `scalar_operands` 查两侧同型，移位组**不查**（两侧本就允许不同型）⇒ `compound-assignment` 组 5/5。**这一列清空** |
| **M1.5 聚合与引用** | struct 字面量（字段齐 / 重 / 未知 / 类型，expected 传到字段值）、`Field`（查 `StructDef.fields` + 引用 / `Box` 的解引用链，**不走类型命名空间**）、`Index`（下标 expected `usize`；数组 / `Vec` / 引用 / `Box` 的解引用链）、数组与 `[elem; len]`（元素按 expected `T`，长度必须 = `N`）、`Ref` / `Deref` 出类型 + 引用位点的 coercion。**顺手把这几个臂的 `cat` 填了**（path / field / index / deref / paren 的 place 身份） | ——（这一批负例已清；`arrays` 剩的 2 条后归 M2 与 M3.1，均已落） | **已落**：`Array`（含 expected + 长度）、`ArrayRepeat`、`Field` / `Index` / `Deref` / `Paren` 的解引用链与 `cat`、`Cast` 合法性、struct 字面量的未知 / 缺 / 重字段与字段初值 expected。**这一列清空，无需你补** |
| **M1.6 控制流与 never** | `If`（无 else ⇒ 分支必须 `()`；有 else ⇒ 两分支走 `coerce` / `lub`，**不留 `None`**）；`Loop`（break 收集 + 无 break ⇒ `!`）；`While` 恒 `()` 且体与 `()` 相容（发散也行）；`return` / `break` / `continue` 自身记 `!`；`break` 不可达也参与；跳转目标合法性（循环外的 break / continue、`while` 条件里的跳转不能指向该 `while` 或外层）。**五处穿透**（括号 / 块尾 / `if` 两分支 / `break` 值 / 数组元素）在这一步全部打通 | `blocks-if-and-never` **0**（清零） | **已落，这一列清空**。① `Return` / `Break` / `Continue` 自身产出 `!`，裸 `return;` 按 `cur_ret == Unit` 判；② `check_stmt` 返回 `(类型, 发散位)`、带分号时只丢值不丢发散位，`check_block` 按"该语句自己的位为 true **或** 类型与 `()` 相容"放行非尾语句；`check_fn` 的守卫这才真正生效；③ `Loop` 收 `break_tys`（裸 `break;` 供 `()`），无 break ⇒ `!`、有 break ⇒ `expected` 或 `lub(break_tys)`，体必须与 `()` 相容；④ 无 `else` 的 `if` 自身是 `()`（不是 `then_ty`）；⑤ `If` / `Loop` / `Array` 三个臂按 `lub` 回传的调整回填子表达式（`&mut T → &T` 这类）；⑥ 发散独立成 `ExprInfo.diverges` 位（与 `Never` 正交、只增不减），块类型 = `位 ? ! : 尾类型 / ()`，lowering 按 `None` 传播 + place 占位地址（[`arch.md`](arch.md) §2.3.1 / §2.3.2） |
| **M1.7 收口** | 删掉 `mod.rs` 头部的 `#![allow(dead_code, unused_variables)]`、把 §0.4 的缺陷逐条收回、三个数记档 | **硬门：`make sema-acc` 回到 69/69，负例只许涨不许跌** | **已落**：`#![allow]` 删掉、17 条 sema 侧告警清零（含两处死代码：`LoopKind`、`StructDef.name`）、两个错误变体接上（`ConditionNotBool` / `NotAPlace`），只剩 `src/frontend/ast.rs` 那 7 条老告警 |

**怎么验**：每个子步先跑三个命令记下当前数（`cargo test` · `make sema-acc` · `make sema-test`），做完再跑一次回填——**正例下降一律当回归处理**；负例下降先看是不是预期内的。

### 0.2 M2 可写性：place 可变性

**为什么单独成模块**：`cat`（谁是 place）在 M1.5 各臂里已经标出来了，但"**写**它"是另一回事——沿途每一层引用都得可写。这是纯粹的资格检查，跟定型切得干净，放 M1 里反而会把 `check_expr` 撑肿。

| 步 | 做什么 | 还差的负例 | 经手 |
|---|---|---|---|
| **M2.1 沿途可变性** | "写一个 place 要沿途每层都可写"：`NotAPlace` / `NotMutablePlace`；`Vec` 下标的隐式可变借用（含**可变再借用**：`let r: &mut i32 = values[0];` 也要求向量在那一步可变）；不可达代码里的 place 可变性按 UB **不管**。⚠ **临时值可以可变**（`Vec::<i32>::new().push(5)` 合法），别一刀切成报错 | **0**（`vec-index-mutability` 22/22） | **已落**：`PlaceMut` 三态随 `Category` 传染（基座：`Value` 物化成 `Mutable`，`Place(m)` 原样；一层 `&mut` ⇒ `Mutable`、`&` ⇒ `Shared`、`Box` ⇒ 不变）；`FnSig` 收 `ParamSig{ty, binding_mut}`，`recv` 上两个 `mut` 分开；`derefs` 吃基座态、`step` 推一层；`Vec` 下标插容器借用、数组与 `Box` 不插；块产出值、`if` 两分支都吃外层期望；可变再借用按 `heap.md` §Indexing and mutable access 查在 `check_expr` 出口 |

### 0.3 M4 收紧欠账

| 步 | 做什么 | 还差的负例 | 经手 |
|---|---|---|---|
| **M4.1 收紧欠账** | **P2-8**（autoref 形态记进 `ExprInfo.coercion`）、**P2-9**（点号候选位按接收者形态筛）；另见 M1.7 收口：删 `mod.rs` 头部那行 `#![allow(...)]` | 见 §0.4 | **已落**：`Coercion` 加 `AutoRef` / `AutoRefMut`、`candidate_method(cand, name)` 按"声明接收者类型恰是候选位"筛、`&mut` 候选带可变性检查（自动借要求 place `Mutable`；接收者自己是 `&mut` 时透过它再借一次） |

**分界一句话**：**M1 = 每个表达式是什么**（类型 + 是不是 place）；**M2 = 能不能写它**；**M3 = 这个类型够不够格**；**M4 = 收掉所有临时放过的口子**。

**刻意不做**：不写借用检查器 / 所有权分析（`semantic/README.md` 明文）。

### 0.4 M1 的设计结论

> **算法与规则本体**在 [`spec-mapping.md`](spec-mapping.md) §7（M1 施工图）——方法查找候选链、内建成员完整清单、期望类型位点、LUB 三步；**决策理由**在 [`arch-phase2.md`](arch-phase2.md) 决策 #35–#40。

**三条结论（一句话）**

| 问题 | 结论 |
|---|---|
| `Box` / `Vec` / 数组的成员（`new` / `len` / `push` / `clone`…）放哪张表 | **不进 `assoc`**。`assoc` 只装源码 `impl` 项；内建成员走方法查找的**候选链**上与 `assoc` 并列查的那张内建表（§7.6） |
| `Call` 的被调解析到 local / const | **一律 `NotCallable`**。语法上出现得了（callee 是任意 `Expression`），语义上必须报错——函数当值是 UB ⇒ 局部量永远装不了函数，不用去查它的类型 |
| 类型转换放哪 | **统一在 `check_expr` 出口**、失败就地报错、返回**转换后**的类型。但**给不给 expected 由调用点定**：`types.md:75-82` 那六个位点给，运算符 / `==` / `as` / `&e` 内层一律传 `None` |

**UB 一律从简，不写识别代码**：UB 程序不在任何测试里，**报错和放行都行**，所以不为它写任何专门判断——顺着最自然的路径走，它落到哪就是哪（`Box::new(5)` 省 turbofish → ctor 分支没实参 ⇒ 报错；`let f = helper;` → 没有函数类型 ⇒ 当普通值）。唯一要守住的：**这些 UB 不能顺手把必须报的错一起放过**。

---

## 1. 阶段任务安排

### 1.1 里程碑

假设第 1 周为 9/14–9/20。**今天 2026-10-09，第 4 周周五**；下一站是 **W4（10/11，本周日）的 AST 验收**。

| 周 | 截止（周日 23:59） | 交付 | **要清的测试点**（判分 oracle） | 权重 |
|---|---|---|---|---|
| 4 | 2026-10-11 | AST 验收 | `lexer` 53 + `parser` 442 = **495** | 15% |
| 8 | 2026-11-08 | IR 验收 | `semantic` **236**（69 正 / 167 负）+ `ir` **60**（× 115 组 io） | 15% |
| 12 | 2026-12-06 | CodeGen 验收 | `codegen` **60** 个程序 × 115 组 io 全对 | 20% |
| 16 | 2027-01-03 | Optimize 验收 | `optimization` **13** 个 workload × 39 组 io 全对 | 通过测试 35% + 排名 15% |

**「要清的测试点」是验收判据，不是加分项**——manifest 的 `compilation_success` 就是通过/不通过的定义（§2.1），没有"差不多对"的中间态。

配套：第 4/8/12/16 周各有一场考试；Code Review 至少 4 次（2–3 次常规 + 1–2 次抽查）。

### 1.2 评分模型的策略含义

- **每个阶段都含 Code Review 分，Review 失败 = 该阶段作业未完成** → 可读性、注释、commit 规范是硬性要求（见 §4）。
- 性能度量是 REIMU 的 **`Total cycles`**；基线、聚合方式与排名公式规范未给，但**评测机公布了**——见 §2.0（Q6 已答）。
- 考试不直接给分，但通过 Code Review 影响成绩 → 每阶段考点跟着课程进度复习。
- **自己写前端对 Code Review 与 W4 考试都是加分项**（考试就考词法/语法原理）。
- **LLVM IR 强制带来的最大红利**：从 W5 起就能用 clang 跑**端到端**测试，**不必等自写后端**（闭环已通，§2.2）。

### 1.3 W1–W4 · AST 阶段（ddl 10/11）

前端已就位，`lexer` 53/53 + `parser` 442/442 + `semantic` 236/236 全达标，**W4 当天只需现场复现**（方案与坑见 [`arch.md`](arch.md) §1、[`arch-phase1.md`](arch-phase1.md)）。现场按这个顺序跑（**先 `cargo build`**——Makefile 不替你 build，跑的是 `target/debug/my-compiler`）：

```
cargo build && cargo test        # 68 个单元测试
make lex-test                    # 53/53
make parse-test                  # 442/442
make sema-acc                    # 69/69，只跑正例
make sema-test                   # 236/236，正例 + 负例
```

判分口径：**退出码 0 = 接受、1 = 拒绝，信号 / panic(101) / 超时两种极性都算失败**（[`scripts/stage_test.py`](../scripts/stage_test.py)）；负例只要求"正常拒绝"，不看诊断措辞。逐例日志在 `target/tests/<stage>/`，`VERBOSE=true` 打详情，`ARGS=--group=…` / `--entry=…` 缩范围。

W4 前只剩：

- [ ] AST 打印/导出，作为验收与自查手段
- [ ] 验收材料 + Code Review 自查（§4.2）。⚠「验收材料要交什么」至今没人定义过（§3.1）

### 1.4 W5–W8 · IR 阶段（ddl 11/8）

- [x] 在内存里建 LLVM 形状的 IR + `.ll` 文本打印器（形态见 [`arch.md`](arch.md) §2）。**printer 已产出 `.ll`**（`--emit-ll`，clang 接受；本机 `ir` 60/60，形状见 [`arch.md`](arch.md) §2.3.5）
- [x] AST → IR lowering：局部变量、控制流、函数调用、数组、struct 布局、`Box`/`Vec` 内建、引用与解引用
- [ ] **mem2reg**（alloca → SSA + phi）：低代码量、收益极高，且是后续优化的前置
  - `src/passes/` 骨架已就位：CFG、使用表、操作数编号/改写是机械层；待写 `Dominators::compute` / `frontier`、`is_promotable`、`place_phis`、`rename`（都标了 `todo!`）。跑法：`--emit-ll --opt`
- [ ] 验收材料
- **可交付判据**：① `semantic` **236/236**；② **`ir` 60/60**——在没有自写后端的情况下，60 份 `.ll` 全被 **clang -O0** 收下，且 115 组 io 的 stdout 逐字节相符（`make test STAGE=ir CLANG=/opt/homebrew/opt/llvm/bin/clang`）。

### 1.5 W9–W12 · CodeGen（ddl 12/6，正确性优先，不看性能）

- [ ] 指令选择 + 栈式分配，先跑通全量正确性（形态见 [`arch.md`](arch.md) §3）
- [ ] 调用约定、栈帧布局、callee-saved 寄存器、`ra`/`sp` 管理。**内部约定可自定义**，但**机器 `main`、C 运行时、REIMU libc 三处必须守 psABI**
- [ ] 内建函数汇编：**`get_i32` / `print_i32` / `println_i32`** 走 C 运行时；`__rx_alloc(size, align)` 用于 `Box`/`Vec`
- [ ] 数据布局按 `backend.md`：标量 4 字节 4 对齐，`bool` 1 字节，`()` 0 字节，`&[T; N]` 是**一个 word**
- [ ] 全量回归脚本 + CI（每次 push 自动跑）
- [ ] 验收
- **可交付判据**：`codegen` **60/60**，且 **115 组 io 的输出逐字节相符**（不是"能跑"，是 stdout 完全一致）。

### 1.6 W13–W16 · Optimize（ddl 2027-01-03）

按依赖顺序推进（顺序理由见 [`arch.md`](arch.md) §4.1），每完成一项就跑一遍全量周期数统计：

1. 常量传播 + 死代码消除（IR 层最易先做，也是必做项）
2. 寄存器分配（前置：CFG + 活跃分析；先线性扫描跑通，再图着色 + 溢出处理）
3. 内联（配合内联后常量传播收益最大）
4. 尾递归优化
5. 除法/模数优化（2 的幂 → 移位；常量除数 → 魔数乘法）
6. 增益项（按周期数收益排序取舍）：GVN/CSE、循环不变量外提、强度削减、窥孔优化、分支布局

- 每周记录周期数，做本地排名预估，避免最后一周才发现差距
- 排名冲刺期保留可回退的 tag（优化引入 bug 时能退回上一版）

**可交付判据**：`optimization` **13/13 × 39 组 io 全对**。⚠ 任何 manifest 里**都没有时间上限**，"跑得快"不给分——这个阶段考的是**优化不许改变行为**，13 个 workload 各自的 `.small` / `.large` / `.large-variant` 三组输入就是拿来逼出"优化后结果变了"的（`large-control-flow` 有 6251 行）。**六项必做优化的依据是 [`tasks.md`](tasks.md)，不是测试点**（§3.1 Q6）。

---

## 2. 参考（判分口径与工具）

### 2.0 在线评测机（<https://rxoj.site>）

**提交单位是「公开 Git 仓库 + 一个 ref（分支 / 标签 / commit）」**，不是上传文件——`origin` (`audience214768/rust-compiler`) 已经公开，判分机 clone 后 resolve 成具体的 `commit_sha` ⇒ **只认推上去的提交**，本地未 push 的改动等于不存在。运行日志（`build_log` + 逐用例 verdict / message / log / cycles）在网页上看，迭代闭环就在那儿。

- **离线构建**：Rust 1.95；判分机先按语言检测依赖清单（根目录的 `Cargo.toml` + `Cargo.lock`，我们已在位、且无外部依赖）跑 `cargo fetch --locked`，之后 `CARGO_NET_OFFLINE=true` 跑 `BUILD`。清单不在根目录时用 `.rx-oj.toml` 指路，我们不需要。
- **四个 suite**：Semantic / LLVM IR / Code generation / Optimization，**选一个等于跑它前面所有 stage**（选 Optimization 就是 236 + 60 + 60 + 13 全跑）。
- **计分只认 `optimization`**：`score = 该用例 Rust 基线 cycle ÷ 我们的 cycle` 的**几何平均**，cycle 按该用例**所有 io 求和**；基线取 Rust `-O0/1/2/3/s/z` 里**正确且最低**的那个。**1.0 = 打平 Rust，>1.0 = 超过**。计分取"当前 catalog 上最好的一次**四个 suite 全过**的 optimization run"，voided 除外；catalog 版本一变要重交。
- **判分机没有 `lexer` / `parser` 两个 stage**（catalog 只有上面四类）⇒ W4 那 495 条是**课程验收**用的，与本站无关。

### 2.1 测试点接入（判分口径与 driver 契约）

仓库已作为**子模块**接入 [`tests/official/`](../tests/official/)（pin `c1e8196`）；官方运行器（`Makefile` + `config.mk` + `scripts/test.py`）随模板提供。

| stage | 用例 | 正 / 负 | 这份测试点在问什么 |
|---|---|---|---|
| `lexer` | 53 | 30 / 23 | 能否分词；负例 = 词法错误 |
| `parser` | 442 | 365 / 77 | 能否解析；负例 = 语法错误。**80% 是语法碎片，靠 `metadata.entry` 指定入口** |
| `semantic` | 236 | 69 / **167** | 语义检查是否正确。**负例占七成，是全项目最大的负例库** |
| `ir` | 60 | 60 / 0 | 与 `codegen` **同一批源文件、同一批 io**，只是走 `IR` 命令 → **clang -O0** → RUN。见下 |
| `codegen` | 60 | 60 / 0 | 全 accept + **115 组 io**：编译成汇编跑 REIMU，stdout 逐字节比对 |
| `optimization` | 13 | 13 / 0 | 同上，**39 组 io**（每个 workload 三组：`.small` / `.large` / `.large-variant`） |

**两条官方口径（`scripts/test.py` 的代码，不是文档措辞）**：

1. **`ir` 不是独立的语料**：`test.py:220` 对每个 `stage == "codegen"` 的 manifest 条目**额外造一条 `ir` 用例**，源文件与 `io` 完全相同 ⇒ 60 与 60 必然同源，**不存在"只过 ir 不过 codegen"的写法**。跑 `codegen` 的每一条，实际要过**两遍**：`IR`→clang→RUN 一遍，`CODEGEN`→RUN 一遍。
2. **`ir` 的验收 = 我们的 `.ll` 被 clang -O0 收下，且跑出的 stdout 逐字节相符**（`test.py:314-328`）：

   ```
   clang -S -x ir {output} -o program.s --target=riscv32-unknown-none-elf \
         -march=rv32im -mabi=ilp32 -O0 -mllvm -riscv-no-aliases
   ```

   ⇒ **没有优化器兜底**：`-O0` 意味着 alloca/load/store 原样落地也能过，但 IR 本身必须**自洽**（类型对、支配关系对、符号可解析）。catalog 上 `ir` 60 + `codegen` 60 + `semantic` 236 + `optimization` 13 = **369**，与本地 `tests/official/` 的**条数完全一致**（已核对；逐条内容未比对）。

**判定口径**（`manifest.schema.json` + `README-ZH.md`，判分的原文依据）：

- `compilation_success: true` → 该阶段要接受；`false` → **正常拒绝即可**（退出码 1）。
- **崩（crash）、被信号打死（signal）、超时（timeout）一律算失败**——"拒了但顺带 panic"不给分。
- **不要求 AST 序列化，也不要求诊断措辞**——只要能非 0 退出。⇒ 我们的"退出码只有 0 / 1"（[`arch.md`](arch.md) §0.5）正好合用。
- `metadata` 字段 schema 明说 "Not used for grading"，但**我们非用不可**：`parser` 的 `metadata.entry` 是**唯一**说明碎片从哪个入口解析的信息。

⚠ **关键缺口：官方运行器主动跳过 `lex` 与 `parse`**（`test.py:190` 硬编码，理由是"已提供 G4 文法"）——**而 W4 的 495 个测试点正好全在这两个 stage** ⇒ 那两段由自写的 `scripts/stage_test.py` 补上（覆盖 `lex` / `parse` / `semantic` 三段）。

**driver 的两个开关**（接口契约见 [`arch.md`](arch.md) §0.5）：

| 开关 | 作用 | 为什么必须 |
|---|---|---|
| `--stage=<lex\|parse\|semantic\|codegen\|optimization>` | 只跑到该阶段 | 测试点按 stage 判，得能"跑一半" |
| `--entry=<crate\|expression\|typeRef\|item\|letStatement>` | `parse` 阶段选解析入口 | 442 条里只有 119 条是整份 crate，**其余 323 条是碎片** |

⚠ **不能用"挨个入口试一遍，有一个成功就算过"兜底**：`parser/reject/path_item_without_excl.rx` 的内容就是一个 `foo`，`entry=crate` 时该拒，用 `expression` 入口试会**误收**。入口必须显式传（理由见 [`arch.md`](arch.md) §1.3.6）。

**官方只硬性要求两条**：`SEMANTIC` 用退出码 0/1 表达接受/拒绝；`CODEGEN` 把 RV32IM 汇编写进 `{output}`。`--stage=` / `--entry=` 的拼写是我们的自由（Q14）。

> **顺带一个好消息**：`codegen/*.rx` 与 `semantic/*.rx` **逐字节相同**（60/60 已核对）⇒ **W8 把 semantic 打满，W12 就只剩"汇编生成得对"这一件事**。

### 2.2 环境与工具链

**评测接口 = `config.mk` 里的五条命令**（`Makefile` 只负责把它们 export 给 `scripts/test.py`）：

| 命令 | 作用 | 硬契约 |
|---|---|---|
| `BUILD` | 跑测试前构建一次编译器，可为空。**必须把 `{runtime}` 留成一个普通文件（≤8 MiB），可空** | 退出码 0 |
| `SEMANTIC` | 对 `{source}` 做语义检查 | **退出码 0 = 接受，1 = 拒绝** |
| `IR` | 把 LLVM IR 写进 `{output}`（`.ll`）；**运行器自己调 clang 把它编成汇编再 `RUN`** | 退出码 0 |
| `CODEGEN` | 编译 `{source}`，**RV32IM 汇编写到 `{output}`** | 退出码 0 |
| `RUN` | 跑 `{output}`（与 `{runtime}` **一起**喂给模拟器）；`{stdout}` 收程序输出，`{profile}` 收 cycle | — |

**`{runtime}` 是 `BUILD` 与 `RUN` 之间的一条传递通道**：`BUILD` 时写进去的字节，会在每条用例的**每次执行前**原样铺回 `{output}` 旁边，`RUN` 通过 `-f {output},{runtime}` 把两份汇编一起喂给 REIMU。⇒ **内建 I/O 与 `__rx_alloc` 有两条路**：① 全塞进 `{runtime}`（我们的 `.ll` / `.s` 只 `declare`）；② **自足**——定义直接发在程序里，`{runtime}` 留**空文件**。README 明文允许空的运行时（"若运行时已内嵌在生成的程序中，可保留空文件"），我们选 ②（**Q20 就此结案**）。

⚠ 两个编译期事实：`.ll` / `.s` 的生成阶段**看不到 `{runtime}` 的内容**（那时它是空的），所以符号必须靠 `declare` 或自足定义；`clang` 只作用于 `IR` 一路的产物，`CODEGEN` 的汇编**直接**喂 RUN。

**参考实现在判分机上活不下来（2026-10-12 实测，不是推测）**。模板的 `BUILD` 会为 `crates/rx` 编 `--target riscv32im-unknown-none-elf`，判分机上第一件事就炸：

```
error[E0463]: can't find crate for `core`
  = note: the `riscv32im-unknown-none-elf` target may not be installed
```

判分机的 Rust 依赖准备**只做 `cargo fetch`**（拉 crates.io 的包），**不做 `rustup target add`**，而 BUILD 期间断网 ⇒ **这个缺口补不上**。连带三个后果：

1. `BUILD` 里那半条必须删（**BUILD 非 0 退出 = 四个 suite 全记 0**）；`config.mk` 里的 `REFERENCE_RUSTC` 随之成为死配置，已删。
2. 模板那套"接入当天就有全绿基线"的路径**在本站不存在**——`IR` / `CODEGEN` 除了我们自己的编译器，没有别的可填。
3. 参考 cycle 数拿不到了，但那本来就不必要：**基线由判分机自己算**（§2.0 的 Rust 六档最低值）。

现状态：`SEMANTIC` 是自己的（236/236），`IR` 已闭环（本机 60/60，115 组 io），`CODEGEN` 是占位（`--stage=codegen` 退 1）；`RUN` 仍是模板的 `xmake run -P vendor/REIMU reimu`。

⚠ **`BUILD` 前半条（编 `crates/rx`）不能省**：`CODEGEN` 还在用参考实现，而 `librx.rlib` **只有 `BUILD` 会产出**——去掉它，`cargo clean` / 新克隆 / CI 上会整批 codegen 挂掉，而且**当场看不出来**。

**本机环境（已就位）**：xmake 3.1.1 · GCC 16（brew）· rustup target `riscv32im-unknown-none-elf`；REIMU 已编译，`make test` 基线 309 passed。

- **clang 必须用 brew LLVM，不能用系统 clang**：`/opt/homebrew/opt/llvm/bin/clang`（Apple clang 不带 RISC-V 后端）。闭环命令 `make ll-run`（`.ll` → clang → REIMU）——**不需要 `runtime.s`**，REIMU 自带 libc。
- **macOS 上编译 REIMU 必须用 gcc**：它的 `error.h` 自造 `std::cerr`，与 libc++ 的 `std::__1::cerr` 抢名字（Ubuntu CI 用的 libstdc++ 不会）。
  ```sh
  xmake f -y -P vendor/REIMU -m release -o target/reimu \
      --toolchain=gcc --cc=gcc-16 --cxx=g++-16 --ld=g++-16 --sh=g++-16 --ar=gcc-ar-16
  xmake -y -P vendor/REIMU
  ```
  两个坑：`--ld`/`--sh` 要一起换（只换 `--cc`/`--cxx` 会报一堆 undefined symbols）；`--toolchain=gcc` 不能省（否则 xmake 把 clang 的 `-target` 传给 gcc）。配置缓存在 `vendor/REIMU/.xmake/`（已 gitignore），换机器或清缓存要重跑。
- **后端照非别名形式发指令**：模板默认 `CODEGEN` 传 `-mllvm -riscv-no-aliases`；实测 brew LLVM 23.1.1 把 `ret i32 0` 编成 `addi a0, zero, 0` + `jalr zero, 0(ra)` ⇒ `li rd,imm` → `addi rd, zero, imm`；`ret` → `jalr zero, 0(ra)`；`mv rd,rs` → `addi rd, rs, 0`。
- **REIMU CLI**：`-f=` 汇编输入 · `-o=` 程序输出 · `-p=` profile 输出 · `-i=` 程序输入 · `-m=`/`--memory=`（默认 256MB）· `-s=`/`--stack=`（默认 32KB）· `--silent`（**会关掉 profile**，统计 cycle 时不能加）· `-t=` 指令数上限 · `-w<name>=<value>` 指令权重。

### 2.3 语义阶段的形状与口径

**sema 干什么（一句话）**：**AST 不动，另外填几张表**——① 每个名字绑定到哪个定义；② 每个表达式是什么类型、哪里插隐式转换；③ 按 [`spec-mapping.md`](spec-mapping.md) §6.1 的八类规则报错（name / type / mutability / capability / constant / layout / receiver / entry）。

落点与形状**照抄 [`arch.md`](arch.md)**：目录 `src/sema/`（§0.6）；侧表 `Tables` 定形为 `{ exprs: Vec<ExprInfo>, const_values }`，`let_tys` 随 M1.2 加。⚠ `ast.types` 里有从根不可达的孤儿节点（§1.2.2），侧表**按可达性填，别写 `assert!(全填满)`**。

现在 `src/sema/` 是 `mod.rs` / `error.rs` / `tables.rs` 三个文件；按 `ty.rs` / `symbols.rs` / `resolve.rs` 拆分是纯搬家，定在 **M1 加规则之前**做（[`arch.md`](arch.md) §0.6 已记）。

**几条口径**：

- **常量求值是名字解析的前置**：`types.md` 要求数组长度**按值比较**（`[i32; 4]` 与 `[i32; (4usize)]` 同型）⇒ `Ty` 里必须存**求值后的数**，所以 `resolve_type` 就要一个最小求值器（字面量 / 路径 / 负号 / 括号 / 布尔）。
- **`unreachable-checks` 不是一步**：**不可达代码默认仍全查**——千万别写成"不可达就跳过检查"（那反而会挂掉它）。place 可变性拆两半：`Category`（谁是 place）的**判据**在 M1.5 各臂顺手填；**沿路径传染 / 沿途可变性**留在 M2。
- **块尾规则已定**（块的值与类型 = 最后一条 `semi: false` 的表达式语句；末尾的块形式带 `;` ⇒ 值丢弃；非末尾的块形式无 `;` ⇒ 必须 `()`）：语料已钉死，规则表见 [`spec-mapping.md`](spec-mapping.md) §2.9。
- **`parse_stmts` 的"块内 item"故意不补**：[`spec-mapping.md`](spec-mapping.md):122 要求块内遇 `fn`/`struct`/`impl`/`use` 报错，现在靠原子分派兜底——**行为是对的**，补它要新加一个 `SyntaxErrorKind`（现有 `ExpectedItem` 渲染成"期望 … 之一"，而用户**恰恰写了 item**、只是位置错，报这句是反的），判分又只看退出码。只在将来给原子分派加关键字分支时才需要它。
- **参考实现就是 rustc 自己**：`crates/rx` 共 81 行、**零自定义检查** ⇒ 规范没写、语料没覆盖的语义细节，"Rust 怎么做"是最强默认；**要不要问助教先看语料命中率**（零命中 ⇒ 不影响分数 ⇒ 自己定完记进文档）。
- **探针命令**（想问"参考实现怎么判"时，改 `$RX` 里的程序直接跑）：

  ```sh
  printf 'use rx::core::*;\n\nfn f() -> i32 { { 1 } }\nfn main() {}\n' > /tmp/p.rx
  RX_SOURCE=/tmp/p.rx rustc --edition=2021 --target riscv32im-unknown-none-elf --crate-name=rx_test \
    -Awarnings -Aarithmetic_overflow -C overflow-checks=off -C panic=abort \
    -C symbol-mangling-version=v0 \
    --extern rx=target/reference/riscv32im-unknown-none-elf/release/librx.rlib \
    -L dependency=target/reference/riscv32im-unknown-none-elf/release/deps \
    --cfg rx_semantic --emit=metadata crates/rx/src/entry.rs -o /tmp/p.meta ; echo rc=$?
  ```

---

## 3. 暂留的疑问与难点

### 3.1 待确认（✅ = 测试点已答掉，不必再问）

> **已答且不再被别的文档按编号引用的 12 条（Q1–Q5 / Q7–Q9 / Q12 / Q13 / Q16 / Q19）原文搬去了 [`arch-phase1.md`](arch-phase1.md) §A**，编号不变。
> **✅ 已结案的留在下表**（Q6 / Q10 / Q11 / Q20 仍被别处按编号引用，改结论时回查这里）；**还开着的只有 Q14 / Q15 / 验收**。
> ⚠ 收敛得比预期快是**正常现象**：这些问题原本是"官方没说"，而**语料与评测机本身就是官方**——能拿它们回答的，一律不必再问助教。

| # | 问题 | 状态 / 影响 |
|---|---|---|
| **Q6** | `backend.md` 说 "No specific optimization is mandatory"，`tasks.md` 说六项必做优化"作为通过测试的点出现"——以哪个为准？排名公式与基线是什么？ | ✅ **评测机已公布公式**（[§2.0](#20-在线评测机httpsrxojsite)）：几何平均 × 逐用例 `基线 cycle ÷ 我们的 cycle`，基线 = Rust `-O0/1/2/3/s/z` 里正确且最低的 total。`tasks.md` 那六项**不是**"过测试的闸门"（测试点里也没有任何时间/体积阈值，只有 "timeout = 失败"）⇒ 它们的意义是**把分数从 1.0 往上推**，所以**依据仍是 [`tasks.md`](tasks.md)** |
| **Q10** | 规范自相矛盾：`grammar.md` 的上下文标点表只列 4 个（`&&` `>>` `>=` `>>=`），但 `operator-expr.md:108` 明说 `<<` 的前导 `<` 也要进泛型实参解析 | ✅ **测试点已把架吵完**：`parser/reject/cast-angle-bracket-precedence-*.rx` 两条负例只有"必须切 5 个"这个读法成立 ⇒ **按 5 个实现，不用再问**，但值得在周报里提一句（规范的表格漏了一行） |
| **Q11** | 块形式到底能不能当块尾？（`block-expr.md` 的 `Statements` 产生式与同文件例子/散文矛盾） | ✅ **语料已答，不必问**：正例 `semantic/blocks-if-and-never/acc-both-parser-representations-of-tails-and-return-as-never.rx` 直接要求**能**；反方向负例钉住"非末尾无分号的块形式必须 `()`"。⇒ 规范书的 `Statements` 产生式是唯一错点（Rust Reference 同处有条 Note 消歧，课程规范没抄）⇒ 规则表见 [`spec-mapping.md`](spec-mapping.md) §2.9 |
| **Q14** | 官方运行器怎么调 driver？`--stage=` / `--entry=` 的**拼写**有没有约定？ | ✅ **已答：根本没有"官方怎么调 driver"这回事**——运行器只执行 `config.mk` 里那五条**shell 命令**，driver 的 CLI 形状完全是我们的自由。`--stage=<lex\|parse\|semantic\|codegen\|optimization>` + `--entry=<crate\|expression\|typeRef\|item\|letStatement>` 就这么定了，**不必再问**。⚠ 真正要守的是**退出码**（0 接受 / 1 拒绝），以及 `--stage=ir` 不在取值里——`ir` 走的是 `--emit-ll` 旁路 |
| **Q15** | `parser` 的 442 条里 323 条是语法碎片，碎片入口的成功判据是不是"**解析完且吃满输入**"？ | 暂定：五个入口**一律要求消费到 `Eof`**，尾部有剩即语法错误。证据：`entry=crate` 的 `foo` 与 `entry=expression` 的 `f<X>()` 都只能靠"吃满输入 + 既有边界规则"拒掉 |
| **Q20** | 交付时官方运行器喂给 REIMU 的**文件表**是什么？ | ✅ **已答**：文件表就是 `-f {output},{runtime}`，`{runtime}` **是我们 `BUILD` 自己写出去的**（模板默认 `: > {runtime}` 留空）⇒ 不存在别人塞 `runtime.s` 的可能，**自足决策（决策 10）被证实安全**。选型与两条路的取舍见 §2.2 |
| **验收** | W4 的「**验收材料**」要交什么？ | ⚠ **至今没人定义过**（§1.3 的待办）——按 §4.1 的周报 / 答疑去问，别拖到 10/11 当周 |

**已决定、不再追问的两条（Q17 / Q18）**：**已被语料钉住的部分照钉住的做法实现**（`if break {}` = `if (break) {}`、`{p}.x = 10;` 是一条赋值语句）；**没被钉住的部分语料零命中 ⇒ 不影响分数**，维持与 `.g4` 一致的做法。以后遇到同类"规范书没写"的形状，一律：**先数语料命中数**。

⚠ **一条方法论提醒**：规范仓库在 9/19–9/20 连推了 10 个 commit（含关键变更）。**引用规范前先 `git pull` 再 `grep`**——文档里几处"规范没写"的旧结论就是这么过期的。

### 3.2 待未来攻克的难点与风险

| 难点 | 说明 | 何时必须解决 |
|---|---|---|
| **LLVM IR 是强制项** | W8 交付的 IR 要能被 Clang/LLVM 22 接受，**且是独立的一个 stage（60 条，非 0 分项）**。✅ 闭环已通（`make ll-run`）⇒ **printer 已产出 `.ll`**（本机 `ir` 60/60，形状见 [`arch.md`](arch.md) §2.3.5）。⚠ 判分用 **`-O0`**，没有优化器替我们兜底 | W5 |
| **lowering 开工的硬前置**（两块，都是小口子但挡在最前面） | **① sema 的口子已全部落完**（`fn_sig` / `value_to_impl` 随 `Checked` 交出去、`StructDef.name` 由 2a 造壳时填、`struct_def` / `kind_of` / `is_scalar` / **免 `Result`** 的 `size_of`·`align_of` 四个只读访问器、`src` 进 `program(ast, src, ck)`）、LLVM 类型那一笔已定（2026-10-13）：**IR 自有一套机器类型 `IrTy`**，值 / 常量 / 全局 / 签名填它，`TyKind` 一个变体没动、`TyArena` 从 lowering 起只读（[`arch.md`](arch.md) §2.2.1 末尾、[`arch-phase2.md`](arch-phase2.md) #63）。**② `src/ir/mod.rs` 的缺口**：**还缺**——`Module` 没有 `verify()`；**已补**——`InstKind::Nop`（墓碑）、`InstKind` / `Terminator` 的 `operands()` / `set_operand()`、`src/passes/{cfg,dom,mem2reg}.rs` 骨架（`is_promotable` / `place_phis` / `rename` / 支配树与 DF 仍是 `todo!`）、`InstKind::Phi`、`triple` / `data_layout`（printer 直接发）、七个 id 的 derive、`Global` / `Const` / `Linkage`、`Function` 的 `linkage` 与 `var_args`（`internal` 与 `printf` 的 `...`）、`ConstKind::Null`、`InstKind` 的 `Alloca` / `Gep` / `Cmp` / `Zext` / `Call` / `Callee` / `Memcpy`（聚合形参复制 / 赋值 / `clone`）、整套 `IrTy`。**下面这些对不上，写 lowering 之前先拿定主意**：① `InstKind` 的三个拼写是 `Binary` / `Unary` / `Cmp`，[`arch.md`](arch.md) §2.2.2 写的是 `Bin` / `Un` / `Icmp`（`Icmp` 与 LLVM 同名；**要么改代码要么改文档**）；② **arena 粒度**：现在是**模块级**的 `blocks` / `values` / `insts`，文档写的是"每函数一份 + `Function.use_def`"——**建议按文档改成每函数一份**（mem2reg / DCE / 寄存器分配全是"一次一个函数"，模块级 arena 逼着每个 pass 自带一张 `BlockId → Function` 的反查表，还得在 verifier 里额外查"值没串函数"；顺带一条：改成每函数一份之后，`ValueKind::Param` 里的 `func` 字段就冗余了——它现在唯一的作用就是补偿这个跨函数的 `ValueId`）；③ ✅ **sret 已进 `params[0]`**：`start_function` 统一压入 sret 的 `Param` 并顺移其余下标，`begin_fn` 转调它；entry 壳也由它一并建好，`lower_func` 复用而不另开（不然 `blocks[0]` 是没人进得去的孤儿块）。测试 `sret_is_param_zero` 与 `builtins::ensure_registers_the_shell_before_its_body` 钉着；④ ✅ **三个入口已拆**（`lower_place` / `lower_value` / `lower_into`，加两边共用的 `lower_agg_at`；`Lit` / `Unit` / `Path` / `Paren` / `Neg`·`Not` / `Binary` / `Cast` / `Ref` 已实现，其余变体仍是 `todo!()`；`lower_base` 的 `Load` 结果类型、`If` 的 else 分支两处笔误已修）；那句 `let` 的 `Alloca` 也一并落到 **entry**（`temp_slot` 走 `entry()`）——原先发在 `cur_block` 上，循环体里的 `let` 会每轮重开一次栈、mem2reg 也提升不了。**顺带修掉一处 sema 的顺序 bug**：`check_layouts` 原先排在 `check_fn_sigs` / `check_crate` 之前，而函数体里的 `&T` / `[T; N]` 是后两趟才第一次 `intern` 的 ⇒ 那些 `TyId` 的 `layouts` 永远是 `None`、`size_of` 的 `expect` 当场炸（`let r = &x;` 就够）；这一趟已挪到 `run()` 末尾（[`arch.md`](arch.md) §2.3.1 第 5 步）。⑤ **字面量的值：已落**（[`arch.md`](arch.md) §2.2.1 模板 2、[`arch-phase2.md`](arch-phase2.md) #68：**parser 算、存 AST 节点，sema 只定类型**）——算值的循环提到 `lexer.rs` 成为 `parse_int_digits`，`Lit::Int` / `ConstValueKind::Int` 各加 `value: i64`，parser 三处调用点当场算，`sema::eval_int_literal` 退化成 `lit_ty(suffix, expected)`，`ir/lower.rs` 里抄的那份已删。⚠ 留着的尾巴：`digits` 这一格现在**没有读者**（值已算出、后缀另存），要不要删由你定；`i32/u32/isize/usize` 这四个后缀名的清单仍在 `lexer.rs:64`（判后缀）、`sema/mod.rs:919`（后缀 → `TyKind`）、`sema/mod.rs:527`（`declare_protected_names` 播种原语类型）各一份，可提成一张表让后两处共用（`bool` 只在播种那份里，需要按"是不是整数"过滤）（零尺寸形参 `fn f(x: ())` **不是缺口**：`()` 只在结果位置合法、形参位是 UB ⇒ 不进任何测试，`begin_fn` 不必为它做什么。见 [`spec-mapping.md`](spec-mapping.md) §4。）**一处已消**：`begin_block` 曾恒返回 `BlockId(0)`，现在的 `len() - 1` 已对 | W5 一开始 |
| **内建与 derive 的 lowering**（`Box` / `Vec` 的正例全走这条） | **架构已定**（[`arch.md`](arch.md) §2.3.2 六、[`arch-phase2.md`](arch-phase2.md) #69–#73）：十种 `Builtin` 的分派、`@__rx.__h.<kind>.<mangle>` helper 符号族、四个 helper 的 ABI 与算法（clone 分 `Box` / 非 `Box` 两种签名）、四个运行时包装的体、`@main` 包装、惰性工作队列都写明；骨架在 `src/ir/builtins.rs`。**已落**：`@__rx_alloc`、三个 IO 运行时包装、`@main` 收尾、`ArrayLen`、`ContainerNew(Vec)` 与 `ContainerNew(Box)`、四类 helper body 与分派（clone/eq/push/remove）、聚合 `==`/`!=`、调用分派（`lower_call` / `lower_method`、`Callee::Direct` + sret）与 `program` 的 `drain`。**Vec 下标已接**（`lower_place` 的数组 / `Vec` 两支）。`src/ir/` 的验收用例已全部解 ignore 并通过。⚠ `heap.md` 钉死了 `remove` 保序、越界不算（UB、不查）与"容量不可观测"⇒ 增长策略（`cap * 2`）随我们 | W5–W8 |
| **判分机上跑不了 `RUN` 就全盘皆输** | ✅ ① 已探明：**判分机没有 `riscv32im-unknown-none-elf`** ⇒ 参考实现不可用（§2.2）。❓ ②③ 仍未知：`vendor/REIMU` 会不会随子模块一起 clone、`xmake` 在不在（判分机 About 页只列了 Rust / GCC / antlr4 这些**语言工具链**，**没提 REIMU 或 xmake**）。**这两条现在不挡路**——要走到 `RUN` 得先有能过 clang 的 `.ll`，那是 W5–W8 之后的事；按 §4.1 的周报邮件问一次即可。**真不行时的退路**：把 REIMU 源码或预编译二进制 vendor 进仓库（自足，不依赖判分机预装） | W5 问，W12 前必须落实 |
| **267 个负例才是真分母** | `lexer` 23 + `parser` 77 + `semantic` **167**。正例靠"能解析"就能过，负例必须**真的检查**——而且**崩/超时/被信号打死统统算失败** | 全程 |
| **167 个 semantic 负例集中在少数几条规则上** | 最大的五个目录合计 **58 条**：`namespace-errors` 15 · `vec-index-mutability` 14 · `invalid-impls-and-generics` 11 · `copy-clone-and-equality` 9 · `constant-errors` 9——**这几条规则写不完，W8 就打不满** | W5–W8 |
| ~~五个解析入口的官方调用方式未知~~ | **已消**（Q14）：运行器只执行 `config.mk` 的 shell 命令，`--entry=` 的拼写由我们自己定，`scripts/stage_test.py` 直接传 | ✅ 已关 |
| **`use rx::core::*;` 一行不落地** | 每份程序都有这行，但 `use` **解析后整体丢弃**（规范明文 + 测试点印证）⇒ 内建 `get_i32` 等**必须按名字直接认**，不能指望导入绑定 | W5–W8 |
| **图着色寄存器分配 + 溢出处理** | 优化阶段最重的一块；先用线性扫描兜底正确性 | W13–W16 |
| **支配树 / 支配边界** | mem2reg 算 phi 插入点的前置，也是循环优化的基础 | W5–W8 |
| **单人开发，无并行冗余** | 每阶段结束打 tag，保证任何时刻都有一个可交付版本 | 全程 |
| **W4 交付的不只是 parser** | `lexer` + `parser` 已达成，但 W4 还含 **Code Review**（§4.2 自查）与「验收材料」——后者至今没人定义过要交什么（§3.1） | W4（10/11） |
| **`codegen` / `optimization` 两个 stage 还是占位** | `main.rs` 里那两个 stage 现在只报"未实现" | W9 前 |

---

## 4. 每周例行与工程规范

### 4.1 每周例行（固定动作，别忘）

- **邮件答疑记录**：每周强制提交；没有提问也要发一封说明"本周无记录"
- **线下答疑**：预计每周一次，周四晚翁老师课后
- **考试**：W4 / W8 / W12 / W16
- **Code Review**：至少 4 次；每次前跑 §4.2 自查清单
- **跑测试点并记通过率**（§2.1）：每周记一次各 stage 的 x/y，**挂在周报里**——这是唯一能提前发现"要交白卷"的信号

### 4.2 工程规范（为 Code Review 服务）

- 一个功能一个 commit；分支开发；每阶段结束打 tag（`ast` / `ir` / `codegen` / `optimize`）
- **`tests/official/` 与 `scripts/stage_test.py` 是只读的**：官方语料与它的 runner 一律不碰、不改取数范围。自己造的临时用例放 `/tmp/rxcheck/` **本地跑**，**不搬进 `tests/custom/`**——`stage_test.py` 只扫 `tests/official/`，放进去是死的（不会被执行），要让它跑起来就得改 runner，为一个不判分的用例动官方测试不值得。
- 每个模块顶部写清职责与数据流；关键算法（mem2reg、支配树、图着色等）注明出处
- 提交前本地跑全量测试脚本，CI 绿了再推
- 红线：**对数据点特判**、**参考他人代码**（抄袭判定无例外）
- **AI 使用边界**（落实 `CLAUDE.md`）：
  - ✅ 可以用：设计讨论、规范条款解读、代码审查、找 bug、辅助脚本、写文档
  - ❌ 不可以：整段代写 lexer / parser / AST / 后续 pass；直接粘贴 AI 产出的整文件
  - 每次 Code Review 前自查：能否独立讲清每一行为什么这么写（Review 会问）
