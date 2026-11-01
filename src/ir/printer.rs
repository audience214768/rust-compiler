use std::collections::HashMap;
use std::fmt::Write as _;

use crate::ir::Function;
use crate::sema::tables::TyId;
use crate::sema::{TyArena, TyKind};

use super::{
    BinOp, BlockId, Callee, CmpOp, ConstId, ConstKind, GepIndex, InstId, InstKind, IrTy,
    Linkage, MemLen, Module, Terminator, UnOp, ValueId, ValueKind,
};

/// 源码类型在 `.ll` 里的拼写（`alloca` / `gep` 的 pointee、struct 字段）。
pub fn ty_str(tys: &TyArena, ty: TyId) -> String {
    match tys.kind_of(ty) {
        TyKind::I32 | TyKind::U32 | TyKind::Isize | TyKind::Usize => "i32".to_string(),
        TyKind::Bool => "i1".to_string(),
        TyKind::Unit | TyKind::Never => "{}".to_string(),
        TyKind::Ref { .. } | TyKind::Boxed(_) => "ptr".to_string(),
        TyKind::Vec(_) => "%Vec".to_string(),
        TyKind::Array { elem, len } => format!("[{} x {}]", len, ty_str(tys, elem)),
        TyKind::Struct(s) => format!("%struct.{}", tys.struct_def(s).name),
    }
}

/// IR 机器类型在 `.ll` 里的拼写（签名、load/store、call 的实参）。
pub fn ir_ty_str(tys: &TyArena, ty: IrTy) -> String {
    match ty {
        IrTy::Void => "void".to_string(),
        IrTy::I1 => "i1".to_string(),
        IrTy::I32 => "i32".to_string(),
        IrTy::Ptr(_) => "ptr".to_string(),
        IrTy::Bytes(n) => format!("[{} x i8]", n),
        IrTy::Aggregate(t) => ty_str(tys, t),
    }
}

/// 二元指令的 opcode。
pub fn bin_op_str(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add => "add",
        BinOp::Sub => "sub",
        BinOp::Mul => "mul",
        BinOp::SDiv => "sdiv",
        BinOp::UDiv => "udiv",
        BinOp::SRem => "srem",
        BinOp::URem => "urem",
        BinOp::And => "and",
        BinOp::Or => "or",
        BinOp::Xor => "xor",
        BinOp::Shl => "shl",
        BinOp::LShr => "lshr",
        BinOp::Ashr => "ashr",
    }
}

/// `icmp` 谓词。
pub fn cmp_op_str(op: &CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "eq",
        CmpOp::Ne => "ne",
        CmpOp::Slt => "slt",
        CmpOp::Sle => "sle",
        CmpOp::Sgt => "sgt",
        CmpOp::Sge => "sge",
        CmpOp::Ult => "ult",
        CmpOp::Ule => "ule",
        CmpOp::Ugt => "ugt",
        CmpOp::Uge => "uge",
    }
}

/// 函数 / 全局的 linkage 前缀；`External` 不写。
pub fn linkage_str(linkage: &Linkage) -> &'static str {
    match linkage {
        Linkage::External => "",
        Linkage::Internal => "internal ",
        Linkage::Private => "private ",
    }
}

const HEADER: &str = concat!(
     "target datalayout = \"e-m:e-p:32:32-i64:64-n32-S128\"\n",
    "target triple = \"riscv32-unknown-none-elf\"\n",
);

fn emit_struct_def(m: &Module, ir: &mut String) {
    for struct_id in m.struct_tys.iter() {
        let struct_def = m.tys.struct_def(*struct_id);
        ir.push_str("%struct.");
        ir.push_str(&struct_def.name);
        ir.push_str(" = type {");
        for i in 0..struct_def.fields.len() {
            let ty = struct_def.fields[i].1;
            if i != 0 {
                ir.push_str(",");
            }
            ir.push_str(" ");
            ir.push_str(&ty_str(&m.tys, ty));
        }
        ir.push_str(" }\n");
    }
}

/// 常量的 `.ll` 字面量（不带类型；类型由调用位点写）。
pub fn const_lit(m: &Module, id: ConstId) -> String {
    let c = &m.consts[id.0];
    match &c.kind {
        ConstKind::Int(v) => match c.ty {
            IrTy::I1 => if *v != 0 { "true" } else { "false" }.to_string(),
            IrTy::I32 => (*v as u32 as i32).to_string(),
            _ => unreachable!("Int 常量只挂 I1/I32"),
        },
        ConstKind::Zero => "zeroinitializer".to_string(),
        ConstKind::Null => "null".to_string(),
        ConstKind::Bytes(bytes) => bytes_lit(bytes),
        ConstKind::Aggregate(elems) => match c.ty {
            IrTy::Aggregate(ty) => aggregate_lit(m, ty, elems),
            _ => unreachable!("Aggregate 常量必须挂 IrTy::Aggregate"),
        },
    }
}

/// `c"..."`：可打印 ASCII 原样，`"` / `\` 与其余字节写成 `\XX`。
fn bytes_lit(bytes: &[u8]) -> String {
    let mut s = String::from("c\"");
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
            s.push(b as char);
        } else {
            write!(s, "\\{:02X}", b).unwrap();
        }
    }
    s.push('"');
    s
}

/// 聚合常量按 `Const.ty` 指着的源码类型展开。
fn aggregate_lit(m: &Module, ty: TyId, elems: &[ConstId]) -> String {
    match m.tys.kind_of(ty) {
        TyKind::Array { elem, len } => {
            debug_assert_eq!(elems.len(), len as usize, "数组常量的元素个数");
            let elem_ty = ty_str(&m.tys, elem);
            let parts: Vec<String> = elems
                .iter()
                .map(|id| format!("{} {}", elem_ty, const_lit(m, *id)))
                .collect();
            format!("[{}]", parts.join(", "))
        }
        TyKind::Struct(s) => {
            let fields = &m.tys.struct_def(s).fields;
            debug_assert_eq!(elems.len(), fields.len(), "struct 常量的元素个数");
            let parts: Vec<String> = elems
                .iter()
                .zip(fields)
                .map(|(id, (_, field_ty))| {
                    format!("{} {}", ty_str(&m.tys, *field_ty), const_lit(m, *id))
                })
                .collect();
            format!("{{ {} }}", parts.join(", "))
        }
        _ => unreachable!("Aggregate 常量只支持 Array/Struct"),
    }
}

fn emit_global_def(m: &Module, ir: &mut String) {
    for global in m.globals.iter() {
        ir.push_str(&global.name);
        ir.push_str(" = ");
        ir.push_str(linkage_str(&global.linkage));
        ir.push_str("unnamed_addr constant ");
        ir.push_str(&ir_ty_str(&m.tys, global.ty));
        ir.push(' ');
        ir.push_str(&const_lit(m, global.init));
        ir.push('\n');
    }
}

fn emit_func_declare(m: &Module, ir: &mut String, func: &Function) {
    ir.push_str("declare ");
    ir.push_str(&ir_ty_str(&m.tys, func.ret));
    ir.push(' ');
    ir.push_str(&func.name);
    ir.push('(');
    for i in 0..func.params.len() {
        if i != 0 {
            ir.push_str(", ");
        }
        ir.push_str(&ir_ty_str(&m.tys, m.values[func.params[i].0].ty));
    }
    if func.var_args {
        if !func.params.is_empty() {
            ir.push_str(", ");
        }
        ir.push_str("...");
    }
    ir.push_str(")\n");
}

fn emit_func(m: &Module, ir: &mut String) {
    for func in m.funcs.iter() {
        if func.blocks.is_empty() {
            emit_func_declare(m, ir, func);
        } else {
            FnPrinter::new(m, ir).run(func);
        }
    }
}



pub fn print(m: &Module) -> String {
    let mut ir = String::with_capacity(4096);
    ir.push_str(HEADER);
    ir.push_str("%Vec = type { ptr, i32, i32 }\n");
    emit_struct_def(m, &mut ir);
    emit_global_def(m, &mut ir);
    emit_func(m, &mut ir);
    if m.insts.iter().any(|i| matches!(&i.kind, InstKind::Memcpy { .. })) {
        ir.push_str("declare void @memcpy(ptr, ptr, i32)\n");
    }
    ir
}

struct FnPrinter<'a> {
    m: &'a Module,
    ir: &'a mut String,
    names: HashMap<ValueId, u32>,
    names_index: u32,
    labels: HashMap<BlockId, String>,
}

impl<'a> FnPrinter<'a> {
    fn new(m: &'a Module, ir: &'a mut String) -> Self {
        Self {
            m,
            ir,
            names: HashMap::new(),
            names_index: 0,
            labels: HashMap::new(),
        }
    }
    fn value_name(&mut self, value_id: ValueId) -> u32 {
        if self.names.contains_key(&value_id) {
            self.names[&value_id]
        } else {
            self.names.insert(value_id, self.names_index);
            self.names_index += 1;
            self.names_index - 1
        }
    }
    fn number(&mut self, func: &Function) {
        for param in func.params.iter() {
            self.value_name(*param);
        }
        for i in 0..func.blocks.len() {
            let block_id = func.blocks[i];
            for inst_id in self.m.blocks[block_id.0].insts.iter() {
                if let Some(value_id) = self.m.insts[inst_id.0].result {
                    self.value_name(value_id);
                }
            }
            if i == 0 {
                self.labels.insert(block_id, "entry".to_string());
            } else {
                self.labels.insert(block_id, format!("bb{}", i));
            }
        }
    }
    fn header(&mut self, func: &Function) {
        self.ir.push_str("define ");
        self.ir.push_str(linkage_str(&func.linkage));
        self.ir.push_str(&ir_ty_str(&self.m.tys, func.ret));
        self.ir.push_str(" ");
        self.ir.push_str(&func.name);
        self.ir.push_str("(");
        for i in 0..func.params.len() {
            let value_id = func.params[i];
            if i != 0 {
                self.ir.push_str(", ");
            }
            self.ir.push_str(&ir_ty_str(&self.m.tys, self.m.values[value_id.0].ty));
            self.ir.push_str(" ");
            self.ir.push_str(&format!("%{}", self.names[&value_id]));
        }
        self.ir.push_str(") {\n");
    }
    fn blocks(&mut self, func: &Function) {
        for block_id in func.blocks.iter() {
            let label = self.labels[block_id].clone();
            writeln!(self.ir, "{label}:").unwrap();
            for i in 0..self.m.blocks[block_id.0].insts.len() {
                let inst_id = self.m.blocks[block_id.0].insts[i];
                self.inst(inst_id);
            }
            self.term(*block_id);
        }
        self.ir.push_str("}\n");
    }
    fn run(&mut self, func: &Function) {
        self.number(func);
        self.header(func);
        self.blocks(func);
    }

    /// 操作数：`%n` / `@符号` / 常量字面量（不带类型）。
    fn name(&self, value_id: ValueId) -> String {
        match &self.m.values[value_id.0].kind {
            ValueKind::Inst(_) | ValueKind::Param { .. } => {
                format!("%{}", self.names[&value_id])
            }
            ValueKind::Const(id) => const_lit(self.m, *id),
            ValueKind::Global(id) => self.m.globals[id.0].name.clone(),
            ValueKind::Func(id) => self.m.funcs[id.0].name.clone(),
        }
    }
    fn typed(&self, value_id: ValueId) -> String {
        format!(
            "{} {}",
            ir_ty_str(&self.m.tys, self.m.values[value_id.0].ty),
            self.name(value_id)
        )
    }
    fn result_ty(&self, inst_id: InstId) -> IrTy {
        let value_id = self.m.insts[inst_id.0].result.expect("该指令有结果");
        self.m.values[value_id.0].ty
    }
    fn prefix(&self, inst_id: InstId) -> String {
        match self.m.insts[inst_id.0].result {
            Some(value_id) => format!("%{} = ", self.names[&value_id]),
            None => String::new(),
        }
    }

    fn inst(&mut self, inst_id: InstId) {
        let pfx = self.prefix(inst_id);
        match &self.m.insts[inst_id.0].kind {
            InstKind::Phi { incomings } => {
                let ty = ir_ty_str(&self.m.tys, self.result_ty(inst_id));
                let parts: Vec<String> = incomings
                    .iter()
                    .map(|(value, block)| format!("[ {}, %{} ]", self.name(*value), self.labels[block]))
                    .collect();
                writeln!(self.ir, "  {pfx}phi {ty} {}", parts.join(", ")).unwrap();
            }
            InstKind::Binary { lhs, rhs, op } => {
                let op = bin_op_str(op);
                let lhs = self.typed(*lhs);
                let rhs = self.name(*rhs);
                writeln!(self.ir, "  {pfx}{op} {lhs}, {rhs}").unwrap();
            }
            InstKind::Unary { op, value } => match op {
                UnOp::Neg => {
                    let value = self.name(*value);
                    writeln!(self.ir, "  {pfx}sub i32 0, {value}").unwrap();
                }
                UnOp::Not => {
                    let ty = self.m.values[value.0].ty;
                    let imm = if ty == IrTy::I1 { "true" } else { "-1" };
                    let ty = ir_ty_str(&self.m.tys, ty);
                    let value = self.name(*value);
                    writeln!(self.ir, "  {pfx}xor {ty} {value}, {imm}").unwrap();
                }
            },
            InstKind::Load(ptr) => {
                let ty = self.result_ty(inst_id);
                let align = ir_align(&self.m.tys, ty);
                let ty = ir_ty_str(&self.m.tys, ty);
                let ptr = self.name(*ptr);
                writeln!(self.ir, "  {pfx}load {ty}, ptr {ptr}, align {align}").unwrap();
            }
            InstKind::Store { ptr, value } => {
                let ty = self.m.values[value.0].ty;
                let align = ir_align(&self.m.tys, ty);
                let ty = ir_ty_str(&self.m.tys, ty);
                let value = self.name(*value);
                let ptr = self.name(*ptr);
                writeln!(self.ir, "  {pfx}store {ty} {value}, ptr {ptr}, align {align}").unwrap();
            }
            InstKind::Gep { pointee, base, steps } => {
                let pointee = ty_str(&self.m.tys, *pointee);
                let base = self.name(*base);
                let mut indices = String::new();
                for step in steps {
                    let index = match step {
                        GepIndex::Const(n) => n.to_string(),
                        GepIndex::Value(value) => self.name(*value),
                    };
                    write!(indices, ", i32 {index}").unwrap();
                }
                writeln!(self.ir, "  {pfx}getelementptr {pointee}, ptr {base}{indices}").unwrap();
            }
            InstKind::Cmp { lhs, rhs, op } => {
                let op = cmp_op_str(op);
                let lhs = self.typed(*lhs);
                let rhs = self.name(*rhs);
                writeln!(self.ir, "  {pfx}icmp {op} {lhs}, {rhs}").unwrap();
            }
            InstKind::Zext { val } => {
                let from = self.typed(*val);
                let to = ir_ty_str(&self.m.tys, self.result_ty(inst_id));
                writeln!(self.ir, "  {pfx}zext {from} to {to}").unwrap();
            }
            InstKind::Call { callee, args } => {
                let ret = match self.m.insts[inst_id.0].result {
                    Some(value) => ir_ty_str(&self.m.tys, self.m.values[value.0].ty),
                    None => "void".to_string(),
                };
                let callee = match callee {
                    Callee::Direct(func) => self.m.funcs[func.0].name.clone(),
                    Callee::Indirect(value) => self.name(*value),
                };
                let args: Vec<String> = args.iter().map(|arg| self.typed(*arg)).collect();
                writeln!(self.ir, "  {pfx}call {ret} {callee}({})", args.join(", ")).unwrap();
            }
            InstKind::Alloca(ty) => {
                let align = self.m.tys.align_of(*ty);
                let ty = ty_str(&self.m.tys, *ty);
                writeln!(self.ir, "  {pfx}alloca {ty}, align {align}").unwrap();
            }
            InstKind::Nop => {}
            InstKind::Memcpy { dst, src, len } => {
                let dst = self.name(*dst);
                let src = self.name(*src);
                let len = match len {
                    MemLen::Const(n) => n.to_string(),
                    MemLen::Value(value) => self.name(*value),
                };
                writeln!(self.ir, "  {pfx}call void @memcpy(ptr {dst}, ptr {src}, i32 {len})").unwrap();
            }
        }
    }

    fn term(&mut self, block_id: BlockId) {
        match &self.m.blocks[block_id.0].terminator {
            Terminator::Unreachable => self.ir.push_str("  unreachable\n"),
            Terminator::Ret(None) => self.ir.push_str("  ret void\n"),
            Terminator::Ret(Some(value)) => {
                let value = self.typed(*value);
                writeln!(self.ir, "  ret {value}").unwrap();
            }
            Terminator::Br(block) => {
                let label = self.labels[block].clone();
                writeln!(self.ir, "  br label %{label}").unwrap();
            }
            Terminator::CondBr { cond, then_branch, else_branch } => {
                let cond = self.name(*cond);
                let then_label = self.labels[then_branch].clone();
                let else_label = self.labels[else_branch].clone();
                writeln!(self.ir, "  br i1 {cond}, label %{then_label}, label %{else_label}").unwrap();
            }
        }
    }
}

/// load / store 的对齐：标量按 ABI，聚合按布局。
fn ir_align(tys: &TyArena, ty: IrTy) -> u32 {
    match ty {
        IrTy::I1 | IrTy::Bytes(_) => 1,
        IrTy::I32 | IrTy::Ptr(_) => 4,
        IrTy::Aggregate(inner) => tys.align_of(inner),
        IrTy::Void => 1,
    }
}




#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parser;
    use crate::ir::lower;
    use crate::sema::{self, TyKind};

    fn lower_src(src: &str) -> Module {
        let ast = parser::parse_crate(src.as_bytes()).unwrap();
        let checked = sema::check(&ast, src.as_bytes()).unwrap();
        lower::program(&ast, src.as_bytes(), checked)
    }

    #[test]
    fn blocks_number_values_in_text_order() {
        let m = lower_src(
            "fn add(a: i32, b: i32) -> i32 { a + b }\n\
             fn pick(c: bool) -> i32 { if c { 1 } else { 2 } }\n\
             fn main() {}",
        );
        let ir = print(&m);
        for line in [
            "define internal i32 @__rx.add(i32 %0, i32 %1) {",
            "store i32 %0, ptr %2, align 4",
            "%4 = load i32, ptr %2, align 4",
            "%6 = add i32 %4, %5",
            "ret i32 %6",
            "br i1 %3, label %bb1, label %bb2",
            "bb3:",
            "ret i32 %4",
        ] {
            assert!(ir.contains(line), "缺少 {line:?}\n{ir}");
        }
    }

    #[test]
    fn declarations_keep_the_at_sign_and_varargs() {
        let m = lower_src("fn main() { println_i32(1); }");
        let ir = print(&m);
        assert!(ir.contains("declare i32 @printf(ptr, ...)\n"), "{ir}");
        assert!(!ir.contains("@@"), "{ir}");
    }

    #[test]
    fn const_literals_cover_scalars_and_bytes() {
        let mut m = lower_src("fn main() {}");
        let unit = m.tys.intern(TyKind::Unit);
        let cases = [
            (ConstKind::Int(1), IrTy::I1, "true"),
            (ConstKind::Int(0), IrTy::I1, "false"),
            (ConstKind::Int(-1), IrTy::I32, "-1"),
            (ConstKind::Int(4294967295), IrTy::I32, "-1"),
            (ConstKind::Zero, IrTy::I32, "zeroinitializer"),
            (ConstKind::Null, IrTy::Ptr(unit), "null"),
            (ConstKind::Bytes(vec![b'"', b'\\', 0, b'A']), IrTy::Bytes(4), "c\"\\22\\5C\\00A\""),
        ];
        for (kind, ty, want) in cases {
            let id = m.push_const(kind, ty);
            assert_eq!(const_lit(&m, id), want);
        }
    }
}
