pub mod builtins;
pub mod lower;
pub mod printer;

use crate::sema::tables::{TyId};
use crate::frontend::Span;
use crate::sema::{TyArena, FnSig, StructId, TyKind};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct InstId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FuncId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConstId(pub(crate) usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlobalId(pub(crate) usize);

/// IR 的机器类型，与 `TyArena` 里的源码类型是两个类型空间。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum IrTy {
    Void,
    I1,
    I32,
    Ptr(TyId),
    /// `[N x i8]`：源码类型系统写不出来的那一个（格式串全局的内容类型）。
    Bytes(u32),
    /// 聚合的内容类型（常量 / 全局）：形状由源码类型给出。
    Aggregate(TyId),
}

impl IrTy {
    /// 源码类型 `ty` 的一个值（不是地址）在 IR 里的类型。
    pub fn of(tys: &TyArena, ty: TyId) -> IrTy {
        match tys.kind_of(ty) {
            TyKind::Bool => IrTy::I1,
            TyKind::I32 | TyKind::U32 | TyKind::Isize | TyKind::Usize => IrTy::I32,
            TyKind::Unit | TyKind::Never => IrTy::Void,
            TyKind::Ref { mutable: _, inner } | TyKind::Boxed(inner) => IrTy::Ptr(inner),
            TyKind::Vec(_) | TyKind::Array { .. } | TyKind::Struct(_) => IrTy::Aggregate(ty),
        }
    }
    /// 形参 / 槽位按 ABI 落地的类型：聚合走指针。
    pub fn param(tys: &TyArena, ty: TyId) -> IrTy {
        if is_aggregate(tys, ty) {
            IrTy::Ptr(ty)
        } else {
            IrTy::of(tys, ty)
        }
    }
}

/// 只住内存、传地址的那些类型（`is_scalar` 之外，另外把 0 字节的 `Unit`/`Never` 排除）。
pub fn is_aggregate(tys: &TyArena, ty: TyId) -> bool {
    matches!(
        tys.kind_of(ty),
        TyKind::Vec(_) | TyKind::Array { .. } | TyKind::Struct(_)
    )
}

pub enum ConstKind {
    Int(i32),
    Zero,
    /// 空指针；类型必须是 `Ptr(_)`（`Zero` 不得挂指针）。
    Null,
    Aggregate(Vec<ConstId>),
    /// 字节串（格式串）：类型恒为 `[N x i8]`，N = len。
    Bytes(Vec<u8>),
}

pub struct Const {
    pub kind: ConstKind,
    pub ty: IrTy,
}

pub enum Linkage {
    External,
    Internal,
    Private,
}

pub struct Global {
    pub name: String,
    pub ty: IrTy,
    pub init: ConstId,
    pub linkage: Linkage
}

pub enum ValueKind {
    Inst(InstId),
    Param {
        func_id: FuncId,
        index: usize,
    },
    Const(ConstId),
    Global(GlobalId),
}


pub struct Value {
    pub kind: ValueKind,
    /// 只许 `I1` / `I32` / `Ptr(_)`：聚合只住内存，`Void` 走 `emit_void`。
    pub ty: IrTy,
}


pub enum Terminator {
    Unreachable,
    Ret(Option<ValueId>),
    Br(BlockId),
    CondBr {
        cond: ValueId,
        then_branch: BlockId,
        else_branch: BlockId,
    },
}

impl Terminator {
    /// 终结指令里的值操作数：只有 `ret` 的返回值和 `cond_br` 的条件。
    pub fn operands(&self) -> Vec<ValueId> {
        match self {
            Terminator::Ret(Some(value)) => vec![*value],
            Terminator::CondBr { cond, .. } => vec![*cond],
            _ => Vec::new(),
        }
    }

    /// 改写第 `index` 个值操作数；编号与 `operands()` 同序。
    pub fn set_operand(&mut self, index: usize, value: ValueId) {
        match self {
            Terminator::Ret(Some(v)) if index == 0 => *v = value,
            Terminator::CondBr { cond, .. } if index == 0 => *cond = value,
            _ => {}
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub enum GepIndex {
    Const(i32),
    Value(ValueId),
}

#[derive(Copy, Clone)]
pub enum BinOp {
    Add, Sub, Mul,
    SDiv, UDiv, SRem, URem,
    And, Or, Xor,
    Shl, LShr, Ashr,
}

#[derive(Copy, Clone)]
pub enum UnOp {
    Neg, Not
}

#[derive(Copy, Clone)]
pub enum CmpOp {
    Eq, Ne,
    Slt, Sle, Sgt, Sge,
    Ult, Ule, Ugt, Uge,
}

#[derive(Copy, Clone)]
pub enum MemLen {
    Const(u32),
    Value(ValueId),
}

/// 克隆指令内容时，操作数仍保留原来的 ID。
#[derive(Clone)]
pub enum InstKind {
    Phi {
        incomings: Vec<(ValueId, BlockId)>
    },
    Binary {
        lhs: ValueId,
        rhs: ValueId,
        op: BinOp,
    },
    Unary {
        op: UnOp,
        value: ValueId
    },
    Load(ValueId),
    Store {
        ptr: ValueId,
        value: ValueId,
    },
    Gep {
        pointee: TyId,
        base: ValueId,
        steps: Vec<GepIndex>,
    },
    Cmp {
        lhs: ValueId,
        rhs: ValueId,
        op: CmpOp,
    },
    Zext {
        value: ValueId,
    },
    Call {
        callee: FuncId,
        args: Vec<ValueId>,
    },
    Alloca(TyId),
    /// 墓碑：被删指令的占位；无结果、无操作数，printer 跳过。
    Nop,
    Memcpy {
        dst: ValueId,
        src: ValueId,
        len: MemLen,
    }
}

impl InstKind {
    pub fn operands(&self) -> Vec<ValueId> {
        match self {
            InstKind::Phi { incomings } => incomings.iter().map(|(v, _)| *v).collect(),
            InstKind::Binary { lhs, rhs, .. } | InstKind::Cmp { lhs, rhs, .. } => vec![*lhs, *rhs],
            InstKind::Unary { value, .. } | InstKind::Zext { value } => vec![*value],
            InstKind::Load(ptr) => vec![*ptr],
            InstKind::Store { ptr, value } => vec![*ptr, *value],
            InstKind::Gep { base, steps, .. } => {
                let mut out = vec![*base];
                out.extend(steps.iter().filter_map(|step| match step {
                    GepIndex::Value(value) => Some(*value),
                    GepIndex::Const(_) => None,
                }));
                out
            }
            InstKind::Call { args, .. } => args.clone(),
            InstKind::Alloca(_) | InstKind::Nop => Vec::new(),
            InstKind::Memcpy { dst, src, len } => {
                let mut out = vec![*dst, *src];
                if let MemLen::Value(value) = len {
                    out.push(*value);
                }
                out
            }
        }
    }

    /// 改写第 `index` 个值操作数；编号与 `operands()` 同序。
    pub fn set_operand(&mut self, index: usize, value: ValueId) {
        match self {
            InstKind::Phi { incomings } => incomings[index as usize].0 = value,
            InstKind::Binary { lhs, rhs, .. } | InstKind::Cmp { lhs, rhs, .. } => {
                if index == 0 {
                    *lhs = value;
                } else {
                    *rhs = value;
                }
            }
            InstKind::Unary { value: v, .. } | InstKind::Zext { value: v } => *v = value,
            InstKind::Load(ptr) => *ptr = value,
            InstKind::Store { ptr, .. } if index == 0 => *ptr = value,
            InstKind::Store { value: v, .. } => *v = value,
            InstKind::Gep { base, steps, .. } => {
                if index == 0 {
                    *base = value;
                    return;
                }
                let mut k = 1;
                for step in steps {
                    if let GepIndex::Value(v) = step {
                        if k == index {
                            *v = value;
                            return;
                        }
                        k += 1;
                    }
                }
            }
            InstKind::Call { args, .. } => {
                if let Some(arg) = args.get_mut(index as usize) {
                    *arg = value;
                }
            }
            InstKind::Alloca(_) | InstKind::Nop => {}
            InstKind::Memcpy { dst, src, len } => match index {
                0 => *dst = value,
                1 => *src = value,
                _ => {
                    if let MemLen::Value(v) = len {
                        *v = value;
                    }
                }
            },
        }
    }
}

pub struct Instruction {
    pub kind: InstKind,
    pub result: Option<ValueId>,
    pub span: Span,
}

impl Instruction {
    pub(crate) fn make_nop(&mut self) {
        self.kind = InstKind::Nop;
        self.result = None;
    }
}

pub struct BasicBlock {
    pub insts: Vec<InstId>,
    pub terminator: Terminator,
    pub span: Span,
}

pub struct Function {
    pub name: String,
    /// 空 = 只有声明，没有函数体。
    pub blocks: Vec<BlockId>,
    pub ret: IrTy,
    /// 聚合返回：`Some(R)` ⇒ `params[0]` 是调用方给的返回槽地址。
    pub sret: Option<TyId>,
    pub params: Vec<ValueId>,
    pub linkage: Linkage,
    pub var_args: bool,
    pub span: Span,
}

pub struct Module {
    pub funcs: Vec<Function>,
    pub blocks: Vec<BasicBlock>,
    pub values: Vec<Value>,
    pub globals: Vec<Global>,
    pub consts: Vec<Const>,
    pub insts: Vec<Instruction>,
    pub tys: TyArena,
    /// 打印 `.ll` 时要写出的 struct 类型，依赖后序（字段在前，自身在后）。
    pub struct_tys: Vec<StructId>,
}

impl Module {
    fn new(tys: TyArena) -> Self {
        Self {
            funcs: Vec::new(),
            blocks: Vec::new(),
            values: Vec::new(),
            globals: Vec::new(),
            consts: Vec::new(),
            insts: Vec::new(),
            tys,
            struct_tys: Vec::new(),
        }
    }

    /// 登记一个会出现在 `.ll` 文本里的类型（按值展开嵌套）。
    fn note_ty(&mut self, ty: TyId) {
        match self.tys.kind_of(ty) {
            TyKind::Struct(s) => {
                if self.struct_tys.contains(&s) {
                    return;
                }
                let fields: Vec<TyId> = self.tys.struct_def(s)
                    .fields.iter().map(|(_, t)| *t).collect();
                for t in fields {
                    self.note_ty(t);
                }
                self.struct_tys.push(s);
            }
            TyKind::Array { elem, .. } => self.note_ty(elem),
            _ => {}
        }
    }
    pub fn begin_block(&mut self, func_id: FuncId, span: Span) -> BlockId {
        self.blocks.push(BasicBlock { 
            insts: Vec::new(), 
            terminator: Terminator::Unreachable, 
            span
        });
        self.funcs[func_id.0].blocks.push(BlockId(self.blocks.len() - 1));
        BlockId(self.blocks.len() - 1)
    }
    pub fn finish_block(&mut self, block_id: BlockId, terminator: Terminator) {
        self.blocks[block_id.0].terminator = terminator;
    }

    pub(crate) fn remap_operands(&mut self, func_id: FuncId, mut map: impl FnMut(ValueId) -> ValueId) {
        for &block_id in &self.funcs[func_id.0].blocks {
            let block = &mut self.blocks[block_id.0];
            for &inst_id in &block.insts {
                let kind = &mut self.insts[inst_id.0].kind;
                for (index, operand) in kind.operands().into_iter().enumerate() {
                    let value = map(operand);
                    if value != operand {
                        kind.set_operand(index, value);
                    }
                }
            }
            for (index, operand) in block.terminator.operands().into_iter().enumerate() {
                let value = map(operand);
                if value != operand {
                    block.terminator.set_operand(index, value);
                }
            }
        }
    }

    fn push_const(&mut self, kind: ConstKind, ty: IrTy) -> ConstId {
        if let IrTy::Aggregate(t) = ty {
            self.note_ty(t);
        }
        self.consts.push(Const { kind, ty });
        ConstId(self.consts.len() - 1)
    }
    fn push_value(&mut self, kind: ValueKind, ty: IrTy) -> ValueId {
        match ty {
            IrTy::Ptr(t) | IrTy::Aggregate(t) => self.note_ty(t),
            _ => {}
        }
        self.values.push(Value { kind, ty });
        ValueId(self.values.len() - 1)
    }
    /// 登记指令，由调用方决定插入哪个块及其位置。已有结果时更新它的定义。
    pub(crate) fn push_inst(&mut self, inst: InstKind, result: Option<ValueId>, span: Span) -> InstId {
        match &inst {
            InstKind::Alloca(t) => self.note_ty(*t),
            InstKind::Gep { pointee, .. } => self.note_ty(*pointee),
            _ => {}
        }
        let inst_id = InstId(self.insts.len());
        if let Some(result) = result {
            self.values[result.0].kind = ValueKind::Inst(inst_id);
        }
        self.insts.push(Instruction { kind: inst, result, span });
        inst_id
    }
    pub(crate) fn push_value_inst(&mut self, inst: InstKind, result_ty: IrTy, span: Span) -> (InstId, ValueId) {
        debug_assert!(result_ty != IrTy::Void, "没有结果的指令走 emit_void");
        let inst_id = self.push_inst(inst, None, span);
        let result = self.push_value(ValueKind::Inst(inst_id), result_ty);
        self.insts[inst_id.0].result = Some(result);
        (inst_id, result)
    }
    fn emit_void(&mut self, block_id: BlockId, inst: InstKind, span: Span) {
        let inst_id = self.push_inst(inst, None, span);
        self.blocks[block_id.0].insts.push(inst_id);
    }
    fn emit_value(&mut self, block_id: BlockId, inst: InstKind, result_ty: IrTy, span: Span) -> ValueId {
        let (inst_id, result) = self.push_value_inst(inst, result_ty, span);
        self.blocks[block_id.0].insts.push(inst_id);
        result
    }
    pub(crate) fn prepend_phi(&mut self, block_id: BlockId, ty: IrTy) -> (InstId, ValueId) {
        let span = self.blocks[block_id.0].span;
        let (inst_id, result) = self.push_value_inst(InstKind::Phi { incomings: Vec::new() }, ty, span);
        self.blocks[block_id.0].insts.insert(0, inst_id);
        (inst_id, result)
    }
    fn param(&self, func_id: FuncId, index: usize) -> ValueId {
        self.funcs[func_id.0].params[index]
    }
    fn begin_fn(&mut self, name: String, sig: &FnSig, span: Span) -> FuncId {
        let (ret, sret) = if is_aggregate(&self.tys, sig.ret) {
            (IrTy::Void, Some(sig.ret))
        } else {
            (IrTy::of(&self.tys, sig.ret), None)
        };
        let mut params = Vec::new();
        if let Some(recv) = &sig.recv {
            params.push(IrTy::param(&self.tys, recv.ty));
        }
        for param in &sig.params {
            params.push(IrTy::param(&self.tys, param.ty));
        }
        self.start_function(name, ret, sret, &params, Linkage::Internal, false, span, true)
    }

    /// 统一建函数壳：sret 固定是 `params[0]`，receiver/普通形参依次后移。
    fn start_function(
        &mut self,
        name: String,
        ret: IrTy,
        sret: Option<TyId>,
        param_tys: &[IrTy],
        linkage: Linkage,
        var_args: bool,
        span: Span,
        with_entry: bool,
    ) -> FuncId {
        if let Some(ty) = sret {
            self.note_ty(ty);
        }
        if let IrTy::Aggregate(ty) = ret {
            self.note_ty(ty);
        }
        let func_id = FuncId(self.funcs.len());
        let mut params = Vec::new();
        let mut index = 0;
        if let Some(ty) = sret {
            params.push(self.push_value(
                ValueKind::Param { func_id, index },
                IrTy::Ptr(ty),
            ));
            index += 1;
        }
        for ty in param_tys {
            params.push(self.push_value(
                ValueKind::Param { func_id, index },
                *ty,
            ));
            index += 1;
        }
        self.funcs.push(Function {
            name,
            blocks: Vec::new(),
            ret,
            sret,
            params,
            linkage,
            var_args,
            span,
        });
        if with_entry {
            self.begin_block(func_id, span);
        }
        func_id
    }

    fn begin_raw_fn(
        &mut self,
        name: String,
        ret: IrTy,
        sret: Option<TyId>,
        params: &[IrTy],
        linkage: Linkage,
        span: Span,
    ) -> FuncId {
        self.start_function(name, ret, sret, params, linkage, false, span, true)
    }

    fn declare(
        &mut self,
        name: String,
        ret: IrTy,
        params: &[IrTy],
        var_args: bool,
        span: Span,
    ) -> FuncId {
        self.start_function(name, ret, None, params, Linkage::External, var_args, span, false)
    }

    pub(crate) fn const_value(&mut self, kind: ConstKind, ty: IrTy) -> ValueId {
        let cid = self.push_const(kind, ty);
        self.push_value(ValueKind::Const(cid), ty)
    }
    pub(crate) fn set_const(&mut self, value: ValueId, kind: ConstKind) {
        let cid = self.push_const(kind, self.values[value.0].ty);
        self.values[value.0].kind = ValueKind::Const(cid);
    }
    fn const_int(&mut self, value: i32, ty: IrTy) -> ValueId {
        self.const_value(ConstKind::Int(value), ty)
    }

    fn const_null(&mut self, ty: IrTy) -> ValueId {
        debug_assert!(matches!(ty, IrTy::Ptr(_)), "Null 只能挂指针");
        self.const_value(ConstKind::Null, ty)
    }

    /// 建一个私有字节串全局，并返回它作为操作数的值（裸 `ptr`）。
    fn global_str(&mut self, name: String, bytes: Vec<u8>) -> ValueId {
        let len = bytes.len() as u32;
        let cid = self.push_const(ConstKind::Bytes(bytes), IrTy::Bytes(len));
        self.globals.push(Global {
            name,
            ty: IrTy::Bytes(len),
            init: cid,
            linkage: Linkage::Private,
        });
        let gid = GlobalId(self.globals.len() - 1);
        let unit = self.tys.intern(TyKind::Unit);
        self.push_value(ValueKind::Global(gid), IrTy::Ptr(unit))
    }

    fn global_value(&mut self, gid: GlobalId, ty: IrTy) -> ValueId {
        self.push_value(ValueKind::Global(gid), ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 逐槽改写成 `100 + k`，最后必须原样从 `operands()` 读回来。
    fn round_trip(mut kind: InstKind, operands: &[usize]) {
        let expect = |base: usize| -> Vec<ValueId> {
            (0..operands.len()).map(|k| ValueId(base + k)).collect()
        };
        assert_eq!(kind.operands(), expect(0));
        for k in 0..operands.len() {
            kind.set_operand(k, ValueId(100 + k));
        }
        assert_eq!(kind.operands(), expect(100));
    }

    #[test]
    fn inst_operand_slots_round_trip() {
        round_trip(
            InstKind::Phi { incomings: vec![(ValueId(0), BlockId(0)), (ValueId(1), BlockId(1))] },
            &[0, 1],
        );
        round_trip(InstKind::Binary { lhs: ValueId(0), rhs: ValueId(1), op: BinOp::Add }, &[0, 1]);
        round_trip(InstKind::Cmp { lhs: ValueId(0), rhs: ValueId(1), op: CmpOp::Eq }, &[0, 1]);
        round_trip(InstKind::Unary { op: UnOp::Neg, value: ValueId(0) }, &[0]);
        round_trip(InstKind::Zext { value: ValueId(0) }, &[0]);
        round_trip(InstKind::Load(ValueId(0)), &[0]);
        round_trip(InstKind::Store { ptr: ValueId(0), value: ValueId(1) }, &[0, 1]);
        round_trip(
            InstKind::Gep {
                pointee: TyId(0),
                base: ValueId(0),
                steps: vec![
                    GepIndex::Const(7),
                    GepIndex::Value(ValueId(1)),
                    GepIndex::Const(8),
                    GepIndex::Value(ValueId(2)),
                ],
            },
            &[0, 1, 2],
        );
        round_trip(
            InstKind::Call { callee: FuncId(0), args: vec![ValueId(0), ValueId(1)] },
            &[0, 1],
        );
        round_trip(InstKind::Alloca(TyId(0)), &[]);
        round_trip(InstKind::Nop, &[]);
        round_trip(
            InstKind::Memcpy { dst: ValueId(0), src: ValueId(1), len: MemLen::Const(4) },
            &[0, 1],
        );
        round_trip(
            InstKind::Memcpy {
                dst: ValueId(0),
                src: ValueId(1),
                len: MemLen::Value(ValueId(2)),
            },
            &[0, 1, 2],
        );
    }

    #[test]
    fn terminator_operand_slots_round_trip() {
        for mut term in [
            Terminator::Ret(Some(ValueId(0))),
            Terminator::CondBr {
                cond: ValueId(0),
                then_branch: BlockId(0),
                else_branch: BlockId(1),
            },
        ] {
            assert_eq!(term.operands(), vec![ValueId(0)]);
            term.set_operand(0, ValueId(9));
            assert_eq!(term.operands(), vec![ValueId(9)]);
        }
        assert!(Terminator::Ret(None).operands().is_empty());
        assert!(Terminator::Br(BlockId(0)).operands().is_empty());
        assert!(Terminator::Unreachable.operands().is_empty());
    }
}
