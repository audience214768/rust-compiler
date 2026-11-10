mod backend;
mod frontend;
mod sema;
mod ir;
mod passes;

use frontend::error::{locate, FrontendError};
use frontend::lexer::{lex_all, normalize};
use frontend::parser;
use frontend::Span;
use ir::{lower, printer};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::process;

/// `--stage=` 的取值，与 `manifest.json` 的 `stage` 字段同名。
/// `--entry=` 的取值，与 `metadata.entry` 同名。
///
/// 拼写是我们自己定的：官方运行器既不传也不认这两个开关（`arch.md` §0.5.1）。
/// 真正必须守的官方契约只有退出码口径——**0 = 接受，1 = 正常拒绝**。
const STAGES: [&str; 5] = ["lex", "parse", "semantic", "codegen", "optimization"];
const ENTRIES: [&str; 5] = ["crate", "expression", "typeRef", "item", "letStatement"];

fn main() {
    
    let args: Vec<String> = env::args().collect();
    let mut path: Option<String> = None;
    let mut stage = String::from("optimization");
    let mut entry = String::from("crate");
    let mut emit_ll = false;
    let mut opt = false;
    let mut no_opt = false;

    for arg in &args[1..] {
        if let Some(value) = arg.strip_prefix("--stage=") {
            stage = value.to_string();
        } else if let Some(value) = arg.strip_prefix("--entry=") {
            entry = value.to_string();
        } else if arg == "--emit-ll" {
            emit_ll = true;
        } else if arg == "--opt" {
            opt = true;
        } else if arg == "--no-opt" {
            no_opt = true;
        } else if arg.starts_with("--") {
            eprintln!("未知选项 {arg}");
            process::exit(2);
        } else if path.is_none() {
            path = Some(arg.clone());
        } else {
            eprintln!("多余的位置参数 {arg}");
            process::exit(2);
        }
    }

    let Some(path) = path else {
        eprintln!(
            "用法: {} <源文件> [--stage=<阶段>] [--entry=<入口>] [--emit-ll] [--opt] [--no-opt]",
            args[0]
        );
        eprintln!("  --stage  {}（默认 optimization）", STAGES.join(" | "));
        eprintln!(
            "  --entry  {}（默认 crate；只在 --stage=parse 下有意义）",
            ENTRIES.join(" | ")
        );
        eprintln!("  --emit-ll  跑到中端为止，把 .ll 打到 stdout（`> out.ll` 即得文件）");
        eprintln!("  --opt      --emit-ll 之前先跑中端优化（目前只有 mem2reg）");
        eprintln!("  --no-opt   后端路径跳过中端优化（调试用，隔离后端 bug）");
        process::exit(2);
    };

    // 用法错一律 exit(2)，与"正常拒绝"的 exit(1) 分开——否则拼错选项会被
    // 当成"这个程序被拒了"，负例测试会把我们的 bug 记成通过。
    if !STAGES.contains(&stage.as_str()) {
        eprintln!("未知 --stage={stage}；可选 {}", STAGES.join(" | "));
        process::exit(2);
    }
    if !ENTRIES.contains(&entry.as_str()) {
        eprintln!("未知 --entry={entry}；可选 {}", ENTRIES.join(" | "));
        process::exit(2);
    }
    // `--emit-ll` 要一路跑到中端，与"更早就停"的三个 stage 同时给是自相矛盾的用法。
    if emit_ll && matches!(stage.as_str(), "lex" | "parse" | "semantic") {
        eprintln!("--emit-ll 要跑到中端，与 --stage={stage} 冲突");
        process::exit(2);
    }
    // `--opt` 只表达 `--emit-ll` 旁路要不要优化；后端路径默认优化，用 `--no-opt` 关闭。
    if opt && !emit_ll {
        eprintln!("--opt 只接在 --emit-ll 后面（后端路径默认优化，可用 --no-opt 关闭）");
        process::exit(2);
    }
    if no_opt && (emit_ll || matches!(stage.as_str(), "lex" | "parse" | "semantic")) {
        eprintln!("--no-opt 只作用于 --stage=codegen/optimization");
        process::exit(2);
    }

    // 递归下降遇到深嵌套会爆栈（"被信号打死" = 判分失败）⇒ 放进大栈线程跑。
    let worker = std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(move || compile(&path, &stage, &entry, emit_ll, opt, no_opt))
        .expect("无法创建编译线程");
    // panic 是内部错误，别翻译成 exit(1)：那会让负例靠崩溃通过（假绿）。
    if worker.join().is_err() {
        process::exit(101);
    }
}

/// 64 MiB：实测括号嵌套上限从约 3000 层提到约 1.7 万层（`arch.md` §0.5.2）。
const STACK_SIZE: usize = 64 << 20;

/// 读文件 → 校验 → 归一化 → 按 `--stage=` 分发（外加旁路的 `--emit-ll`）。跑在大栈线程里。
fn compile(path: &str, stage: &str, entry: &str, emit_ll: bool, opt: bool, no_opt: bool) -> ! {
    let raw = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("无法读取 {path}: {e}");
            process::exit(2);
        }
    };

    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        eprintln!("{path}: 文件以 UTF-8 BOM 开头，不在课程子集内");
        process::exit(1);
    }
    if let Some(off) = raw.iter().position(|b| !b.is_ascii()) {
        eprintln!(
            "{path}: 偏移 {off} 处出现非法字节 0x{:02X}，源文件必须是 7-bit ASCII",
            raw[off]
        );
        process::exit(1);
    }

    // CRLF→LF 的单遍归一，必须在 lexer 启动之前（`arch.md` §1.3.1）。
    let src = normalize(&raw);

    // `.ll` 不在 `--stage=` 的取值里：它是中端的旁路产物（`arch.md` §0.5.1）。
    if emit_ll {
        run_emit_ll(path, &src, opt);
    }

    match stage {
        "lex" => dump_tokens(path, &src),
        "parse" => run_parse(path, &src, entry),
        "semantic" => run_semantic(path, &src),
        "codegen" | "optimization" => run_codegen(path, &src, !no_opt),
        _ => unreachable!("--stage 已在 main 里校验"),
    }
}

/// `--stage=lex`：把 token 流打到 stdout，供词法阶段肉眼核对。
fn dump_tokens(path: &str, src: &[u8]) -> ! {
    let toks = match lex_all(src) {
        Ok(toks) => toks,
        Err(e) => report(path, src, &FrontendError::from(e)),
    };
    for token in &toks {
        let text = &src[token.span.start as usize..token.span.end as usize];
        println!(
            "{:<14} {:>5}..{:<5} {:?}",
            format!("{:?}", token.kind),
            token.span.start,
            token.span.end,
            String::from_utf8_lossy(text)
        );
    }
    process::exit(0);
}

/// `--stage=parse`：按 `entry` 挑一个入口跑一遍前端。
///
/// 只看接受/拒绝，**不 dump token**——这个阶段要跑 442 次，打印既脏又慢。
fn run_parse(path: &str, src: &[u8], entry: &str) -> ! {
    let parsed = match entry {
        "crate" => parser::parse_crate(src),
        "expression" => parser::parse_expression(src),
        "typeRef" => parser::parse_type(src),
        "item" => parser::parse_item(src),
        _ => parser::parse_let(src),
    };
    match parsed {
        Ok(_ast) => process::exit(0),
        Err(e) => report(path, src, &e),
    }
}

/// `--stage=semantic`：前端吃完整份 crate，再走语义。
///
/// 语义**不带 `--entry=`**：它是 crate 级的，碎片入口只服务 parser（`arch.md` §0.5.1）。
fn run_semantic(path: &str, src: &[u8]) -> ! {
    let ast = match parser::parse_crate(src) {
        Ok(ast) => ast,
        Err(e) => report(path, src, &e),
    };
    match sema::check(&ast, src) {
        // 产物在这里丢掉——要消费它的走 `--emit-ll`。
        Ok(_checked) => process::exit(0),
        Err(e) => die(path, src, e.span, e.message(src)),
    }
}

/// 中端前半段：解析 → 语义 → lowering。`--emit-ll` 与后端两个出口共用。
fn lower_module(path: &str, src: &[u8]) -> ir::Module {
    let ast = match parser::parse_crate(src) {
        Ok(ast) => ast,
        Err(e) => report(path, src, &e),
    };
    let checked = match sema::check(&ast, src) {
        Ok(checked) => checked,
        Err(e) => die(path, src, e.span, e.message(src)),
    };
    lower::program(&ast, src, checked)
}

/// `--emit-ll`：中端 → printer，把 `.ll` 打到 stdout。
///
/// 中端的两个入口（`arch.md` §2.1）：`lower::program` 把 `Checked` 按值收走
/// （`tys` 移进 `Module`），`printer::print` 只读 `Module`。
fn run_emit_ll(path: &str, src: &[u8], opt: bool) -> ! {
    let mut module = lower_module(path, src);
    if opt {
        passes::optimize(&mut module);
    }

    // `process::exit` 不跑析构 ⇒ 显式 flush，别把末尾留在缓冲里。
    let text = printer::print(&module);
    let mut out = io::stdout();
    out.write_all(text.as_bytes()).ok();
    out.flush().ok();
    process::exit(0);
}

/// `--stage=codegen/optimization`：中端 → 后端，把 `.s` 打到 stdout。
fn run_codegen(path: &str, src: &[u8], optimize: bool) -> ! {
    let mut module = lower_module(path, src);
    if optimize {
        passes::optimize(&mut module);
    }
    let text = backend::generate(&module);
    let mut out = io::stdout();
    out.write_all(text.as_bytes()).ok();
    out.flush().ok();
    process::exit(0);
}

/// 诊断的最终出口：`{path}:{line}:{col}: {消息}` + `exit(1)`。
///
/// 渲染只在这里发生——错误类型自己不带 `src`，「实际是 `X`」那半句
/// 得切 `src[span]` 才知道（`arch.md` §1.1）。各阶段的错误类型都折成
/// `(span, message)` 两样再进来，免得每加一个阶段就复制一份渲染逻辑。
fn die(path: &str, src: &[u8], span: Span, message: String) -> ! {
    // 词法错误的 span 可能被推到文件末尾之外，`locate` 内部会 clamp。
    let (line, col) = locate(src, span.start as usize);
    eprintln!("{path}:{line}:{col}: {message}");
    process::exit(1);
}

fn report(path: &str, src: &[u8], e: &FrontendError) -> ! {
    die(path, src, e.span, e.message(src))
}
