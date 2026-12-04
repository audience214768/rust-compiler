# 规范 → 代码施工图

> 语言规范在 `../../rx-compiler-specification`，**在线版** <https://acmclasscourse-2025.github.io/rx-compiler-specification/>——**能全文搜索**，规范原文请直接查它，本文一律不再转抄。
>
> 本文只留**网页搜不到的东西**：
>
> 1. **实现算法**——规范说"要做什么"，不说你该怎么写（§1、§8）
> 2. **产生式 → 你的函数名**——规范只有产生式名，没有 `parse_xxx`（§2、§3）
> 3. **UB / 必须报错的边界**——分散在两章，"哪些进负例测试"是提炼（§4）
> 4. **测试闭环与定型规则**（§5–§7）
>
> 排期见 [`plan.md`](plan.md)，架构与数据结构见 [`arch.md`](arch.md)。
> **一阶段的推导过程、参考实现对比、语料证据明细**已搬到 [`spec-mapping-phase1.md`](spec-mapping-phase1.md)（编号与本文一一对应）；本文只留二阶段还要读的结论。
> 查规范时的权威顺序：`undefined-behavior.md` 的两张表 > 各章 ` ```grammar ` 代码块 > 散文（**冲突时以产生式为准**）。

## 0. 规模

| 项 | 数量 | 备注 |
|---|---|---|
| 产生式总数 | **121** | 用脚本从 52 个 ` ```grammar ` 块抽出 |
| 其中词法规则（全大写名） | 28 | 大半是 `BIN_DIGIT` 这类字符类，不用写代码 |
| 其中语法产生式（混合大小写） | **93** | 这才是 parser 的实际工作量 |
| `@root` 产生式 | 4 | `WHITESPACE` / `COMMENT` / `Token` / `Crate` |

---

## 1. 词法实现算法

词法**规则**（空白只有 4 种、注释可嵌套、标识符允许前导下划线、38 strict + 13 reserved 关键字、`_` 单独是标点、`'a'` 必须报错…）全部能搜到，见 `whitespace.md` / `comments.md` / `identifiers.md` / `keywords.md` / `tokens.md`。本节只留**规范没给做法**的两处。

### 1.1 整数字面量的后缀切分

规范要求 `"Preserve the digits and suffix without requiring the magnitude to fit a host integer."` ⇒ **不要**解析成 `i64`/`u64` 再溢出报错，保留数字串 + 后缀，范围检查推迟到语义阶段。于是词法阶段唯一的难点是**把后缀从数字串里切出来**：

1. 先吃最大 `[A-Za-z0-9_]` 串；
2. 若该串以 `i32`/`u32`/`isize`/`usize` 之一结尾，且**去掉后缀后的前缀是该进制的合法数字串**，则前缀是数字、结尾是后缀；
3. 否则整个串都必须是该进制的合法数字串；不是则报错。

**"合法数字串"**：每个字节都是该进制的数字或 `_`，且**至少有一个该进制的数字**。

这就是产生式 `(DIGIT|_)* DIGIT (DIGIT|_)*` 的字面翻译，所以**下划线数量不限、开头结尾都允许**——`0b____1` / `123_` / `0xff__isize` 全合法。别读成"最多在结尾多一个 `_`"：那是比产生式窄的错读，`123__i32`、`0b1__u32` 其实也都合法。空串自然不合格，所以"前缀后至少一个数字"（`0x` / `0b_` 报错）也由这一条一并管住。

⚠ `0x01_f32` 是**十六进制整数**（`f`/`3`/`2` 都是 HEX_DIGIT），**不是浮点**；`-` 是独立运算符 token，`-2147483648i32` 是 `-` + 一个字面量。验证表见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §1.1。

### 1.2 标点与上下文切分

44 个标点按**最长匹配**（清单见 `tokens.md`），于是 `>>` 是**一个** token；但 `Vec<Vec<i32>>` 里它是两个独立的 `>`。规范明确允许"lexer 发合并 token、parser 按上下文消费前缀"，**但没说怎么消费**。做法：

**原地改写 `Vec<Token>` 的当前格，`pos` 不动。** 把 `Shr` 那一格改成 `Gt`、span 起点 +1，下一次 `peek()` 看到的就是 `Gt`，剩下的那个 `>` 还在原地等着。

```
改写前  toks[7] = { kind: Shr, span: 10..12 }     // 文本 ">>"
                          ↓ 消耗掉第一个 '>'
改写后  toks[7] = { kind: Gt,  span: 11..12 }     // 文本 ">"
```

需要切的 **5 个**：

| 切前 | 切后 | 用在哪 |
|---|---|---|
| `AndAnd` | `And` | `&&i32`（引用类型）、`&&x`（前缀借用） |
| `Shr` | `Gt` | 关闭嵌套泛型实参 `Vec<Vec<i32>>` |
| `Ge` | `Eq` | 泛型实参后紧跟赋值 `Vec<i32>=x` |
| `ShrEq` | `Ge` | 关两层泛型实参后赋值（切两次：`ShrEq`→`Ge`→`Eq`） |
| `Shl` | `Lt` | 见下方"规范矛盾" |

> **规范自身矛盾**：`grammar.md` 的上下文标点表只列 4 个（`&&` `>>` `>=` `>>=`），但 `operator-expr.md` 明说 `<<` 的前导 `<` 也要进泛型实参解析。**本实现按 5 个做**（成本一样），结论与依据见 [`plan.md`](plan.md) §3.2 Q10。

**为什么必须一次性收集 `Vec<Token>`**：流式 lexer 没法回头改已经产出的 token（顺带好处：词法错误在 parser 启动前一次报完）。

**唯一的坑**：单字符的 `Gt`/`Lt`/`And` **绝不能**送进切分逻辑，否则会造出 `start == end` 的空 token，`bump` 死循环。所以要有三个 wrapper 先判"当前是单字符还是合并 token"。

（CRLF→LF 归一化必须在 lexer 启动之前：`TokenKind` 无载荷、靠 Span 切源码，**切出来的 span 必须与 driver 归一化后的那份字节缓冲区对齐**，否则 span 累积错位。不是「lexer 与 parser 各持一份字符串」——全程只有一份缓冲区在接力。见 [`arch.md`](arch.md) §0.4。）

---

## 2. 语法产生式 → parser 函数

产生式原文查在线版的 `grammar-summary.md`（全部产生式的汇总页）。下表左列是规范名，右列是**你的函数**——映射与合并方式是实现决定，规范里没有。

### 2.0 五个解析入口（2026-09-22 加）

`parser` stage 的 442 条测试点里 **323 条是语法碎片**，靠 manifest 的 `metadata.entry` 说明从哪个入口解析。⇒ **前端对外有五个入口函数**，`parse_crate` 只是其中之一：

| `metadata.entry` | 条数（正/负） | 入口函数 | 入口语义 |
|---|---|---|---|
| `crate` | 119（47 / 72） | `parse_crate()` | `item*` + 强制 `Eof`（§2.1） |
| `expression` | 181（176 / 5） | `parse_expression()` | 一个 `Expression` + 强制 `Eof`（§2.10） |
| `typeRef` | 101（101 / 0） | `parse_type()` | 一个 `Type` + 强制 `Eof`（§2.7） |
| `item` | 28（28 / 0） | `parse_item()` | 一条 `Item` + 强制 `Eof`（§2.1） |
| `letStatement` | 13（13 / 0） | `parse_let()` | 一条 `LetStatement` + 强制 `Eof`（§2.9） |

⇒ **规则：一个产生式一个函数**。真实现是 `impl Parser` 上的方法，`pub fn parse_xxx(src)` 只是"起 lexer + 调它 + `finish()`"的薄壳；这五个入口函数本来都在（都是 `parse_crate` 内部的递归环节），**不要再单开一层 `parse_xxx_root`**——那层只在"入口要的东西和递归函数不一样"时才有理由，现在五个入口一个都没有。

**"强制 `Eof`"是五个入口的统一约定**，不是 `parse_crate` 的专利：解析完必须停在 `Eof`，尾部有剩余 token 即语法错误。上表那 5 个 `expression` 负例全靠这条 + §3 的既有规则拒掉（`f<X>()`、`false == false == false`、`false == 0 < 2`、`a as usize < 4`、`a as usize << long_name`）。

⚠ **入口必须由命令行显式传入，不能"挨个入口试一遍"**：`parser/reject/path_item_without_excl-….rx` 内容就是 `foo`，`entry=crate` 时该拒，而 `expression` 入口会把它当路径表达式**正常收下** ⇒ 负例被判成通过。完整理由见 [`arch.md`](arch.md) §1.3.6。

### 2.1 Crate / Item

| 规范产生式 | 实现 |
|---|---|
| `Crate` | `parse_crate()` = `item*` + **强制 EOF**（没有 EOF 则尾部垃圾不报错） |
| `Item` | `parse_item()` 按首个 token 分派：`use` / `fn` / `#[` / `struct` / `const` / `impl` |
| — | **item 不能出现在表达式块里**，所以 `parse_stmts` 遇到 `fn`/`struct`/`impl`/`use` 要报错而不是递归下去 |

**`Item` 里没有 enum**：`enum` 是 strict 关键字但它导出的构造在 Language subset 的排除表里。`enum` 关键字要认，`enum` 声明要作为语法错误拒绝。

### 2.2 use 声明

| 规范产生式 | 实现 |
|---|---|
| `UseDeclaration` | `parse_use()` |
| `UseTree` | `parse_use_tree()`，递归（brace group 里还是 `UseTree`） |
| `UsePath` / `UsePathSegment` | `parse_use_path()` / `parse_use_path_seg()` |

- 语法要**完整支持**：glob `*`、嵌套花括号、尾逗号、`as` 别名（含 `as _`）、前导 `::`。
- **解析后整个声明丢弃**：不做导入解析、不加名字、不查冲突、不生成 IR。
- `UsePath` 与 `PathInExpression` 是**两套独立语法**：use 里允许 `crate`/`super`/更深路径，类型/表达式路径不允许。

**唯一的算法坑：一个 `::` 归 `UsePath` 还是归 `UseTree`**（2026-09-24 定）。规范里 `::` 出现在两处、
写法完全一样——`UsePath` 的分隔符（`a::b`）与第一支的 `(UsePath? `::`)`（`foo::*`、`foo::{a}`），
而后者允许 `UsePath` 为空（`use ::*;` / `use ::{};`）。判据只有一条：

> **段后的 `::` 当且仅当「它后面那个 token 起得了段」时属于 `UsePath`**；起不了（`*` / `{` / `;` / 整数字面量 / `.` / `as`）
> ⇒ 它是 `UseTree` 的分隔符，`parse_use_path` 必须**留住不吃**，交给 `parse_use_tree` 收尾。

⇒ `parse_use_path` 的循环条件**不能**是 `while self.eat(PathSep)`（那会吃掉 `foo::*` 的 `::` 再要一个段，
`use rx::core::*;` 直接挂），必须 `while self.at(PathSep) && starts_use_path_seg(self.nth(1))`。
同一条判据也决定 `parse_use_tree` 的分支：**这一支收在 `*`/`{` 上（第一支）还是收在名字上（第二支）**——
`cur` 是 `*`/`{`，或 `cur` 是 `::` 且 `nth(1)` 是 `*`/`{`，就生成第一支。纯 LL(2)，不用回溯。

### 2.3 函数

| 规范产生式 | 实现 |
|---|---|
| `Function` + `FunctionReturnType` | 一个 `parse_function()`；`const?` / `pub` / `unsafe` / `extern` **都不存在** |
| `FunctionParameters` | `parse_function_params() -> Result<(Option<Receiver>, Vec<Param>), _>`，见 §2.3.1 |
| `SelfParam` + `ShorthandSelf` | `parse_self_param() -> Result<Receiver, _>`，见 §2.3.1 |
| `FunctionParam` | `parse_param()` = `IdentifierBinding` + `:` + `Type`（`mut x: i32` 合法） |

- `WhereClause` 在返回类型之后；**没有返回类型时紧跟在参数表之后**。
- 省略返回类型 = `()`。参数与接收者后都允许尾逗号。
- `GenericParams?`（`<'long: 'short, 'short>`，只可能含生命周期参数）与 `WhereClause?` 解析后**整体丢弃**，AST 里没有对应字段。语料里 fn 上的 `where` 只有一条（`semantic/lifetimes-and-use/acc-lifetimes-and-unused-valid-import-aliases-do-not-affect-rx-resolution.rx`，注意它末尾带尾逗号）。

#### 2.3.1 参数表：怎么认出接收者、循环怎么写（2026-09-22 定，逐字对规范）

规范原文（`items/functions.md:11-21`）：

```
FunctionParameters ->
      SelfParam `,`?
    | (SelfParam `,`)? FunctionParam (`,` FunctionParam)* `,`?
SelfParam -> ShorthandSelf
ShorthandSelf -> (`&` Lifetime?)? `mut`? `self`
FunctionParam -> IdentifierBinding `:` Type
```

外加 `statements.md:12`：`IdentifierBinding -> 'mut'? IDENTIFIER`。

**Rx 没有 TypedSelf**（全规范 grep `TypedSelf` 零命中）⇒ `self: Box<Self>` 是**语法错误**，`Receiver { by_ref, mutable }` 两个 bool 够用。⇒ `mut` 是 `self` 与普通参数唯一重叠的前缀，整个参数表只有**一个**位置需要看第二个 token：

| 首 token | 是 SelfParam？ | 是 FunctionParam？ | 看第二个？ |
|---|---|---|---|
| `SelfValue` | ✔ | ✘（普通参数得是 `Ident`） | 不用 |
| `And`（`&`） | ✔ | ✘（`IdentifierBinding` 不以 `&` 开头） | 不用 |
| `Mut` | ✔ `mut self` | ✔ `mut x: i32` | **要**：`nth(1) == SelfValue`？ |
| `Ident` | ✘ | ✔ | 不用 |
| `RParen` | ✘ | ✘ | 不用（表空了） |

⇒ 判定写成 `at_self_param(&self) -> bool`，**只看不动游标**（判定函数一律不许有副作用）：`SelfValue | And => true`、`Mut => nth(1) == SelfValue`、其余 `false`。**`&` 那一支不需要回溯**——产生式已经把歧义消掉了，照抄即可；写成"先按 self 试、失败再按参数试"反而引入游标回退，破坏 `pos` 单调不减这条唯一契约。

**`parse_function_params` 的循环**照产生式直译：

```rust
self.expect(TokenKind::LParen)?;
if self.at_self_param() {
    recv = Some(self.parse_self_param()?);
    if !self.at(TokenKind::RParen) { self.expect(TokenKind::Comma)?; }  // `fn f(self)` 无逗号也合法
}
while !self.at(TokenKind::RParen) && !self.at(TokenKind::Eof) {
    //                          ^^^^ Eof 那半句是保命：`bump` 在 Eof 上不推进 `pos`，
    //                               截断输入会让这个循环空转，而判分口径里超时 = 失败
    params.push(self.parse_param()?);
    if !self.eat(TokenKind::Comma) { break; }   // 尾逗号：吃不到逗号就必须已经到 `)`
}
self.expect(TokenKind::RParen)?;
```

`parse_self_param` 就是 `ShorthandSelf` 的逐字翻译：`eat(And)` →（若 `by_ref`）`eat(LifeTime)` 丢弃 → `eat(Mut)` → `expect(SelfValue)`。

**零特判**：正例 `parser/accept/param_list-e6e46cd27a.rx` 一份文件同时覆盖空表 / 单参 / 尾逗号 / 双参；六条负例全是"少一个具体符号 ⇒ `Expected(TokenKind)`"（明细与参考实现对比见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.3.1）⇒ **不要为负例写特判**，也**不要为接收者写"先试再回溯"**。

**两件不在 parser 里做的事**：`self` 出现在**顶层 fn**（非 `impl` 内）语法上合法——`functions.md:24` 的 "Top-level functions accept only ordinary parameters" 是**语义**规则，对应负例是 `semantic/namespace-errors/rej-a-top-level-function-cannot-have-a-receiver.rx`，归 sema 管，parser 照收。参数 `mut` 撞同名 const（`functions.md:30`）是明文 UB，直接不管。

### 2.4 生命周期与泛型参数

| 规范产生式 | 实现 |
|---|---|
| `GenericParams` / `GenericParam` / `LifetimeParam` | `parse_generic_params()`——**只可能含生命周期参数**，没有类型参数 |
| `Lifetime` / `LifetimeBounds` / `TypeParamBounds` / `TypeParamBound` | `parse_lifetime()` / `parse_lifetime_bounds()` |
| `WhereClause` + 3 个子产生式 | `parse_where_clause()`；`parse_where_clause_item() -> Result<()>`，两个分支按"`:` 前是生命周期还是类型"分派；循环 `while !at(LBrace) { parse_item()?; if !eat(Comma) { break } }`，**支持尾逗号** |

`WhereClause` 的列表**没有自己的终结符**——`Parser.g4:104-106` 是 `WHERE (whereClauseItem (COMMA whereClauseItem)* COMMA?)?`，读完最后一个 item 就结束了。终止条件由 parser 自己判，**取宿主那个 `{`**（FOLLOW）：三个宿主（fn / struct / impl）后面都是 `{`，且 `{` ∉ FIRST(`WhereClauseItem`) ⇒ 不会和「新 item 开始」撞车。两个前提与「为什么不用 FIRST」见 [`arch.md`](arch.md) §1.3.7。语料明细见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.4。

**关键点**：泛型**参数**只有生命周期，但泛型**实参**（`GenericArgs`，§2.8）含具体类型。这份语法必须能解析，然后**整体丢弃生命周期**（`grammar.md` 的 "Syntax that may be discarded after parsing"）。丢弃是编译器内部步骤，去掉生命周期注解后剩下的文本**不必**是合法 Rust。

### 2.5 struct / const / impl

| 规范产生式 | 实现 |
|---|---|
| `Struct` / `StructStruct` | `parse_struct()`（**无 tuple struct**） |
| `StructFields` / `StructField` | `parse_struct_fields()` |
| `ConstantItem` | `parse_const()`——**类型与初始化器都必需**（旧规范里 `=` 可选，现已强制，坑消失） |
| `Implementation` / `InherentImpl` | `parse_impl()`；注意目标位置是 `Type` 不是 `TypePath`，所以 `impl (S)` 合法 |
| `AssociatedItem` | 原先设计是单开 `parse_associated_item()`；**实现在 `parse_impl()` 的循环里就地两路分派**（只有这一处用它，不单开函数） |

- **只有 inherent impl**，没有 `impl Trait for Type`。
- 一个 struct 可以有**多个 impl 块**；所有 impl 共享同一个关联值命名空间（重名 = 编译错误，语义阶段查）。
- ⚠ **关联项循环退出后必须 `expect(RBrace)`**（`parse_struct` 是同形写法，改一个记得对一眼另一个）。漏掉它的后果不是"少报一个错"而是**两个方向同时错**：`}` 漏给 `parse_items` 当新 item 解 ⇒ `impl S {}` 被**拒**、而截断的 `impl S {` 反而**通过**。442 条语料拦不住这个形状（`reject/` 里零个 impl 用例），靠单测 `impl_block_must_close` 兜；踩坑记录见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.5。

### 2.6 属性

| 规范产生式 | 实现 |
|---|---|
| `OuterAttribute` / `DeriveAttribute` / `DeriveName` | `parse_outer_attributes()`，返回 `Vec<Derive>` |

这是**属性语法的全部**。内层属性 `#![...]`、其他属性名、其他 derive 名都不支持。属性**只能出现在顶层 named-field struct 之前**（`pub fn f()` 前的 `#[...]` 要报错）。derive 列表可为空、可有尾逗号。

**三种"非法 derive"分两处报**（2026-09-24 定，理由与语料证据见 `arch-phase1.md` §5.2.2）：

- **名字不在那四个里**（`#[derive(Foo)]` / `#[derive(Debug)]`）= **parser 的语法错误**。`DeriveName` 是**闭集**产生式（`Copy | Clone | PartialEq | Eq`，不是 `IDENTIFIER`）⇒ AST 用 `enum Derive`，这种输入不可表示。
- **重复**（同一属性内 / 跨属性）与**能力不满足**（`Copy` 缺 `Clone`、`Box` 挡 `Copy`、逐字段检查）= **语义阶段**。语料 `rej-repeated-*` 与 `copy-clone-and-*` 全部标 `stage: semantic`。
- `derive` 本身**不是关键字**（`keywords.md` 的 strict 38 + reserved 13 都没有它）⇒ 只在 `#[` 后那一处按文本比，别处照旧是普通标识符。

### 2.7 类型

| 规范产生式 | 实现 |
|---|---|
| `Type` / `TypeNoBounds` | `parse_type()` = `(`…`)` \| path \| `&`… \| `[`…`]`（**只有这几支**） |
| `ParenthesizedType` / `UnitType` | 在 `parse_type()` 里看 `(` 后是不是 `)` |
| `ReferenceType` | 在 `parse_type()` 里；`&&T` 用 §1.2 的 `&&` 切分 |

**`Box<T>` / `Vec<T>` 不是独立产生式**——它们是带 `GenericArgs` 的 `TypePath`，由名字解析认出（`types/heap.md`）。

### 2.8 路径

| 规范产生式 | 实现 |
|---|---|
| `PathInExpression` + 2 子产生式 | `parse_path_expr()` |
| `TypePath` + `TypePathSegment` | `parse_type_path()` |
| `GenericArgs` + 2 子产生式 | `parse_generic_args()`，两支共用 |

四个易错点：

1. **段数：语法不限，但「语义上 ≤2 段」是推断、不是规范明文**（推导见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.8）。
   ⇒ 因为是推断而非明文，**将来若要在 parser 拒掉 ≥3 段，不必为"偏离语法"辩护**：`undefined-behavior.md` 明文允许 *Unsupported syntax may be rejected at the language-subset boundary even if the supplied parser recognizes it*。
2. **解析形态是四种（不是两种），而且 `self` 别漏**：`PathIdentSegment` 的三个备选是 `IDENTIFIER`、`self`、`Self`。`self` 是**值位置**的 1 段路径，解析到 receiver 这个值——**不走作用域查绑定**，和普通无限定名不是同一张表（见 `names.md` 的命名空间表）。把两者合成一支，名字解析就会漏掉 receiver。
3. **表达式路径的 turbofish 是必需的**：`PathExprSegment` 里 `::` **不是可选**，所以只写 `Box::<i32>::new`，`Box<i32>::new` 不合法（会被解析成比较）。类型路径反之：`TypePathSegment` 的 `::` 可选，`Box<i32>` 与 `Box::<i32>` 都合法。
4. **实参里生命周期在前、类型在后**，允许尾逗号，类型实参可递归嵌套任意具体类型：`Vec<Box<[i32; 4]>>`。
5. **规范的三层名字要一一落到 AST 类型上**（是嵌套三层，不是一回事）：

   | 规范 | AST（`ast.rs`） |
   |---|---|
   | `PathInExpression -> PathExprSegment (:: PathExprSegment)*` | `Path { segments: Vec<PathExprSegment>, span }` |
   | `PathExprSegment -> PathIdentSegment (:: GenericArgs)?` | `PathExprSegment { name, args, span }` |
   | `PathIdentSegment -> IDENTIFIER \| self \| Self` | `PathIdentSegment { Ident(Name), SelfValue, SelfType }` |

   `Path` 是三种路径（表达式 / 类型 / 常量）共用的形状，所以不叫 `PathInExpression`。类型路径的 `TypePathSegment`（`::` 可选）与表达式路径的 `PathExprSegment`（`::` 必需）**共用**同一个 `PathExprSegment` 类型——`args` 只记「有没有实参」，不记「写没写 `::`」，而这个差别不影响任何语义（`Box<i32>` 与 `Box::<i32>` 同义），`::` 的必需性由 parser 保证。

   ⚠ **方法名和字段名的落点与路径不同**，见 §2.10。

### 2.9 语句与块

| 规范产生式 | 实现 |
|---|---|
| `Statement` | `parse_stmt()` |
| `LetStatement` + `IdentifierBinding` | `parse_let()`——**类型可选（有推断）、初始化器必需** |
| `ExpressionStatement` | `parse_expr_stmt()`，拆两支 |
| `Statements` | `parse_stmts()` = `statement* expressionWithoutBlock?`（吸收规范里三条冗余分支） |
| `BlockExpression` | `parse_block()`——直接产出 `ExprKind::Block` 节点（**块就是表达式**），四个块位置都存它的 `ExprId` |

**块尾规则**：`ExpressionStatement` 必须拆两支——`ExpressionWithoutBlock` **必须带 `;`**，`ExpressionWithBlock`（`{...}` / `if` / `while` / `loop`）的 `;` 可选。否则 `{ a; b }` 的尾表达式判断会错：`{ a; b }` 合法（`b` 是块的值），`{ a }` 里 `a` 是尾表达式也合法。

⚠ 块形式那一支不带 `;` 时**后面还能再跟语句**（`if true {} else {} -1;` 是两条语句；`parser/accept/block-expr-statement-vs-expr-9daf5fa6c1.rx` 的 `fn t4()` 里 `if true {…} else {…}` 后面紧跟 `()` 同理；`semantic/…/rej-a-non-final-block-statement-without-semicolon-must-be-unit.rx` 是**语义**负例，parser 必须接受它）⇒ 循环**不能**见到"没吃到 `;`"就收工，详见 §2.9 中间那张四档表。

⇒ 推论：**`Stmt::Expr` 必须如实记录 `semi: bool`**，不能"反正都是语句"就丢掉。**parser 不要替语义分析丢信息。**

**块尾的语义规则**（M1 用；2026-09-24 由测试点 + 直接跑参考实现两条路各自钉死）：

| 形状 | 结论 | 依据 |
|---|---|---|
| 末尾一条 `semi: false` 的表达式语句 | **它就是块的值与类型** | 正例 `semantic/blocks-if-and-never/acc-both-parser-representations-of-tails-and-return-as-never.rx`：`fn f(x: i32) -> i32 { … { v * 2 } }` |
| 无尾（空块，或末尾是带 `;` 的语句） | `()` | `block-expr.md`：无尾表达式且正常结束 ⇒ `()` |
| 末尾的块形式**带 `;`** | 值丢弃，**不必是 `()`** | 实测 `fn f() { { 1 }; }` 接受 |
| **非末尾**的块形式**无 `;`** | 必须 `()`，否则报错 | 负例 `…/rej-a-non-final-block-statement-without-semicolon-must-be-unit.rx`（实测同形 `fn f() { { 1 } let x = 2; }` ⇒ E0308） |
| 全路径 diverge（`return` / `break` / `loop {}`） | `!`，可当任何类型 | 正例 `acc-…-return-as-never.rx`、`unreachable-checks/acc-nested-break-…rx` |

⚠ 规范书 `block-expr.md:7-10` 的 `Statements` 产生式把块尾写成只许 `ExpressionWithoutBlock`，**漏了块形式那一支**——上表第一行与 `block-expr.md:23-26` 自己的例子才是对的（缺陷已记 [`plan.md`](plan.md) §3.2 Q11，周报提一句即可）。

**块形式表达式语句的边界规则**（`statements.md` §Statement boundary，**规范要求 parser 必须实现**）：

> 在解析表达式语句的位置，外层是块形式的表达式**就此完成**，不再贪婪吞掉后面的中缀运算符。在初始化器等"值表达式"位置则照常继续。括号可强制普通表达式上下文。

```rust,ignore
let value = if true { 10 } else { 20 } - 1;  // 初始化器 = 整个减法
if true {} else {} -1;                       // if 语句，然后 -1 表达式语句
(if true { 10 } else { 20 }) - 1;            // 一条表达式语句
```

**实现的实质不是"改语法"，而是同一段表达式代码带不同的限制进来，区别只有爬不爬升**：

| 上下文 | 限制 | 行为 |
|---|---|---|
| 语句位置 | `STATEMENT`（`prefer_stmt: true`） | 原子 + 后缀；**后缀跑完后若仍是块形式才不爬升** |
| 值位置（初始化器、实参、数组元素、字段值、块尾、括号内、中缀右侧…） | `VALUE` | 原子 + 后缀 + **爬升**（无条件） |
| `if` / `while` 的条件 | `CONDITION`（`forbid_structs: true`） | 同值位置——**照常爬升**，只多一条"路径后不认结构体字面量"（§2.9 末段） |

⚠ **"不爬升"不是无条件的——判据是后缀跑完之后 lhs 还是不是块形式。** 规范原文（`statements.md`）说的是「an expression with an **outer** block form terminates the statement immediately」，并且紧接着补了一句「postfix field accesses or method calls **may continue directly after a completed block expression**」，例子就是 `{ make() }.value;`。

判分语料里有三条铁证，其中最后一条是 W5 的真判分点：

| 用例 | 内容 | 逼出的规则 |
|---|---|---|
| `parser/accept/expression_after_block-*.rx` | `{p}.x = 10;` | 后缀 `.x` 之后 lhs 不再是块形式 ⇒ **爬升恢复**，`= 10` 照吃 |
| `parser/accept/binop_resets_statementness-*.rx` | `fn f() { v = {1}&2; }` | **中缀右侧按值位置解**（语句性在运算符右侧被重置） |
| `semantic/blocks-if-and-never/acc-both-parser-representations-of-tails-and-return-as-never.rx` | `if true {} else {}` 换行 `-1;` 与 `let y = if true {10} else {20} - 1;` 同处一份 | 前者**两条语句**、后者**一个表达式** ⇒ 「不爬升」和「总是爬升」两个偷懒版**会挂在同一个文件上** |

⇒ `parse_stmt()` 是三分支：`;` → 空语句；`let` → let 语句（`;` 强制，`expect(Semi)`）；否则走语句位置的表达式入口 `parse_expr_stmt()`，**`;` 的强制性由它事后判**（下表）。

**不需要"看首 token 决定走哪个入口"那层路由**（2026-09-23 删）：块形式只能来自那 4 个块形式原子（`{` `if` `while` `loop`），首 token 不是它们时传 `STATEMENT` 与传 `VALUE` 逐字节相同，路由纯属冗余。完整理由见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.9。

**`parse_expr_stmt()` 的形状**：`parse_expr_bp(0, STATEMENT)` → 吃 `;` → 按**后缀跑完之后**的 lhs 判四档：

| 情况 | 判据 | 结果 |
|---|---|---|
| 吃到 `;` | — | 语句，`semi: true`，循环继续 |
| 没吃到，lhs **仍**是块形式 | `block_like` | 语句（`;` 可选），`semi: false`，**循环继续**（后面还能再跟语句） |
| 没吃到，lhs **非**块形式，当前是 `}` | `!block_like && at(RBrace)` | **块尾**，`semi: false`，循环收工 |
| 没吃到，lhs **非**块形式，当前不是 `}` | 其余 | 报 `Expected(Semi)` |

⇒ **`parse_expr_bp` 返回 `(ExprId, bool)`，那个 `bool` = "后缀跑完之后 lhs 是否仍是块形式"**（参考实现返回同义的 `(CompletedMarker, BlockLike)`）。它**必须由表达式解析器带出来**，不许在 `parse_stmts` 里拿 `ExprKind` 重判——那会让"块形式"这个集合有第二份（第一份住在爬升与后缀那两个判据点），将来加一支只改一处 ⇒ 合法程序被静默判错（同 §1.3.7 的"同一个判据集合不许有第二份"）。

⇒ `parse_stmts()` 因此只有一条规则：**停在 `}` 或 `Eof`**（`!at(Eof)` 是明知故犯的守卫：`bump` 在 `Eof` 上不推进，少了它会空转 ⇒ 超时 = 失败），"谁是块尾"完全不判——`Block` 没有 `tail` 字段，块尾 = `stmts` 里最后一条 `StmtKind::Expr{semi:false}`，语义阶段派生。

**后缀第一步还有一条**：语句位置且 lhs 是块形式时，**第一个后缀不许是 `(` / `[`**，只许 `.`；一旦吃下任何后缀，块形式身份就没了，后续一切恢复正常。这条是为了让 `while c {break}();` 读成 `while c {break}; ();` 而不是 `while c { break(); }`。依据薄弱（书上只有 `statements.md:49` 的 `.` 那一支枚举，语料对 `(`/`[` 零正反例）⇒ 完整论证见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.9、[`plan.md`](plan.md) §3.2 Q18。

#### 2.9.1 未写进规范的解析细则（2026-09-22 补，逐条转录自参考实现）

**规范书里没有这条规则**，**默认它的是 `.g4`**（`Parser.g4:393-395` 的注释「Break operands in conditions: the first primary cannot be a bare block.」＋ `conditionBreakExpression` 规则链）。⇒ **已按 [`plan.md`](plan.md) §3.2 Q17 定案：按 `.g4` + 语料实现**（语料 `parser/accept/break_ambiguity-*.rx` 是 `entry=expression` 的正例，与 `.g4` 同向）。完整转录、`.g4` 规则链读法与四条语料证据见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.9.1。三条结论：

**（1）`break` 的操作数**：下一个 token 能起表达式，**且不是**（当前在 `forbid_structs` 上下文 且 下一个是 `{`）时，才吃操作数。

```rust
if p.at_ts(EXPR_FIRST) && !(r.forbid_structs && p.at(T!['{'])) { expr(p); }
```

⇒ 「`break` 永不把 `{` 当操作数」是**错的**（`loop { break { 9 }; }` 有 codegen 正例逼着）。判据里那个 `forbid_structs` 就是「现在走在 `condition*` 这条链上」的白话版——**两个边界规则（裸块 / 结构体字面量）共用一只开关**，不是各自一套。

**（2）`return` 与 `continue` 不对称**：`return` 的操作数解析**不继承当前限制**（直接按普通值位置解，即传 `Restrictions::VALUE`），所以 `return {}` 在条件里也会把 `{}` 吃掉；`continue` 根本没有操作数（`ContinueExpression -> 'continue'` 没有 `Expression?`）。

**（3）限制怎么传**：参考实现是**按值传参**（`expr_bp(min_bp, r)`），不是可变字段 + 存/恢复。进 `(` `[`、调用实参、数组元素、字段值、块体、`break`/`return` 的操作数时**传 `VALUE` 常量**即可，不存在"忘了恢复"这条 bug。**唯一的例外是运算符内部**（前缀的操作数、中缀的右侧）：那里传 `r.sub()` = `{ forbid_structs: r.forbid_structs, prefer_stmt: false }`，理由与 `.g4` 依据见 §2.10 的「条件/循环体边界」那一段。⇒ 我们的 `Parser` 因此**只有四个字段**（`arch.md` §1.2.1 原写的第 5 个 `no_struct_literal` 已删）。

### 2.10 表达式

| 规范产生式 | 实现 |
|---|---|
| `Expression` | 没有独立函数：`Expression` ≡ `parse_expr_bp(0, Restrictions::VALUE)`。入口那份薄壳 `parse_expression()` 也只调它，不另开一层（§2.0）。`ExpressionWithBlock` 不是函数，是**原子分派里的一个分支组**（`{` / `if` / `while` / `loop` 四个原子） |
| 全部运算符表达式（`OperatorExpression` 及 9 个子产生式） | **一个 `parse_expr_bp(min_bp, r)` 优先级爬升函数**（表见 §3）。返回 `(ExprId, bool)`——那个 `bool` = "后缀跑完之后 lhs 是否仍是块形式"，唯一的消费者是 `parse_expr_stmt()`（§2.9 的四档表） |
| `LiteralExpression` | 原子：`INTEGER_LITERAL` / `true` / `false` |
| `PathExpression` | 原子：`parse_path_expr()` |
| `GroupedExpression` / `UnitExpression` | 原子：`(` 后看是不是 `)` |
| `StructExpression` + 2 子产生式 | `parse_struct_expr()`——路径后紧跟 `{` 且**当前不在"禁止 struct 字面量"上下文**时进入 |
| `ArrayExpression` + `ArrayElements` | `parse_array()`；`[a, b]` 与 `[elem; ConstValue]` 两支 |
| `CallExpression` + `CallParams` | 后缀循环 |
| `MethodCallExpression` | 后缀循环：`.` 后是 `PathExprSegment` 且紧跟 `(` |
| `FieldExpression` | 后缀循环：`.` 后是 IDENTIFIER 且不跟 `(` |
| `IndexExpression` | 后缀循环：`[` |
| `IfExpression` + `Conditions` | `parse_if()`（含 `else if` 链） |
| `LoopExpression` + 2 子产生式 | `parse_loop()` / `parse_while()` |
| `BreakExpression` / `ContinueExpression` / `ReturnExpression` | `parse_break()` / `parse_continue()` / `parse_return()` |
| `ConstValue` + `Magnitude` + `ConstantPath` | `parse_const_value()`——**另一套受限语法**，不是普通表达式（见 §2.11） |

**后缀循环里的消歧**：`.` 之后先解析 `PathExprSegment`，再看是否紧跟 `(`——是则方法调用，否则该段必须是单个 IDENTIFIER 的字段访问。

**方法段上的泛型实参**（`method-call-expr.md`）：`MethodCallExpression -> Expression . PathExprSegment ( CallParams? )`，而这个段上的**类型**实参是 **compile error**（`x.foo::<i32>()`），**生命周期**实参合法且照旧解析完丢（§2.4）。

> ⚠ **这条 2026-09-23 订正过，原文写反了**（原文说 parser 在此处报 `TypeArgsOnMethodSegment`）。判分口径看的是**编译是否成功**，
> 而这条规则的违例出现在**语义阶段**：`parser/accept/method_call_expr-ae960be064.rx`（`y.bar::<T>(1, 2,)`）**必须接受**，
> 语义负例 `rej-method-segments-have-no-type-parameters.rx` 则要求 parser 放行。
> ⇒ parser 的职责只有一条：**照收，记下来**。`ExprKind::Method.has_type_args: bool` 就是这个记录位；
> 带实参却不跟 `(` 时报 `Expected(LParen)`（两个分支都要求 `(`，所以这就是"缺的那个"）。
> 非法性留给语义阶段，`SyntaxErrorKind` 里因此**没有** `TypeArgsOnMethodSegment` 这个变体了。三条语料明细见 [`spec-mapping-phase1.md`](spec-mapping-phase1.md) §2.10。

**`x.self` / `x.Self` 不是字段访问**：`FieldExpression -> Expression . IDENTIFIER` 只收 IDENTIFIER，而 `self` / `Self` 是关键字（`keywords.md`）。`x.self()` / `x.Self()` 按语法可导出（方法名位置是 `PathExprSegment`），但规范对它们**保持沉默**——本实现让它们自然落到「方法查找找不到」那一支（`method-call-expr.md`：No matching method is a compile error），不额外判、也不假装规范有规定。

**`if` 的两支都存 `ExprId`**：`else if c {1} else {2}` 里内层 `if` 若是"块里的一条语句"，它的值必须兼容 `()`，于是这个合法的 `i32` 表达式会被类型检查拒掉。存 `ExprId` 则完全同构——`else` 后得到块或 `if` 都自然；`then` 那支同样是一个 `ExprId`，由 `parse_block()` 保证它一定是块表达式。

**条件/循环体边界**（`if-expr.md`）：`if` / `while` 的条件里，`Name {` 处的 `{` 视为**体块**的开始。要把 struct 构造放进条件必须显式加括号：`if (S { flag: true }).flag { ... }`。但 `if { true } { ... }` 里前一个 `{` 是块值条件、后一个是体块，不适用本规则。

实现：**没有字段**——`forbid_structs` 是按值传进 `parse_expr_bp(min_bp, r)` 的限制之一（§2.9.1 之（3））。生效点**只有一处**——解析出一个路径之后，若当前是 `{` 且 `!r.forbid_structs` 才转去解析结构体字面量。进入 `(` `[`、调用实参、数组元素、字段值、块体时**传 `Restrictions::VALUE`**（§2.9 那张表的第二行），于是 `if f(S{x:1}) && S { }` 里出括号后自动回到条件的 `CONDITION`，后面那个 `S {` 照旧是体块——**不需要"恢复"这个动作，也就没有"忘了恢复"**。反过来，**运算符内部（前缀的操作数、中缀的右侧）走的是 `r.sub()`（2026-09-23 订正，原文说"原样继承 `r`"）**——**语句性重置、条件限制继承**：`if &S { x: 1 } { }` 里 `&` 后面的 `{` 必须仍然是体块，所以 `forbid_structs` **不能丢**（`Neg` / `Not` / `Deref` / `Ref` 求操作数时既不能换成 `VALUE` 也不能换成 `CONDITION`）；而 `prefer_stmt` **必须重置**。依据是 `.g4` 两条链的运算符右侧写的都是**普通链**：`statementUnaryExpression : unaryOperator unaryExpression`（`:583`）、`statementMultiplicativeExpression : statementCastExpression (multiplicativeOperator castExpression)*`（`:564`）⇒「我在语句位置」不往运算符里面传。最典型的翻车方式：`forbid_structs` 传丢了 ⇒ `if flag { }` 被读成"条件是结构体字面量 `flag {}`，然后缺体块"。

**cast 后的 `<`**（`operator-expr.md` §Cast parsing）：`as` 后面解析 `TypeNoBounds` 时，类型路径段之后的 `<` 进入 `GenericArgs` 而非比较；`<<` 的开头 `<` 同理。括号化的 cast 已经闭合类型语法，所以 `x as (usize) < y` 与 `x as (usize) << y` 按比较/移位解析。

### 2.11 常量上下文

| 规范产生式 | 实现 |
|---|---|
| `ConstValue` / `Magnitude` / `ConstantPath` | `parse_const_value()` |

常量上下文有**三处**：const item 初始化器、数组类型长度、数组重复长度。除下列形式之外**任何表达式都是静态形式错误**：整数/布尔字面量、常量项路径、可带括号的负整数或负常量、括号包裹的上列形式。`ConstantPath` 必须解析到常量项（`LIMIT` / `Config::LIMIT` / `Self::LIMIT`），路径指向局部变量或函数是错误。

---

## 3. 优先级爬升表

依据 `expressions.md` §Precedence（强 → 弱）。规范给的是**顺序**，"给每个中缀运算符一个 `(left_bp, right_bp)`、右结合者 `right_bp < left_bp`"是**实现编码**。这张表可以直接照抄，不用自己重新推导。

| 组 | 运算符 | 结合性 | 实现要点 |
|---|---|---|---|
| 1（最强） | 路径、字面量、分组 | 原子 | |
| 2 | 字段/方法访问、调用、下标 | 后缀 | 后缀循环 |
| 3 | 一元 `-` `!` `*` `&` `&mut` | 前缀 | 只在操作数位置试 |
| 4 | `as` | 左 | 比 `*` 强；**解析目标是 `TypeNoBounds`** |
| 5 | `*` `/` `%` | 左 | |
| 6 | `+` `-` | 左 | |
| 7 | `<<` `>>` | 左 | |
| 8 | `&` | 左 | |
| 9 | `^` | 左 | |
| 10 | `\|` | 左 | |
| 11 | `==` `!=` `<` `<=` `>` `>=` | **不可链式** | **单独一层，最多吃一个**；再见比较运算符即报"需要括号" |
| 12 | `&&` | 左 | |
| 13 | `\|\|` | 左 | |
| 14（最弱） | `=` `+=` `-=` `*=` `/=` `%=` `&=` `^=` `\|=` `<<=` `>>=` | **右** | 右侧以最低 bp 重新解析，支持 `x = y = z` |
| 15 | `return` / `break` 带值 | — | **操作数是普通原子**（`nonBlockPrimary` 里的两支），照常参与中缀爬升。`1 + return 2` **语法上合法**（sema 仍会因操作数类型拒它，§7.4） |

**四个必须钉死的点**（都是容易写错的地方）：

1. **后缀循环必须在爬升循环之外、原子之后无条件跑**。否则 `*p.f` 会解析成 `(*p).f`（错），正确是 `*(p.f)`
2. **前缀 `-` `!` `*` `&` `&mut` 的操作数用最高绑定力**（按 [`arch.md`](arch.md) §1.3.4 的 `bp = (15 − 组号) × 2`，组 3 自己的就是 **24** ⇒ `parse_expr_bp(24)`；门槛 ≥ 23 即可）。验证：`-x as u32` 应该是 `(-x) as u32`，因为前缀（组 3，bp 24）比 `as`（组 4，bp 22）强——写成 21 就会得到错的 `-(x as u32)`
3. **`&` 既是前缀（借用）又是中缀（按位与）**，也是 §1.2 里可切分的 `&&`：前缀只在原子位置试，中缀只在爬升循环里试，不冲突
4. **`.` 后面紧跟 `(` 是方法调用，否则是字段访问**

**不可链式比较的实现（2026-09-23 订正**：原文说"检查左边已经建好的节点是不是比较表达式"，那是**看 AST**的写法，我们没用**）**：爬升循环里带一个**循环局部的** `lhs_is_cmp` 标志，吃到比较运算符（判据是 `bp == BP_CMP`）时：已置位就报错，否则置位。

- `a < b < c` → 同一个循环里第一次 `<` 置位 → 第二次 `<` 见已置位 → 报错 ✅
- `(a < b) < c` → `(` 走原子，**递归进一个全新的 `expr_bp`**，它的 `lhs_is_cmp` 是新的、在内层置位、随栈帧一起丢掉 → 外层那一位仍是 `false` → 放行 ✅

**必须是循环局部、不能是 `Parser` 的字段**：若做成字段，`{ 1 < 2; 3 < 4; }` 里第二条语句会读到第一条留下的 `true`，**合法程序被误拒**。递归调用天然给了"进括号就重置"的语义，这正是它要的。

**为什么读 `bp == BP_CMP` 而不写一张表**：`spec-mapping` 的分类若写成 `matches!(op, Lt | Le | Gt | Ge | Eq | Ne)`，比较运算符集合就有了第二份（`peek_infix` 里一份）。改读 bp ⇒ **规范将来加一个比较运算符时只改一处**（`peek_infix` 的那一档），见 [`arch.md`](arch.md) §1.3.7。

**`Paren` 在 AST 里保留，但理由不是这条规则**（同一处订正）：原文说"若括号透明化，`(a < b) < c` 的左边也是 `Binary(Lt)`，会被误判成链式比较"——**在循环局部标志的写法下这个理由不成立**（内层那个标志随栈帧丢了，透不透明都放行）。真正的理由是三条，都是"别提前销毁信息"：① 语料期望树来自 rust-analyzer，它的树里有 `Expr::Paren`，AST 同构 ⇒ 对不上时好排查；② 括号带自己的 `span`，诊断能指到用户写的那对括号；③ 代价是**一个零载荷变体**，而删掉是不可逆的（语义阶段若要它就得回头改 parser）。⇒ **保留，但别拿链式比较当挡箭牌。**

（**已删**：这里原来写"`Paren` 必须保留，否则 `(a < b) < c` 会被误判成链式比较"——上一条订正已说明该理由在**循环局部标志**的写法下不成立。`Paren` 保留的三条真正理由见上。）

---

## 4. UB 与"必须报错"的边界

这是最容易做错的分类。`undefined-behavior.md` 把程序分三类：

| 类别 | 编译器要求 | 测试政策 |
|---|---|---|
| Valid program | 编译并产生规定行为 | 可出现在任何测试 |
| **Compile error** | 正常拒绝（诊断措辞不限） | 可出现在**负例测试** |
| **Undefined behavior** | 无诊断或行为要求 | 按各自规则**排除** |

⇒ **会出现在负例测试里、因此必须真正报错的**：语法错误、普通的名字/类型/place 可变性错误、`Box`/`Vec` 类型实参数量或种类错误、`impl` 目标不是具名 struct、常量依赖成环、禁止形式的常量上下文、`break`/`continue` 在循环外、`while` 条件里的 `break` 指向外层循环、重名（顶层/字段/参数/关联项）、保护内置名重定义、重复 derive、derive 能力不满足、路径解析失败、方法段上的类型实参（`x.foo::<i32>()`，见 §2.10）、`enum`/`match`/tuple/闭包/宏等子集外语法。

> **这条清单里唯一要看清阶段的是"方法段上的类型实参"**：它在**语义**阶段报，parser 必须**放行**
> （`y.bar::<T>(1, 2,)` 是 parse 正例）。别把"必须报错"读成"parser 报错"——清单说的是整个编译器。
> 各条落在哪一阶段见 §2.10 的 ⚠ 与 [`arch.md`](arch.md) §1.2.2。

> ⚠ **不可达代码里的检查，边界很窄，别记反**（2026-09-22 修正）。规则是三段式：
> 1. **不可达代码默认仍要做全部检查**——名字解析、类型检查、place 可变性检查（`types/never.md` §Unreachable code）。
> 2. **唯一的豁免是 place 可变性**：不可达代码里的赋值/可变借用/需要可变接收者的方法调用**属 UB**，不要求诊断。
> 3. 名字解析错误、类型不匹配、**赋值目标不是 place 表达式**，即使在不可达代码里**仍是必须报的 compile error**。
>
> 本文件早先写的"place 可变性错误**包括不可达代码里的**"是**错的**（把第 2 条和第 1 条记反了）。**测试点的走向与修正后一致**：`semantic/unreachable-checks/` 4 个负例里，2 个是"`return` 之后的未知名字"与"未走分支里的类型错"（都要报），而**没有任何一条**考"不可达代码里写不可变 place"。

⚠ **上面「禁止形式的常量上下文」在规范里的术语是 `static form error`，而这个词规范里没有定义**——只出现在 `const_eval.md:15,17` 的两处，全文没有释义；规范仓库那次改名（`8935575`，"rename course ub to undefined behavior and static error to compile error"）把同类措辞改成了 "compile error"，**漏了这两处**。⇒ 分类不受影响（仍是 compile error，仍进负例），但**别把它当成第三类错误**去实现差异化诊断；可在每周邮件里问一次。

⇒ **属 UB、不会出现在任何测试里的**（`undefined-behavior.md` §Test guarantees 表，共 16 条，逐条对照，**新增的 5 条是本次补的**）：

| UB | 一句话 |
|---|---|
| 整数字面量超出选定类型范围 | 无后缀且值不在 `i32` 范围 |
| 需要穿过运算符/借用的期望类型传播 | 靠期望类型反推整数字面量的类型 |
| **省略 `Box::new(...)` / `Vec::new()` 的具体类型实参** | 不写 turbofish 就没有类型可推 |
| 把函数当值用 | 只允许调用，不允许取函数指针 |
| 声明名为 `u32`/`isize`/`usize`/`bool`/`Box`/`Vec`/`Copy`/`Clone`/`PartialEq`/`Eq` 的 struct | ⚠ **保护名里唯一"只算 UB"的一支**——`struct i32 {}` 才是必须报的（§6.2 第 7 条），别顺手把这一支也做成硬报错 |
| 局部绑定名为 `get_i32`/`print_i32`/`println_i32` | 顶层 fn / const 用保护 I/O 名才是必须报的；**局部绑定**这一支是 UB |
| **不可达代码里的 place 可变性违规** | 见上方修正框 |
| 数组/`Vec` 下标操作数是 never 类型 `!` | |
| **文档注释**（`///`、`//!`、`/**`、`/*!`） | 要能当注释跳过，但不保证任何行为 |
| let/参数名与可见无限定常量撞名 | 关联常量只以 `Type::NAME` 可达**不算**可见 |
| `==`/`!=` 两侧源类型不同 | 含 `&` vs `&mut`、不同数组类型、`Vec` vs 数组 |
| 无法定公共目标的 LUB coercion | |
| 点调用有多个不同匹配方法 | |
| 违反 use 声明兼容性保证 | |
| 非法生命周期声明/使用/约束/省略 | 生命周期语法要**解析**，但有效性是**保证**的、不检查 |
| 单位结果例外之外的零尺寸数据使用 | `()` 只在**结果**位置合法；**形参** / 绑定 / 常量 / 静态量 / 赋值目的地、空 struct 与零尺寸字段、零长数组、对零尺寸值的引用与解引用，一律 UB ⇒ 不必做任何安排 |

**其他明确豁免**：不要求证明终止、借用合法性、所有权合法性；不要求运行时检查、panic、栈展开；不要求整数溢出检查；不需要释放堆（**允许泄漏**）；不需要借用检查器。

**"不需要借用检查器"这句话在测试点里有直接证据**：已删除的 `semantic/README.md`（可从 `git show 1cf7c85^:semantic/README.md` 恢复）写着 **"failures target required name, type, mutability, capability, constant, layout, receiver, or entry checks. Tests do not ask for ownership, borrow, or lifetime analysis."** ⇒ **八类检查**就是负例的全部范围。那 167 条负例按八类归位见 §6。

---

## 5. 验证闭环（自写后端可用之前就能端到端测）

> ⚠ **本节下面的命令行是规范书的写法，直接用不了**——实际跑通的是 §5.1（四处出入逐条列出），**以 §5.1 为准**。本节留着的价值只有一个：说明"LLVM IR 是强制的"这条要求本身。

**LLVM IR 是强制的**：必须能发出 Clang/LLVM 22 接受的文本 `.ll`，使用与 RV32IM/ILP32 一致的 triple 与 data layout；**最终汇编必须由自写后端从该 LLVM IR 生成**，Clang 只能用于验证。

```sh
clang --target=riscv32-unknown-elf -march=rv32im -mabi=ilp32 \
  -O0 -S student.ll -o frontend-check.s
clang --target=riscv32-unknown-elf -march=rv32im -mabi=ilp32 \
  -O2 -fno-builtin -S runtime-example.c -o runtime.s
reimu --file=frontend-check.s,runtime.s --memory=256M --stack=1M \
  --output=frontend-check.out
```

`runtime-example.c` 是规范仓库自带的（`../../rx-compiler-specification/src/runtime-example.c`）。

### 5.1 实测跑通的命令（2026-09-27，**与上面那条有出入，以本节为准**）

上面那三行是**规范书的写法**，直接用不了。实测跑通的是：

```sh
/opt/homebrew/opt/llvm/bin/clang -S -x ir tests/custom/hello.ll -o /tmp/hello.s \
  --target=riscv32-unknown-none-elf -march=rv32im -mabi=ilp32 -mllvm -riscv-no-aliases
echo 7 | xmake run -P vendor/REIMU reimu --memory=256M --stack=1M \
  -f /tmp/hello.s -o /tmp/hello.out -p /tmp/hello.profile
```

四处出入，每处都是实测结论：

1. **`--file=`/`--output=` 不存在**，REIMU 1.0.1 是 `-f`/`-o`/`-p`/`-i`（`--help` 原文；`run` 的权威调用式见 [`../config.mk`](../config.mk)）。与 Q3 一致（原文在 [`arch-phase1.md`](arch-phase1.md) §A）。
2. **只需要一个 `.s`**：`runtime-example.c` 编出来的 `runtime.s` **不必喂**。REIMU 的解释器**自带 libc**（`vendor/REIMU/include/libc/libc.h`），`printf`/`scanf` 直接就能调。⇒ 这条闭环比规范书写的短一半。
3. **`triple` 用 `riscv32-unknown-none-elf`**，`-unknown-` 段不能省（Apple clang 根本不认这个 triple，必须有 RISC-V 后端，见 [`arch-phase1.md`](arch-phase1.md) §A 的 Q5）。
4. **汇编不要 `-g`**：REIMU 对不认识的伪指令只 warn，但 `.debug_*` 段会让其后的 `.byte` 落进上一个段——这正是 `scripts/strip_asm_debug.py` 存在的原因。

**REIMU 的告警可以无视**：`.attribute` / `.file` / `.type` / `.cfi_*` / `.size` / `.addrsig*` 一律 `attribute ignored`，实测不影响运行。

**必须自己产的四样东西**：`print_i32` / `println_i32` / `get_i32` / **`__rx_alloc`**。REIMU 的 libc 里**一个都没有**，只有 `printf`/`scanf`/`malloc` 这些 C 函数 ⇒ 三个 I/O 写成 `printf`/`scanf` 的 IR 包装（形状见 [`../tests/custom/hello.ll`](../tests/custom/hello.ll)），`__rx_alloc` 写成 `malloc` 的包装（`backend.md` 明文允许 *call REIMU `malloc`, or inline equivalent behavior*）。

⚠ **`__rx_alloc` 这一条是 2026-09-27 实测订正的**：REIMU 的 libc **没有** `__rx_alloc` 符号，直接 `declare` 它会在链接期 `Unknown symbol`（不只是三个 I/O 的问题）。所以**发出的 `.ll` 要自带它的定义**，**lowering 在首次用到时发进 `Module`**（包装体与格式串一起；决策与理由见 [`arch-phase2.md`](arch-phase2.md) §2.6 决策 10，谁发见 [`arch.md`](arch.md) §2.2.3）。⚠ 一旦自足，**喂 REIMU 时就不要再叠 `runtime.s`**（两边都定义这四个符号）——这一点现在**由评测机的接口保证**：喂 REIMU 的第二个文件 `{runtime}` 由我们 `BUILD` 写、留空即可（[`plan.md`](plan.md) §2.2）⇒ 上面那条命令的**单文件形态就是判分形态**。

**这条闭环已经包成一条命令**（原样复用上面两条，**不重新发明**）：

```sh
make ll-run                                     # 默认 tests/custom/hello.ll + tests/custom/hello.in
make ll-run IR=target/ll-run/out.ll INPUT=<.in 文件>
```

⚠ **`.ll` 里必须有 `define i32 @main()`**：REIMU 靠符号表找 `main`，没有就 `No main function found` 直接失败（`vendor/REIMU/src/interpreter/midend.cpp:47`）。

**实测结论**：`tests/custom/hello.ll` 走完全程，`echo 7 |` 进去 → stdout 是 `8`，profile 里 `Total cycles: 638` 正常产出 ⇒ **性能度量与正确性两条路都通**，自写后端可以从容地晚点再上。

**Resource guarantees 已经有答案了**（2026-09-22 核实；规范仓库 `bf4c255`，2026-09-20 提交）——`backend.md` 现在明写：

> Tests run with **256 MiB total execution memory and a 1 MiB stack**.

细节与坑：

- **256 MiB 是"总执行内存"**：text、static data、stack、heap **共享**这 256 MiB，不是每样各 256 MiB。没有单独的 static-data 上限。
- **1 MiB 栈**是硬约束 ⇒ 深递归的栈帧布局**每个字节都要算**（§3 对应的测试点是 `comprehensive-*` 与 `calls-recursion-and-abi`）。
- ⚠ **别引用"64 MiB 堆"**：那一段（含参考实现的 `Vec` 增长策略：空 `Vec` 不分配、`push` 从 0→4 然后翻倍、`remove` 不缩容、克隆按长度精确分配、`Box<T>` 分配 `size(T)` 字节）在规范里**整段被 HTML 注释掉了**（`<!-- ... -->`），是**未生效的内部备注**，不是保证。它确实说清了参考实现怎么长，但**学生可以用别的布局或增长因子**，只要在 256 MiB / 1 MiB 内跑完同样的测试。

**测试点闭环**（与上面的 clang 闭环并列，判分用它）：`scripts/` 里的运行器跑全部 98 个 manifest——`codegen`/`optimization` 阶段的要求是**编译 → REIMU 跑 `.in` → stdout 与 `.out` 逐字节相符**，不是"能编译"（运行器要做什么见 [`plan.md`](plan.md) §2.1）。**注意 manifest 里没有任何时间/体积阈值**，唯一的硬约束是 "timeout = 失败"。

---

## 6. 测试点 → 检查项对照表（2026-09-22 加）

本节是 [`plan.md`](plan.md) §2.1 那张 stage 表的**下钻**：`semantic` 的 **167 条负例**（占该 stage 七成）集中在 45 个目录里，**每个目录是一条规则**。下面左列是目录名（= manifest 的父目录），右列是**这条规则到底在查什么**——描述全部取自 manifest 的 `description` 字段原文，不是推测。

### 6.1 八类检查（`semantic/README.md` 的分类）

> failures target required **name, type, mutability, capability, constant, layout, receiver, or entry** checks. Tests do not ask for ownership, borrow, or lifetime analysis.

| 类 | 目录（负例条数） |
|---|---|
| **name** 名字解析 | `namespace-errors`(15)、`names-and-shadowing`(2)、`protected-names`(1) |
| **type** 类型 | `casts-and-literals`(4)、`integer-arithmetic`(4)、`expected-types`(4)、`arrays`(5)、`blocks-if-and-never`(5)、`boolean-and-short-circuit`(4)、`reference-coercions`(4)、`scalar-reference-operators`(4)、`structs-and-fields`(6)、`shifts`(2)、`calls-recursion-and-abi`(3)、`nested-containers`(2)、`reference-lub`(1)、`builtin-io`(4) |
| **mutability** place 可变性 | **`vec-index-mutability`(14)**、`references-and-mutability`(6)、`compound-assignment`(4)、`evaluation-order-and-temporaries`(2)、`vec-operations`(6) |
| **capability** 能力/derive | `invalid-impls-and-generics`(11)、`copy-clone-and-equality`(9)、`box-and-moves`(4)、`recursive-traits`(1) |
| **constant** 常量 | `constant-errors`(9)、`constants-and-paths`(2) |
| **layout** 布局 | `recursive-layout`(4) |
| **receiver** 接收者 | `methods-and-self`(5)、`trait-dispatch-and-reference-equality`(2) |
| **entry** 程序入口 | `entry`(4) |

⚠ **上面 8 行合计 153 条，不是 167 条**（2026-09-27 逐 manifest 重数订正）。README 那 8 类**没覆盖**下面这 4 个目录，共 **14 条**——**别把它当成"没有规则"**，S8 的清单要连它们一起做：

| 目录 | 条数 | 实际查什么 |
|---|---|---|
| `loops-and-jumps` | 7 | 跳转目标合法性 + 循环体/条件类型：`break`/`continue` 在循环外、**循环条件里的跳转不能指向该循环本身**、条件不能跳到外层循环、`while` 不接受 `break` 值、`while`/`loop` 体必须是 `()`。**这一类（跳转目标）是 8 类里完全没有的** |
| `unreachable-checks` | 4 | **不可达代码仍然检查**：`return` 之后的未知名字（**name**）、未走分支里的类型错、不可达的 `break` 仍参与循环结果类型推断、`while` 条件恒真也仍是 `()`（后三条是 **type**） |
| `aggregate-arguments-and-reference-fields` | 2 | 不可变 struct 字段赋值（**mutability**）、按值数组形参仍查其固定长度（**type**） |
| `lifetimes-and-use` | 1 | 丢弃 `use` 不抑制类型错（**type**，细则见 §6.3） |

### 6.2 十条最容易做错的规则（逐条都有测试点原文撑着）

1. **`vec-index-mutability`（14 条，全库最大）——"透过 `Vec` 下标拿到的引用"要写，必须**整个 `Vec` 都可变访问**。这条不是借用检查，是**place 可变性沿索引路径向上传染**。测试点明确列了一串**不能豁免**的情形（每一条坑都很深）：
   - `&mut` 引用存在 **struct 字段**里 → **不豁免**；
   - 先解引用 **`Box`** 再写 → **不豁免**；
   - 中间夹一层**数组**下标 → **不豁免**；
   - 内层是 `&mut Vec<…>` → **不豁免**外层；
   - `Box<Vec<&mut T>>` 但 Box 是**不可变**的 → **不豁免**；
   - 外层是 `&Vec<&mut T>`（共享引用）→ **不豁免**。
   - 加注释写的 `&mut` 绑定**即使还没写**也算（"An annotated mutable-reference initializer requires mutable vector access **even before a write**"）。
   ⇒ **一句话**：写路径上任何一层是共享/不可变的，就是错。

2. **`namespace-errors`（15 条）——名字空间的边界**：struct 与 fn **可以**同名（不同命名空间）；但 **fn 与 const 共享 value 命名空间**（互撞）；`let` 绑定**遮蔽函数之后没有回退**（`names.md`：nearest binding 不可调用就是错，不回去找外层函数）——`names-and-shadowing` 里各有一条同义负例；**绑定在自己的初始化器里不可见**（`let x = x;`）；`Self` 出现在 struct/impl 之外、`self` 出现在方法之外都是错；**顶层函数不能带接收者**；**具名域 struct 不是可调用构造器**（`S(1)` 非法）。

3. **`copy-clone-and-equality`（9 条）——derive 的能力是"互相牵连 + 逐字段检查"**：`Copy` 必须**显式**同时请求 `Clone`；`Eq` 必须显式同时请求 `PartialEq`；**`Box` 字段挡 `Copy`**、**`&mut` 字段挡 `Clone`**；重复的 derive 条目（同一属性内 / 跨属性）都报错；同类型 `==` 也要求 `PartialEq`；`clone()` 要求 `Clone` 可用；**每个字段**都要支持所请求的 derive。`recursive-traits` 与 `trait-dispatch-and-reference-equality` 是它的延伸：**递归 `Vec` 字段不能 derive `Copy`**；`Container == Container` 要求元素 `PartialEq`；**空容器 clone 也要求元素 `Clone`**（"Even empty container clone requires element Clone"）。

4. **`constant-errors`（9 条）——常量求值要查环，且类型要卡死**：直接环 / 间接环 / **关联常量环**三种都要检出；常量路径必须解析到常量项；`usize` 数组长度（`i32` 常量**不能**当重复次数、长度必须是 `usize`）；负号不能加在无符号常量上；初始化器类型必须与声明相符；重复长度**不能**引用局部变量。

5. **`unreachable-checks`（4 条）——不可达代码仍查名字与类型**（"Unknown name after return"、"Wrong type in an untaken branch"），且**不可达的 `break` 仍参与循环结果类型推断**；`while` 条件恒真也仍是 `()`。⚠ **place 可变性是不可达代码里唯一的豁免**——见 §4 的修正框。

6. **`recursive-layout`（4 条）——只有 `Box`/`Vec` 能破布局环**：直接自包含、互相内联、**内联数组不破环**都要报；**"容器不能修复一个本来就非法的声明"**（外层套 `Vec` 也救不了内层已经无限的 struct）。对照 `codegen/recursive-heap-tree`——正例是靠 `Box`/`Vec` 破环的。

7. **`protected-names`（1 条）——保护名比想象中窄**：测试点**只考了 `i32`**（`rej-protected-type-name-i32.rx` = `struct i32 { field: i32 }`）。而 `acc-builtin-type-names-may-be-fields-associated-items-and-ordinary-values.rx` 明确 **`struct S { Vec: i32 }`、`const Box: i32`、`let Vec = …` 全部合法** ⇒ **`Vec`/`Box` 在字段/关联项/局部绑定位置不受保护**。⚠ 但**声明一个名为 `Vec`/`Box`/`u32`/`bool`… 的 struct** 属 **UB**（§4 表内），所以那一支**随便处理但别 panic**。

8. **`methods-and-self`（5 条）——接收者的三条硬规则**：可变接收者需要**可变的 place**；**显式关联调用不做 autoref**（`S::m(owned)` 不会替你借）；**关联函数不是点调用方法**；**关联值跨 impl 块共享同一命名空间**（两个 `impl` 里同名 = 重名）。

9. **`expected-types`（4 条）+ `compound-assignment`（4 条）——期望类型会传导，但到显式后缀为止**：固定的 `if`/数组/`loop` 目标会**拒绝**不匹配的分支/元素/`break`；赋值**不能改变**绑定的类型；而 `compound-assignment` 明说 **"An explicit mismatched suffix cannot coerce"** ⇒ 写了显式后缀就**不再有期望类型传导**（这正是 §4 UB 表里"需要穿过运算符的期望类型传播"的反面：那一条是 UB，这一条是必须报错）。

10. **`scalar-reference-operators`（4 条）+ `reference-coercions`（4 条）——引用的隐式转换远没有 Rust 多**：算术**只支持一层 `&`**；`&mut` 的一元算术不支持；比较**不会**把 `&mut` 左操作数转成 `&`；比较**不混合**值与引用；**owned `Box` 不会被隐式借用**、`Box` **不** coercion 成 owned 内容、**内层引用的可变性不会被改写**、**`Vec` 没有 deref coercion**。

### 6.3 两条"别多写"的提醒

- **`lifetimes-and-use`（1 条负例）**的原文是 **"Discarding a valid use does not suppress a type error"** ⇒ **丢弃 `use` ≠ 忽略错误**。`use` 只丢声明本身，程序其余部分的检查一条不少。
- **不需要**：借用检查器、所有权分析、生命周期有效性检查（§4）。`lifetimes-and-use` 那个正例（`struct View<'a> where 'a: 'a` + `fn shorten<'long: 'short, 'short>` + `View<'_>`）是**全库唯一**一套完整生命周期语法，**能解析且能丢就行**。

---

## 7. 定型规则表（M1 施工图，2026-10-02 加）

> 本节是**语义阶段定型规则**的施工图：**每个表达式算什么类型、哪些位置要期望类型、哪里插隐式调整**。出处一律引规范书章节（`.g4` 不算证据）；**"必须报错"还是 UB** 回 §4，这里只在会混的地方点一句。

### 7.1 每个 `ExprKind` 一行：类型从哪来

| 变体 | 类型怎么定 | 出处 |
|---|---|---|
| `Lit`（int） | 后缀 → 期望整数类型 → `i32`；**就看这三步**，不回头改别的操作数 | `types.md` §Integer literals、`literal-expr.md` |
| `Lit`（bool） | `bool` | 同上 |
| `Unit` | `TyKind::Unit` | `types/unit.md`、`tuple-expr.md` |
| `Path` | 名字解析的四种归宿各自出类型：`Local` 查绑定（`BindingId → TyId`）、`Fn` 查签名、`Const` 查声明类型、`Builtin` 查**内建表**（§7.6，不在 `assoc` 里）。`Box::<i32>::new`、`Vec::<i32>::clone` 这类**带类型实参的路径形态**也走这里，按尾名在内建表里查 | `paths.md`（"Builtin associated operation"一行举的就是 `Box::<i32>::clone`）、`names.md` |
| `Paren(e)` | 等于 `e` 的类型，**且保留 place 身份** | `grouped-expr.md` |
| `Ref { mutable, inner }` | `&T` / `&mut T`（`T` = inner 的类型）；**期望类型不穿透借用** | `operator-expr.md` §Borrow…、`types.md` §Coercion sites |
| `Deref(e)` | `&T`/`&mut T` → `T`；`*box` → `Box<T>` 里的 `T`；其余（含 `Vec`）不是解引用操作数 | `operator-expr.md` §Borrow…、`heap.md` §Box access and moves |
| `Neg(e)` | `I` 或 `&I` → `I`（**必须带符号**；`&mut` 不接受） | `operator-expr.md` 表 |
| `Not(e)` | `T` 或 `&T` → `T`（整数或 `bool`） | 同上 |
| `Binary` | 见 §7.2 的九组表 | `operator-expr.md` |
| `Cast(e, T)` | 目标类型 `T`；**`as` 不给操作数期望类型**（`1 as u32` 里 `1` 是 `i32`） | `operator-expr.md` §Casts |
| `Assign`（含复合） | `()`；目标是可变 place，右操作数期望类型 = 目标类型；复合赋值的右操作数**不**从目标推整数类型（要推 ⇒ UB） | `operator-expr.md` §Assignment…、§Evaluation order |
| `Array([e…])` | `[T; N]`，`N` = 元素个数；期望 `[T; N]` 给每个元素 `T`，否则元素间 LUB | `array-expr.md`、`types.md` §LUB |
| `ArrayRepeat { elem, len }` | `[T; N]`，`N` 走常量求值、期望 `usize`；`N > 1` 时元素要 `Copy`（能力检查归 M3） | `array-expr.md`、`const_eval.md` |
| `Index { recv, index }` | 沿引用 / `Box` 解引用到第一个数组或 `Vec`；**下标期望 `usize`**；结果是元素类型的 place | `array-expr.md` §Index、`heap.md` §Indexing and mutable access |
| `Struct { path, fields }` | 路径在**类型**命名空间解析到具名 struct（`Self` 允许）；结果就是那个 struct 类型。字段缺 / 重 / 未知 / 类型不符全是 compile error，字段初值期望 = 声明字段类型 | `struct-expr.md` |
| `Call { callee, args }` | 被调**必须**解析到函数 / 关联函数 / 内置——callee 语法上是任意 `Expression`，但解析成 `Local` / `Const` / 不是具名路径（`1()`、`a.b()`、`arr[0]()`）一律 **`NotCallable`**（函数当值是 UB ⇒ 局部量里永远装不了函数，不用查它的类型；`Const` 同理）。**arity 要算上接收者**：应到实参数 = `params.len() + recv.is_some() as usize`，带 `recv` 时 `args[0]` 对接收者类型、`args[i+1]` 才对 `params[i].ty`。实参期望 = 声明形参；`Type::method(recv, …)` 的接收者是**普通第一实参**、**不做 autoref**（`S::f(s)` 里 `s: S` 要 coerce 成 `&S` ⇒ 报错）。`None` 那支先剥 `Paren` 再看是不是 `Path`（`(f)()` 合法） | `call-expr.md`、`names.md`（"not callable ⇒ 不回落去找被遮蔽的外层函数"）、`paths.md` |
| `Method { recv, … }` | 接收者**先定型**，再走**候选链**（算法见 §7.6）；点号形态**只找方法**、关联函数不是候选；`&mut self` 要可变 place（判据在 M2）。带类型实参（`x.foo::<i32>()`）**必须报错** | `method-call-expr.md` |
| `Field { recv, name }` | 沿引用 / `Box` 自动解引用到**第一个带具名字段的 struct**；未知字段 compile error；结果是 place、可变性随 base | `field-expr.md` |
| `Block` / `If` / `Loop` / `While` / `Break` / `Continue` / `Return` | 见 §7.4 | `block-expr.md`、`if-expr.md`、`loop-expr.md`、`types/never.md` |

### 7.2 运算符九组（`operator-expr.md` §Arithmetic and bits、§Comparison and logic、§Casts）

T = 某个受支持的标量类型，I = 受支持的有符号整数，L / R = 各自独立选定的整数类型；`T or &T` 表示**只接受一层共享引用**。

| # | 组 | 操作数要求 | 结果 |
|---|---|---|---|
| 1 | 二元算术 `+ - * / %` | 两侧都是 `T` 或 `&T`，**同一个整数 `T`**；不隐式互转 | `T` |
| 2 | 二元位运算 `&` `\|` `^` | 两侧 `T` 或 `&T`，同一个整数或 `bool` | `T` |
| 3 | 移位 `<< >>` | 左 `L` 或 `&L`，右 `R` 或 `&R`——**两侧类型可以不同** | `L` |
| 4 | 一元 `-` | `I` 或 `&I`（`&mut` 不行） | `I` |
| 5 | 一元 `!` | `T` 或 `&T`（整数或 `bool`） | `T` |
| 6 | 惰性逻辑 `&& \|\|` | 两侧必须 `bool`；**没有引用变体**（`&true && true` 非法） | `bool`（短路） |
| 7a | 序比较 `< <= > >=` | 两侧收在**同一标量**上，引用层数逐层可变性相同；**额外允许**左 `&T` 接受右 `&mut T`（调成 `&T`）——方向敏感，反过来不行 | `bool` |
| 7b | 相等 `== !=` | 走 `builtin-traits.md` §PartialEq：两侧**同源类型** + 该类型实现了 `PartialEq`；**也不从对侧推字面量类型**（`1 == 1i32` 合法、`1 == 1u32` 是 UB） | `bool` |
| 8 | `as` | 整数→整数、`bool`→整数；整数→`bool`、引用→整数不支持 | 目标类型 |
| 9a | 复合赋值（算术 / 位） | 目标：可变 place、类型 `T`；右 `T` 或 `&T` | `()` |
| 9b | 复合赋值（移位） | 目标：可变 place、类型 `L`；右 `R` 或 `&R` | `()` |

⚠ 三条最容易写反的：**移位允许两侧异型**、**算术允许一层 `&` 但只有一层**、**序关系的 `&`/`&mut` 组合方向敏感**。另：期望类型**不穿透**任何运算符（穿不过去的整数推断是 UB，不报错，见 §4）。

上面九组看着有五套规则，实际只有三个自由度：**每侧剥几层引用**、**剥完两侧要不要相等**、**剥完必须是什么标量**——因此实现上只需要三个助手（`ExprKind::Binary` 的每个臂 1–4 行、逐行对上表）：

- `peel_shared(t)`：`&T` → `T`，非引用原样返回，`&mut T` → `None`。「只允许一层」不在这里管——`&&T` 剥完还是 `&T`，后面的标量检查会挡掉。
- `scalar_operands(lt, rt, class)`：两侧各 `peel_shared` 一次，各自落在 `class` 认的标量上（算术 / 移位用 `is_int`，位运算用 `is_int_or_bool`）。
- `orderable(lt, rt)`：**比较类一层都不剥**，判「两侧类型相同，或左 `&T` 恰好配右 `&mut T`」，再要求引用链底部是有序标量（**不穿 `Box`**、不穿 struct / 数组）。

一元 `-` / `!` 走同一个 `peel_shared`（`-` 另加"必须是有符号整数"）。**两个操作数先都算完类型再判**，结果各自给（算术 / 位 / 移位给标量，比较给 `bool`）。

### 7.3 期望类型位点与 coercion（`types.md` §Conversions and coercions）

**六个一位点**（有固定目标类型）：注解 `let` 初值（注解类型）· 常量初值（声明类型）· 赋值右操作数（目标类型）· 函数 / 方法 / 容器构造实参（声明形参）· 函数尾与 `return` 操作数（声明返回类型）· struct 字段初值（声明字段类型）。

**传播**：期望类型沿 **括号 → 块尾 → `if` 两个分支 → 所有指向该 `loop` 的 `break` 值**往下传；期望是数组 `[T; N]` 时把 `T` 给每个元素、并要求长度 `N`。**不穿过**二元 / 一元运算与借用（`&e`、`&mut e`），也不回头改已定型的绑定——需要靠穿透才能定的整数推断是 **UB**（§4），不是 compile error。

**反面清单（这些位置一律传 `None`，给了就是假拒 / 假收）**：

| 位置 | 出处 |
|---|---|
| 二元 / 一元运算符的操作数（**不穿透**；`1u32 << 2i32` 合法、`1u32 + 2` 报错——`2` 兜底 `i32`） | `types.md:86` |
| `==` / `!=` 两侧（**不从对侧推字面量类型**；`1 == 1i32` 合法、`1 == 1u32` 是 UB） | `builtin-traits.md:55` |
| `as` 的操作数（`1 as u32` 里 `1` 就是 `i32`） | `operator-expr.md:101` |
| `&e` / `&mut e` 的内层（**不穿过借用**） | `types.md:86` |

**允许的隐式调整**（完整清单，多一条都错）：

| 源 | 目标 | 说明 |
|---|---|---|
| `T` | `T` | 原样（普通 copy/move；`&mut` 的 reborrow 规范明说本课程不用管） |
| `&mut T` | `&T` | 同一个值换共享引用 |
| `&S` / `&mut S` | `&T` | 沿**内置解引用**从 `S` 走到 `T` 的 place 再借用 |
| `&mut S` | `&mut T` | 同上但要可变；**外层必须 `&mut`、路径上不能出现共享引用** |
| `!` | 任意 | 这条路径不产值 |

内置解引用只有三步：`&U → U`、`&mut U → U`、`Box<U> → U`，可重复；**`Vec` 没有内置解引用**。不隐式借 owned 值（`Box<T>` 不 coerce 成 `T`/`&T`）、不改容器里的元素、不改内层引用可变性、不产 slice；数组**字面量元素**各自是独立位点、可以各自 coerce。

**LUB**（没有期望类型时）：只用在三处——带 `else` 的 `if` 两分支、数组字面量元素、指向同一 `loop` 的全部 `break` 值。算法：各结果**先独立定型**（无期望类型的裸整数取 `i32`）；`!` 直接忽略；按源码序拿第一个非 `!` 结果当当前目标 `T`，之后每个 `U`：能 coerce 到 `T` 就留着，否则若 `T` 能 coerce 到 `U` 且**之前所有结果**也都能调到 `U` 就换成 `U`，否则 **UB**——**不找第三个类型**。全是 `!` ⇒ 结果是 `!`。

### 7.4 块尾、never、循环（`block-expr.md`、`types/never.md`、`loop-expr.md`、`if-expr.md`）

**发散（diverge）= 表达式不完成正常终止**（`never.md:3-5`）；`!` 是它在类型层的表示，只用于内部、不是合法源码类型标注。判断是**局部**的：不需要停机分析，也不跨函数传播——调用一个发散函数，拿到的仍是它的声明返回类型（`never.md:21-23,72-73`）。

- **块的值与类型** = 最后一条 `semi: false` 的表达式语句；没有尾表达式且正常走完 ⇒ `()`；**每条路径都早退**（`return`/`break`/`continue`）⇒ `!`；有些路径早退、另一些走到底且没有尾表达式 ⇒ 仍是 `()`（`block-expr.md:16-20`）。
- **`return` / `break` / `continue` 自身是 `!`**（`never.md:7-8`）；`!` 可以 coerce 到任何期待类型；没有期待类型时**不约束**别的结果（`never.md:10-12`）。`()` 与 `!` 是两回事。
- **`loop`**：有 break 就按 §7.3 的"一处 / LUB"定类型（`break;` 供 `()`）；**一个 break 都没有 ⇒ `!`**；`break` 指向**最内层**循环（嵌套 loop 的 break 不算外层）；**不可达的 break 也参与推断**；每个 break 值都是 `!` ⇒ 循环也是 `!`（`never.md:27-34`）。
- **`while` 恒 `()`**（条件恒真也一样），体必须与 `()` 类型相容（**发散体相容**）；`while` **不接受带值的 break**（`never.md:36-37`、`loop-expr.md:17`）。
- **`while` 条件里的 `break`/`continue` 只能指向"条件内部新嵌套的循环"**——指该 `while` 自己或任何外层循环都是 compile error；`while loop { break false; } {}` 合法。⚠ 实现上：条件**在压这一层循环之前**走，且走条件时要把**外层整摞循环栈暂时取走**（`mem::take`，走完放回），否则条件里新循环的 `break` 会被算成指向外层。
- **`if`**：无 `else` ⇒ `()` 且 `then` 块期望 `()`；有 `else` ⇒ 两分支按 §7.3，`!` 型分支让位给另一边，两支全 `!` ⇒ `!`（`if-expr.md:22`）。
- **函数体与 `return`**：期望 = 声明返回类型；**发散体满足任意返回类型**；调用一个发散函数，类型是它声明的返回类型（不是 `!`）。
- **不可达代码**：仍做名字/类型/place 可变性检查；唯一豁免是 place 可变性违规（UB，不要求诊断）；名字错、类型不符、"赋值目标不是 place"在不可达代码里**照报**（`never.md:39-70`）。

**实现口径**：`ExprInfo.diverges: bool` 是一位独立于类型、只增不减的判断位。`typed` 在写 `ty_id` 时顺带置位（`ty_id == Never` 或出口 coercion 是 `Never`——出口的 coercion 会把 `Never` 改写成目标类型，所以位不能靠 `ty_id` 事后反推），组合表达式再由各自的臂 OR 子节点的位：短路 `&&` / `||` 只看左；`if` 有 `else` 时 `cond || (then && else)`；`while` 只看条件；`loop` 无 `break` ⇒ true，否则每个 `break` 都带值且值的位为 true 才 true（裸 `break;` 是正常出口）。块类型 = `位 ? ! : 尾类型 / ()`；非尾块形语句按"类型兼容 `()` **或**自己发散"放行（`statements.md:35-37`）。**已知边界**：尾表达式的*静态类型*仍要满足 expected，位救不了 `fn f() -> i32 { let mut x = 0; x = return 1 }`（赋值表达式的类型是 `()`）和 `fn f() -> bool { g(return 1) }`（`g` 的声明返回类型是 `i32`）；带分号的语句形式才是这一位的服务对象。零尺寸 place / 实参保持 UB（§4）。

### 7.5 五条"别多做"（这些是 UB，不报错；§4 的 UB 表）

① 整数推断要穿过运算符 / 一元 / 借用；② 函数当值（`let f = helper;`）；③ 省略 `Box::new` / `Vec::new` 的类型实参；④ 不可达代码里的 place 可变性违规；⑤ 指针 / 下标的操作数是 `!`。**但**：名字错、类型不符、"赋值目标不是 place" 在不可达代码里**照报**（`types/never.md` §Unreachable code）。

### 7.6 内建成员：完整清单与查找算法（`method-call-expr.md`、`heap.md`、`array-expr.md`）

内建成员**不进 `assoc`**（`assoc` 只装源码 `impl` 项）：`Box` / `Vec` / 数组**根本不是 struct**，没有 `StructId` 可查。它们在方法查找的**候选链**里与 `assoc` 并列查一张内建表。

**完整清单**——只有这些，多一个都错：

| 类型 | 成员 | 形态 | 出处 |
|---|---|---|---|
| `Box<T>` | `fn new(value: T) -> Box<T>` | 关联函数 | `heap.md:16` |
| `Vec<T>` | `fn new() -> Vec<T>` | 关联函数 | `heap.md:17` |
| `Vec<T>` | `fn len(&self) -> usize` | 方法 | `heap.md:18` |
| `Vec<T>` | `fn is_empty(&self) -> bool` | 方法 | `heap.md:19` |
| `Vec<T>` | `fn push(&mut self, value: T) -> ()` | 方法 | `heap.md:20` |
| `Vec<T>` | `fn remove(&mut self, index: usize) -> T` | 方法 | `heap.md:21` |
| `Box<T>` / `Vec<T>` | `fn clone(&self) -> Self`（要求 `T: Clone`） | 方法 | `heap.md:139-140` |
| `[T; N]` | `fn len(&self) -> usize` | 方法 | `array-expr.md:65` |
| `[T; N]` | `fn clone(&self) -> [T; N]`（要求 `T: Clone`） | 方法 | `builtin-traits.md:31`（derive 递归克隆"所有字段**与数组元素**"） |
| 任一 `T: Clone` | `fn clone(&self) -> T`（derive 生成的） | 方法 | `builtin-traits.md:31-35` |

**规范里不存在**（别实现）：`Vec::get`、`Box::into_inner`、`Box::deref`、`.pop`、`.iter`、切片。`Box` 的解引用是内建 `*` 运算符，不是方法（`heap.md:38`）。

**候选链算法**（`method-call-expr.md:14-23`）：

```
接收者先定型 →
① 反复解引用，按序记下每个类型 B：&U → U、&mut U → U、Box<U> → U
   （Vec 没有内置解引用，到此为止）
② 每个 B 后面紧跟插入 &B、&mut B
③ 按序访问候选 C：
     C 是 struct        → 查 assoc[C]
     C 的 head 是 Box / Vec / 数组，或 is_clone(C) 且名字是 clone → 查内建表
   ——只在"接收者形态 = C 的引用层"时算命中
④ 命中即定型；都没命中 → NoSuchMethod
```

**四条最容易写反的**：

- **`assoc` 里没接收者的关联函数不是点调用候选**（`rej-an-associated-function-is-not-a-dot-call-method`）——点号只找方法、双冒号只找关联函数。
- **实参类型、返回类型、接收者可变性都不参与"是否命中"**（`method-call-expr.md:22`）。`v.push(true)` 是*命中之后*类型检查失败 ⇒ 报 `TypeMismatch`，**不是** `NoSuchMethod`。
- **链的顺序**决定 `b.clone()`（`b: Box<i32>`）选的是 `&Box<i32>` 上的 `Box::clone`，而不是 `i32` 上的 clone（`method-call-expr.md:36`）。
- 同一候选上固有方法与 derive `clone` 同时命中 ⇒ **UB，不报错**，先查到的赢（`method-call-expr.md:19`）。

**点号形态自动加 `&`（autoref），路径形态不加**：`s.f()` 会把 `s` 借出去，`S::f(s)` 里 `s` 是普通实参、要自己满足 `&S`（`call-expr.md:12`、`method-call-expr.md:40`）。

### 7.7 路径解析：落点、段数与实参（M2 施工图）

**两个命名空间**（`names.md` *Type and value namespaces*）：**Type** 与 **Value**（那行的原文是「Function, constant, local binding, or `self` in an expression」）——**常量属于 Value**。「常量上下文」（`const_eval.md` 定义的三处：`const` 初始化式、数组长度、repeat 长度）**不是第三个命名空间**，只是在一条**值**路径之上再加一条后置条件。

**一条路径只可能出现在这六个槽位**（`ast::PathId` 在 AST 里只有这六个落脚点）：

| # | 槽位 | 谁解析 | 段数 |
|---|---|---|---|
| 1 | `TypeKind::Path`（`let x: T`、形参 / 返回类型、字段类型、`impl` 目标、`as T`） | `resolve_type_path` | 只认 1 段 |
| 2 | `ConstValueKind::Path`（`const` 初始化式、`[T; N]`、`[e; N]`） | `resolve_value_path` + 调用方后置条件 | 1 或 2 段 |
| 3 | `ExprKind::Path`（表达式里的裸值名） | `resolve_value_path` | 同上 |
| 4 | `ExprKind::Call.callee`，且它本身是 `ExprKind::Path` | 同上，再加段数守卫 | 同上 |
| 5 | `ExprKind::Struct.path` | **不解析**（归定型那一趟） | — |
| 6 | `ExprKind::Method.name`（类型是 `PathIdentSegment`，**不是** `PathId`） | **不解析**（归定型那一趟） | — |

`use` 的 `UsePath` **不在表里**（parser 解析完整条就丢，不进 `ast.paths`）。

**段数——先分命名空间，再看上下文限制**：

- **Type 侧只认 1 段**（2 段拒）：Rx 没有模块、没有类型别名、`use` 不引入名字、关联项只有常量与函数（没有关联类型）⇒ 第二个 `::` 后面**无处可查**——`a::B`、`S::Item`、`Self::LIMIT`、`std::vec::Vec<i32>` 全都报错，**跟后面写的是什么无关**。
- **Value 侧**：1 段查值命名空间（#2 另加「结果必须是 `Const`」、#4 另加「结果必须是 `Fn` / `Builtin`」）；2 段头段走 **Type** 命名空间查到那个 struct、再查 `assoc[sid]` 的成员名；≥3 段拒。
- **值侧 2 段没有「未命中也放行」这一说**：头段命中 `Box` / `Vec` 构造器 ⇒ 按尾名查**内建表**（§7.6；不在表里就是错），命中具名 struct ⇒ 查 `assoc[sid]`，**未命中且尾名是 `clone` 时再看该 struct 有没有 derive `Clone`**（有 ⇒ 内建 `clone`；固有方法优先，因为它在 `assoc` 里先被查到），其余一律 `InvalidPath`。

**泛型实参只有一条规则：`args` 只许挂在「命名类型的那一段」上**（判据是一个自由函数 `has_type_args(seg)`，两处共用；它数的是 **`args.types` 空不空、不是 `args` 是否为 `None`**——生命周期实参不进 `types`）。类型位置的段按类型位置的规矩来（`Box` / `Vec` **恰好 1 个**类型实参，具名 struct 与内建标量 **0 个**）；值 / 成员位置的段（2 段的 tail、凡在值命名空间命中的段、方法段）**一律拒**。这一条同时管住 `f::<i32>()`、`v.len::<i32>()`、`Config::<i32>::N`。

**`resolve_type`：`ast::TypeKind` 五个变体各一条**：`Paren(t)` 递归进去（`Box<(i32)>` 走的就是这里）；`Path(p)` 交给 `resolve_type_path`；`Unit` 直接 `TyKind::Unit`；`Ref { mutable, inner }` 递归后包一层；`Array { elem, len }` **先递归 `elem`、再 `array_len(len)` 求出数、最后一起 intern**——**数的存在必须先于那次 `intern`**（§7.8）。

**`resolve_type_path`：只看 `segments[0]`，多段一律错。** 整个函数两步：`segments.len() != 1` ⇒ 报错；否则看唯一的 `segments[0].name`：

| `segments[0].name` | 要几个类型实参 | 产出 |
|---|---|---|
| `Ident` 查到 `TypeSym::BoxCtor` / `VecCtor` | 恰好一个 | `TyKind::Boxed` / `TyKind::Vec` |
| `Ident` 是 `SelfType`（`Self`） | 零个 | `struct_ty(cur_self)`；`cur_self` 是 `None` ⇒ 报错（**`Self` 不是标识符，没有名字可查**） |
| 其余 `Ident` | 零个 | 查作用域栈的 `types`：`TypeSym::Ty(t)` 直接用它；查不到 ⇒ 报错 |
| `Ident` 是 `SelfValue`（`self`） | — | 报错：`self` 是接收者、不是类型名 |

`self` 之所以会作为路径段出现在这里，是因为**接收者本身就是一条单段路径**（`self` 在 Rx 里只有"接收者"一个意思）——**语法收、语义拒**，与类型位置也收得下它（同一个 `PathIdentSegment`）这条语法事实对应。三种实参错法因此各归其位：`Box`（漏写实参）、`Box<i32, bool>`（写多了）、`i32<bool>`（不是容器却写了实参）。`Box<i32>` 与 `Box::<i32>` 在 AST 里是同一个东西（两种写法都落进 `PathExprSegment.args`）；`Box<i32>` 在这里**能**解析出 `TyKind::Boxed(i32)`——"这个类型能不能当 `impl` 目标"另有检查，不归这个函数管。

**`resolve_value_path` 返回 `Result<ValueSym, SemError>`，没有「解析成功、但还没定」的中间态**：1 段的 `self` 不在作用域里、`Self` 当值用、`Box` / `Vec` 没有类型实参或尾名不在内建表里、2 段的头不是具名 struct / `assoc` 未命中（又不是 derive 出来的 `clone`）——**全是硬错**。内建成员（含 derive 生成的 `clone`）一律走内建表、不落 `assoc`。可达性判据因此全在**调用方**：#2（常量初值）要求结果必须是 `Const`；#4（callee）只认 `Fn` / `Builtin`，`Local` / `Const` / 解析不出具名物的一律 `NotCallable`——**函数当值是 UB ⇒ 局部量里永远装不了函数，不用去查它的类型**；`(f)()` 合法，靠剥 `Paren` 照抄 `res`。单段命中 `Fn` 就放行，**即使它被当值用**（`let f = helper;`）：规范把「函数当值」定为 UB 且不要诊断，不许因它拒程序。

**`Self` 只在 `impl` 块内或 struct 声明内有意义**（*Self denotes the struct being declared or the target type of the current inherent implementation*）；三个内建 I/O 按名字直接认。

**两张查询表**：`lookup_type` / `lookup_value` 都从作用域栈顶沿 `parent` 往外（各自那张表）；**`lookup_value` 不查 `assoc`**——关联常量只以 `Type::NAME` 可达，所以 `impl Config { const N: usize = 3; }` 与 `let N = 9;` 可以共存。

⚠ 两条实现纪律：**`struct_items`（`StructId` ↔ `ItemId` 的桥）的下标对齐是靠人守的不变量**——`new_struct` 与 `struct_items.push(item_id)` 必须成对出现，开头加一行 `debug_assert_eq!` 就能在错位的第一时间抓住；**遍历它是 `for i in 0..n` 按下标**（`self.struct_items.iter()` 会把 `&self` 攥到循环结束、与循环体里的 `&mut self` 冲突；`ItemId` 是 `Copy`，按下标取出的借用在那一行之内就结束）——这条对 `Sema` 上所有 `Vec` / `HashMap` 字段一视同仁。

### 7.8 常量求值器（M2 施工图）

**三个调用点**：`const` 项的初始化式（求完与声明的类型比对）· 类型里的数组长度（`TypeKind::Array`，决定 intern 出哪个 `TyKind::Array`）· 表达式里的重复长度（`ExprKind::ArrayRepeat`）。

**五种形态各一条**（`ast::ConstValueKind` 正好五个变体）：

| 形态 | 怎么求 | `expected` 往下传吗 |
|---|---|---|
| `Int { digits, suffix }` | 切 `digits` 的进制与 `_` 分隔（复用 lexer 的 `base_and_digits_at`），折成 `i64` | 叶子 |
| `Bool(b)` | 直接就是 `b`，类型恒为 `bool` | 不用 |
| `Paren { inner }` | 递归进去——`(4usize)` 走的就是这里 | **传** |
| `Neg { operand }` | 递归求出 `operand` 再取负；**要求操作数的类型是有符号整数**（`-1u32` 是负例） | **不传** |
| `Path(p)` | `resolve_value_path`（§7.7）拿到符号、要求它是 `Const` ⇒ 取它的**声明类型与值** | **不传** |

**期望类型是这条路上最容易做错的一处**：三个入口**都带期望**（`const` 项的初值式带**它声明的类型**，数组长度与重复长度带 **`usize`**）——`const N: usize = 3;` 之所以合法、`[i32; 4]` 之所以不用写后缀，都是这个原因。**`Neg` 不往下传**：`const N: isize = -1;` 规范定为 **UB**（*it needs the expected type to pass through unary minus*）⇒ 里面的字面量拿 `i32` 兜底（UB 不进测试，"多报一个错"是安全方向）。**`Path` 不往下传**：路径有它自己声明好的类型——`const N: i32 = 2;` 之后的 `[1; N]` 报错（`N` 是 `i32`、**不等于** `usize`）；若允许路径吃期望类型，这条负例会变正例。

**整数字面量的类型选择只有一处**：**`suffix` → 期望类型 → `i32` 兜底**——第 4 步（表达式定型）的字面量用的也是它（§7.1 `Lit` 行）。

**环检测**与布局环同一套路（三色 `White` / `Gray` / `Black` + 一张结果缓存），只是递归边换成"常量项引用另一个常量项"；**直接 / 间接 / 关联三种环都要检出**，且规范要求**在求值之前**检出。

**求值族**（都在 `src/sema/mod.rs`）：

- **`eval_const_item` 是唯一碰 `tables.const_values` / `const_color` 的地方**：不在表里（`White`）→ 标 `Gray` → 解析声明的类型 → 求初值 → 比对 → 标 `Black` 并写缓存；撞见 `Gray` 就是环、**在求初值之前**报。
- **`check_consts`** 只做一件事：扫一遍 `ast.root`（顶层 `Const` 求掉、`Impl` 进 `Impl.items` 求关联常量），**不新收一张清单**。把**每一个** `const` 项都求一遍——**不管有没有人引用过它**（`const A: i32 = true;` 谁也没用也已经是非法程序）。
- **`eval_const_value`** 走一个语法节点、**不缓存**（语法节点没有身份、且可被两个项共享）；`expected = None` 的意思是"**没有**期望类型，字面量退回 `i32`"。
- **`array_len`** 期望类型是 `usize`、返回值收成 `u32`。⚠ **2b 也可能撞上它**（`impl [i32; N] {}`），那时 2c 还没跑 ⇒ 它必须走求值器，**不许直接读 `tables.const_values` 的缓存并假定它有值**（这类程序最终一定被"impl 目标不是 struct"拒掉，只影响报错先后）。
- **`resolve_value_path`** 见 §7.7：常量上下文与第 4 步共用同一个函数。

---

## 8. 后端施工图（CodeGen）

> 架构与数据结构见 [`arch.md`](arch.md) §3；本节写可以照着敲的表与算法。MIR 字段以 `src/backend/mach.rs` 为准。

### 8.1 选择器预处理

下表列出 M2 折叠所需的信息。当前 M1 先建立 `block_index`，按顺序急切下降；`out.frame.outgoing` 在下降调用时更新，其余四张分析表与 `materialized` 尚未启用。入口参数复制之后，扫描本函数操作数，对实际引用的全局值统一生成 `La`。

| 名字 | 类型 | 怎么填 |
|---|---|---|
| `block_index` | `HashMap<BlockId, MBlockId>` | 按 `func.blocks` 的顺序编号；终结指令与 phi incoming 都经它换算 |
| `def_block` | `Vec<Option<BlockId>>`（按 `ValueId`） | 扫每条指令的 `result`；参数记 entry；phi 记自己所在块；`Nop` 没有 result，不填 |
| `use_count` | `Vec<u32>` | 每条指令 `operands()` + 终结指令 `operands()` + 每个 phi incoming 的值，各加一 |
| `phi_used` | `Vec<bool>` | 扫所有 `InstKind::Phi` 的 `incomings`；出现在里面的值置 true |
| `outside` | `Vec<bool>` | 对每个使用点，若 `def_block[v] != 使用所在块` 置 true（phi incoming 也算一次使用） |
| `out.frame.outgoing` | `u32` | 下降每个 `Call` 时更新 `max(args.len().saturating_sub(8)) * 4` |

`materialized: Vec<bool>`（按 `ValueId` 下标）记录“这条值的定义已经发出”，初始全 false。`Nop` 墓碑直接跳过；它不产生值、不参与 `def_block`。

**树的三个边界**：`use_count[v] > 1`、`outside[v]`、`phi_used[v]`。命中任意一条的值必须先落地，父模式只能把它当寄存器引用；三条都不命中的纯值可以递归折进父模式。

**块内顺序**：

1. 按源码序下降 `Load` / `Store` / `Call` / `Memcpy`；它们的操作数递归下降纯值。
2. 对本块定义的纯值，若命中边界且未落地，在终结指令之前 `materialize(v)`。
3. 下降终结指令；`CondBr` 的条件若可融合，直接生成 `CondBr`。
4. 发终结指令：`Br` → `Jump`；`CondBr` 两目标相同 → `Jump`；有值返回 → `Copy a0, value` + `Ret { has_value: true }`，void 返回 → `Ret { has_value: false }`；`Unreachable` → 自循环块。

`materialize(v)`：先查 `materialized`；已发就直接返回 `VReg(v.0)`。跨块值直接返回 `VReg(v.0)`，不在使用块里补发定义——定义块负责发（`Load` / `Call` 由急切下降，纯值由第 2 步）。

### 8.2 IR → MIR 指令映射

常量在 IR 里是 32 位比特：`ConstKind::Int(i32)` 直接放进 `Imm(i32)`；`Zero` / `Null` 是 0；`Bytes` 只出现在全局。`Operand::Imm` 用于选择时的操作数及 `MPhi.incoming`；phi 消除时常量入值直接发 `Li`，需要寄存器的选择用 `operand_reg` 落地（`Imm(0)` 用 `x0`，其余 `Li`）。`AluRI.imm` 是有符号 12 位，移位立即数是 5 位。

**`Binary`**：

| IR op | 条件 | MIR |
|---|---|---|
| `Add` / `And` / `Or` / `Xor` | 常量在 12 位内（任一侧） | 常量换到 rhs，`AluRI` 对应 op |
| `Sub` | rhs 是常数，且 `-rhs` 在 12 位内 | `AluRI { op: Add, imm: rhs.wrapping_neg() }`；`i32::MIN` 走 `AluRR` |
| `Shl` / `LShr` / `Ashr` | rhs 是常数且在 `[0, 31]` | `AluRI`（`slli` / `srli` / `srai`，5 位立即数） |
| `SDiv` / `UDiv` / `SRem` / `URem` | rhs 是非零常量 | `emit_const_division` 处理单位除数、移位或高位乘法 |
| `Mul` / `SDiv` / `UDiv` / `SRem` / `URem` | 常规下降 | `AluRR Mul/Div/Divu/Rem/Remu`（无立即数形式） |
| 其余 | — | `AluRR`；放不进立即数字段或位置不对的常量先 `Li` 到临时寄存器 |

常量除数按以下顺序选择。无符号运算把 `Imm(i32)` 重解释为 `u32`，有符号运算取除数的无符号幅值 `d`。

1. `d == 1` 时，商复制被除数或按除数符号取负，余数为零。`i32::MIN` 除以 `-1` 或对它取模属于 UB，直接生成取负或零。
2. `d == 2^k` 时，无符号商为逻辑右移 `k`，无符号余数为 `x & (d - 1)`。有符号商为 `(x + bias) >> k`（算术右移），负 `x` 的 `bias` 是 `d - 1`，其余是零。实现从 `srai x, 31` 取得符号掩码，再逻辑右移 `32 - k`。
3. 其余除数按 [Granlund–Montgomery 定理 4.2、5.1](https://gmplib.org/~tege/divcnst-pldi94.pdf) 搜索 `m = floor(scale / d) + 1`，其中 `scale = 2^(bits + shift)`，满足 `m * d - scale <= 2^shift`。`bits` 为无符号 32、有符号 31。无符号商用 `mulhu` 和逻辑右移，33 位乘数通过 `high + ((x - high) >> 1)` 处理超出的最高位。有符号商用 `mulh` 和算术右移，乘数截成 `i32` 后为负时先补回 `x`，最后给负被除数的商加 1。

有符号负除数对商取负，余数仍用按幅值计算的 `x - q * d`。`d` 为 2 的幂时用左移计算 `q * d`。常量零沿普通除法或取模发射路径处理。

**`Unary`**：

| IR | MIR |
|---|---|
| `Neg` | `AluRR { op: Sub, rd, rs1: P(zero), rs2: x }` |
| `Not`（`i1`） | `AluRI { op: Xor, rd, rs1: x, imm: 1 }` |
| `Not`（`i32`） | `AluRI { op: Xor, rd, rs1: x, imm: -1 }` |

`Not` 按结果类型选择掩码：`i1` 用 1，`i32` 用 -1；操作数先经 `operand`，再交给 `emit_alu`，常量不能直接用其 `ValueId` 当寄存器。布尔值在寄存器中保持 0/1。

**`Cmp`**（结果 0/1）：

| IR op | MIR |
|---|---|
| `Slt` / `Ult` | `slt` / `sltu rd, lhs, rhs` |
| `Sgt` / `Ugt` | `slt` / `sltu rd, rhs, lhs` |
| `Sle` / `Ule` | `slt` / `sltu rd, rhs, lhs`，再 `xori rd, rd, 1` |
| `Sge` / `Uge` | `slt` / `sltu rd, lhs, rhs`，再 `xori rd, rd, 1` |
| `Eq` | `xor rd, lhs, rhs` + `sltiu rd, rd, 1` |
| `Ne` | `xor rd, lhs, rhs` + `sltu rd, zero, rd` |

`Eq` / `Ne` 的某一侧是常数 0 时，省掉 `xor`：`Eq` 用 `sltiu rd, x, 1`，`Ne` 用 `sltu rd, zero, x`。

**`Zext`**：位模式已是 0/1，发 `Copy`，分配阶段会被合并掉。

**访存与地址**：

| IR | 条件 | MIR |
|---|---|---|
| `Load(ptr)`，结果 `i32` / `ptr` | 指针是未落地的 `Gep` / `Alloca`，静态偏移在 12 位内 | `Load Word { base, off }` |
| 同上 | 偏移超范围 / 指针是普通值 | 先把地址算进寄存器，再 `Load { off: 0 }` |
| `Load(ptr)`，结果 `i1` | 同上 | `Load ByteU` |
| `Store { ptr, value }`，值 `i32` / `ptr` | 同上 | `Store Word` |
| `Store`，值 `i1` | 同上 | `Store Byte` |
| `Alloca` | 未被强制落地 | 不单独发；后续 `Gep` / load / store 直接用 `sp + frame.outgoing + 52 + slot.offset` |
| `Alloca` | 被强制落地 | `AddrOfSlot { dst, slot }` |
| `Gep` | 未被强制落地 | 不单独发；地址折成 base + 静态偏移 |
| `Gep` | 被强制落地 | 见 §8.3，结果写进新 vreg |

`Load` 的宽度由**结果值的类型**决定，不检查指针操作数自身的类型：指针操作数即使指向 bool，自身仍为 `ptr`。结果为 `i1` 用 `ByteU`，结果为 `i32` 或 `ptr` 用 `Word`。

**终结 / 调用**：`Jump` / `CondBr` / `Ret` / `Unreachable` 属于独立的 `MTerm`，写入 `MBlock.term`；返回值复制和调用保存在 `insts`。当前条件分支先使用已落地的 0/1 值，下面的比较融合留待 M2。CFG 从选出的 `term.successors()` 建立，两目标相同的条件分支归一成 `Jump`。

| IR | MIR |
|---|---|
| `Phi` | `MPhi`，`incoming` 的块号经 `block_index` 换算 |
| `Br` | `Jump` |
| `CondBr` | `CondBr`；条件可融合时见下，否则先落地 0/1 再 `CondBr Ne reg, zero` |
| `Ret(Some(v))` | `Copy { dst: P(a0), src: Reg(v) }` + `Ret { has_value: true }`；`v` 是常量时发 `Li { dst: P(a0), imm }` |
| `Ret(None)` | `Ret { has_value: false }` |
| `Unreachable` | `Unreachable` |
| `Call { callee: FuncId, args }` | 前 8 个 `Copy` 到 `a0..a7`；其余 `StoreOutgoingArg`；`Call { callee: name, reg_args: min(args.len(), 8) }`；有返回值时 `Copy result, P(a0)` |
| `Memcpy { dst, src, len }` | `dst→a0`、`src→a1`、长度→`a2`，`Call { callee: "memcpy", reg_args: 3 }` |

`sret` 不需要特判：IR 里它已经是 `args[0]`，照常当第一个实参传进 `a0`。`has_calls` 在出现 `Call` / `Memcpy` 时置 true。当前 IR 与 MIR 的调用均按符号名直接调用；MIR 不单独表示汇编指令 `jalr`，它由 `Call` / `Ret` 发射。

只读寄存器访问中，`Call` 隐式 use 前 `reg_args` 个参数寄存器、def 全部 caller-saved；`Ret` 仅在 `has_value` 为 true 时隐式 use `a0`。聚合经 sret 写回内存，返回指令的 `has_value` 为 false。可变访问只遍历显式寄存器，不改写这些隐式操作数。

**`CondBr` 的 `Cmp` 融合**（`use_count == 1` 且未被迫落地）：

| `Cmp` | `CondBr` | 说明 |
|---|---|---|
| `Eq` | `Eq` | — |
| `Ne` | `Ne` | — |
| `Slt` | `Slt` | — |
| `Sle` | `Sge` | 交换两操作数 |
| `Sgt` | `Slt` | 交换两操作数 |
| `Sge` | `Sge` | — |
| `Ult` | `Ult` | — |
| `Ule` | `Uge` | 交换两操作数 |
| `Ugt` | `Ult` | 交换两操作数 |
| `Uge` | `Uge` | — |

分支指令没有立即数形式：常数 0 直接用 `P(zero)`，其它常数先 `Li` 到一个临时 vreg。条件不是可融合的 `Cmp` 时，先按普通 `Cmp` 落地成 0/1，再发 `CondBr Ne reg, zero`。

**入口参数**：前 8 个参数发 `Copy { dst: VReg(param), src: P(a0+i) }`；第 `i >= 8` 个发 `LoadIncomingArg { dst, index: i-8 }`。所有参数复制排在 entry 第一条 IR 指令之前。

**全局地址**：预处理扫所有 `ValueKind::Global` 的使用，在 entry 的参数复制之后统一发 `La { dst: VReg(v.0), sym }`。之后所有块都引用这个 vreg。

### 8.3 GEP 的字节偏移

`Gep { pointee, base, steps }` 按 LLVM 语义走：

- **第 0 个下标**：在“`pointee` 的数组”里选元素，字节偏移 = `index * size_of(pointee)`；`cur` 仍是 `pointee`。
- **第 k > 0 个下标**：在当前聚合 `cur` 里选：
  - `Struct(s)`：只允许常数下标 `i`，字节偏移 = `StructDef.offsets[i]`；`cur` 变成 `fields[i].1`。
  - `Array { elem, .. }`：字节偏移 = `index * size_of(elem)`；`cur` 变成 `elem`。
  - `Vec(inner)`：常数 0 / 1 / 2 分别落在偏移 0 / 4 / 8；`cur` 变成 `inner` / `i32` / `i32`。lowering 只用 0（取 data 指针）。

维护“基址 + 静态偏移”二元组 `(base, off)`：

- 基址是普通值 → `Reg(v)`；基址是未落地的 `Alloca` → `Sp + frame.outgoing + 52 + slot.offset`。
- 常数下标直接累加进 `off`。
- 遇到 `Value` 下标：先把 `off` 加进基址（12 位内 `AluRI Add`，否则 `Li` + `AluRR Add`），`off` 清零；再算 `index * stride`（2 的幂用 `slli`，否则 `Li stride` + `AluRR Mul`），`AluRR Add` 到基址。§8.1 的 `pointee` / `cur` 决定 `stride`。
- 最终用作 load / store 基址时，`off` 在 12 位内就折进 `Load` / `Store` 的 `off`；超范围就先算出地址再用 `off: 0`。
- 被强制落地时，结果写进新 vreg：`AluRI Add dst, base, off`（12 位内），否则 `Li t, off` + `AluRR Add`。

`Sp` 基址在 MIR 里就是 `Reg::P(abi::SP)`；`AddrOfSlot` 只用于把 alloca 本身当值。

### 8.4 并行复制的顺序化

`phi.rs` 为每条前驱边收集 `(dst, src)` 列表，其中 `src` 是 `Operand`（寄存器或立即数）。顺序化结果追加到插入块的 `insts`，执行顺序位于独立的 `term` 之前；拆边直接修改 `term` 并同步 CFG。算法：

```
pending = 去掉 dst == src 的复制
out = []
while pending 非空:
    # Appel 就绪规则：dst 不是任何待处理复制的源
    if 存在 (d, s) 使 pending 里没有 (_, Reg(d)):
        out.push(Copy(d, s)); 从 pending 删除该条; continue
    # 只剩环
    (d, s) = pending[0]
    t = fresh_vreg()
    out.push(Copy(t, s))
    把 pending 里所有源 == s 的复制改成源 == t
out
```

实现用 `source_uses: HashMap<Reg, usize>` 统计 `pending` 中每个寄存器源的出现次数，零计数删除。就绪条件等价于目标不在表中；发出并删除复制后递减其源计数；打断环并替换全部源 `s` 时，将 `s` 的计数整体转移给 `t`。计数仅描述剩余复制，不包含已发出的指令。

立即数源不参与“源”集合，所以永远不阻塞就绪判断。例：

- `{a <- b, b <- 5}`：`a <- b` 的 dst `a` 不是任何源 ⇒ 先发；再发 `b <- 5`。反过来先发 `b <- 5` 会让 `a <- b` 读到 5。
- `{a <- b, b <- a}`：无就绪项 ⇒ 取 `a <- b`，发 `t <- b`，把 `a <- b` 的源 `b` 换成 `t` ⇒ 待处理项为 `{a <- t, b <- a}`，先发 `b <- a`，再发 `a <- t`。

`Copy` 是伪指令；分配阶段做 coalescing，同色复制在发射时省略。

### 8.5 栈帧字节表与 ABI

当前 `Frame` 保存 `alloca`、`spill`、`callee_saved`、`size`、`outgoing`；是否保存 `ra` 直接使用 `MFunction.has_calls`。alloca 槽记录区内偏移，spill 槽记录相对调整后 `sp` 的偏移。

**帧内偏移**（`o` 为最大栈实参区字节数；`sp` 为入口减去 `frame.size` 后的栈指针）：

| 偏移 | 大小 | 内容 |
|---|---|---|
| `sp + 0` | `o` | outgoing args（`StoreOutgoingArg` 的 `4 * index`） |
| `sp + o` | 52 | callee-saved 保留区：`s0..s11` 在 `o + 0..o + 44`，`ra` 在 `o + 48` |
| `sp + o + 52` 起 | alloca 区（含填充） | 先对齐每个槽起点，再按对象大小预留空间 |
| 其后 | spill 区 | 每个溢出 vreg 一个 4 字节槽 |
| 最后 | 尾部填充 | 将整个帧向上取整到 16 字节 |
| `sp + frame.size` | — | 本函数调整前的 `sp`，也是第一个传入栈参数的位置 |

- `outgoing = max over Call (args.len().saturating_sub(8)) * 4`，在下降调用时累计。
- 选择阶段用 `frame.size` 从 0 累计 alloca 区大小。每个对象先按 `type_align` 对齐起点，再记录 `StackSlot { offset: cursor, size: type_size }`，推进 `type_size`；`StackSlot` 没有 `align` 字段。选择结束时加上 `outgoing + 52`。
- 分配器只收集本函数指令及终结指令中的实际 vreg，不遍历 `0..next_vreg`；将当前大小补齐到 4 后，每个 vreg 分配一个 4 字节槽。`Frame.spill[v]` 保存相对当前 `sp` 的字节偏移（`u32`）。
- use 前用 `t0/t1` 载入，def 用 `t2` 承接并写回，同一条指令重复使用同一源时只加载一次；分支操作数也要加载。槽偏移超过 2047 时，用保留的 `t6` 形成 `sp + offset`，再以 0 偏移访问。
- 定帧从 `outgoing + 52`、所有 `outgoing + 52 + slot.offset + slot.size`、所有 `spill_offset + 4` 取最大结束位置，再向上取整到 16。没有任何槽时也至少为 64 字节；52 字节区已含 `ra`，不再追加 4 字节。
- 第 `i >= 8` 个栈实参在 `callee_sp + frame.size + 4 * (i - 8)`；调用者写 `sp + 4 * (i - 8)`。
- 传入栈参数位于调用者的帧中，不计入被调函数的 `size`；`LoadIncomingArg.index` 从第一个栈参数的 0 开始编号。
- `callee_saved` 只列实际用到的 s 寄存器；prologue/epilogue 只存取它们。
- 分配器统计实际写入的 `callee_saved`；选择器遇到会覆盖 `ra` 的调用（含 `Memcpy` 展开的调用）设置 `has_calls`，发射器据此保存／恢复 `ra`。
- 发射器在入口执行 `sp -= size`，在每个正常返回出口先恢复保存的寄存器，再执行 `sp += size`，最后跳回 `ra`。`size` / 槽偏移超出立即数范围时按 §8.6 展开。

例如 `o = 8`、一个 4 字节 alloca、两个 spill：保存区结束于 60，alloca 结束于 64，spill 结束于 72，最终 `size = 80`。传入栈参数从当前 `sp + 80` 开始。

**调用约定**：

| 用途 | 寄存器 |
|---|---|
| 参数 / 返回值 | `a0-a7` / `a0` |
| caller-saved | `ra`、`t0-t6`、`a0-a7` |
| callee-saved | `s0-s11` |
| 保留 | `zero`、`sp`、`gp`、`tp`、`t6`（栈访存／发射用 scratch） |
| 可分配 | 其余 26 个 |

`sret` 的隐藏指针是 `args[0]`，照常走 `a0`。外部边界（机器 `main`、REIMU libc、三个 I/O 包装）与内部函数共用这一套。

### 8.6 伪指令展开与分支松弛

`emit.rs` 的展开规则（`rd` / `rs` 是物理寄存器名）：

| 伪指令 | 展开 |
|---|---|
| `Li { imm }` | 12 位内：`addi rd, zero, imm`；否则 `lui rd, hi` + `addi rd, rd, lo` |
| `La { sym }` | `lui rd, %hi(sym)` + `addi rd, rd, %lo(sym)` |
| `Copy { dst, src }` | 同色：省略；异色：`addi dst, src, 0` |
| `AddrOfSlot { slot }` | `off = frame.outgoing + 52 + frame.alloca[slot].offset`；12 位内 `addi rd, sp, off`；否则材料化 `off` 到 `t6`，再 `add rd, sp, t6` |
| `LoadIncomingArg { index }` | `off = frame.size + 4 * index`；12 位内 `lw dst, off(sp)`；否则先算地址再 `lw dst, 0(tmp)` |
| `StoreOutgoingArg { index }` | `sw src, 4 * index(sp)`；超范围先 `li t6, off` + `add t6, sp, t6` 再 `sw src, 0(t6)` |
| `Jump` | `jal zero, target` |
| `CondBr` | `b<inv> rs1, rs2, skip; jal zero, then; skip: jal zero, else` |
| `Call { callee, .. }` | `lui ra, %hi(callee)` + `jalr ra, %lo(callee)(ra)` |
| `Ret { .. }` | 恢复实际保存的 s 寄存器及 `ra`、回收栈帧，再 `jalr zero, 0(ra)` |
| `Unreachable` | `L: jal zero, L`（每个块一个唯一局部标签） |

**`Li` 的拆分**（与 REIMU 的 `split_lo_hi` 一致）：

```rust
let hi = (imm as u32).wrapping_add(0x800) >> 12;
let lo = ((imm as u32) << 20) as i32 >> 20;   // 符号扩展低 12 位
// 12 位内（-2048..=2047）直接 addi；否则 lui rd, hi; addi rd, rd, lo
```

**条件分支范围处理**：当前每条 `CondBr` 统一发以下形式，条件分支只跨过一条 `jal`：

```asm
b<inv> rs1, rs2, .Lskip
jal     zero, then
.Lskip:
jal     zero, else
```

`<inv>` 是条件取反（`Eq↔Ne`、`Slt↔Sge`、`Ult↔Uge`）。局部标签取 `.L{函数名}_BB{块号}_else`；`jal` 仍有约 ±1 MiB 的限制。后续可按布局距离选择短形式。

### 8.7 数据段

Rx 没有 `static` 声明；源码 `const` 按编译期值使用，不分配全局存储。当前 `Module.globals` 仅含运行时格式串：

1. 全局表非空时输出 `.section .rodata` 和 `.p2align 0`，不输出 `.data` / `.bss`。
2. 定义名与 `La` 引用统一去掉前导 `@`，沿用裸名；`External` 加 `.globl`，`Internal` / `Private` 不加。
3. 从 `global.init` 读取 `ConstKind::Bytes`，每行最多 16 字节输出 `.byte`，每行以换行结束；末尾的 NUL 已在字节序列中，不额外补零。

非字节串初始化器违反当前后端契约，不实现通用聚合全局布局。
