pub mod builtins;
pub mod lower;
pub mod printer;

use crate::sema::tables::{TyId};
use crate::frontend::Span;
use crate::sema::{TyArena, FnSig, StructId, TyKind};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct InstId(usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FuncId(usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConstId(usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlobalId(usize);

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
    Int(i64),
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
    Func(FuncId),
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

pub enum GepIndex {
    Const(i32),
    Value(ValueId),
}

pub enum BinOp {
    Add, Sub, Mul,
    SDiv, UDiv, SRem, URem,
    And, Or, Xor,
    Shl, LShr, Ashr,
}

pub enum UnOp {
    Neg, Not
}

pub enum CmpOp {
    Eq, Ne,
    Slt, Sle, Sgt, Sge,
    Ult, Ule, Ugt, Uge,
}

pub enum Callee {
    Direct(FuncId),
    Indirect(ValueId),
}

pub enum MemLen {
    Const(u32),
    Value(ValueId),
}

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
        val: ValueId,
    },
    Call {
        callee: Callee,
        args: Vec<ValueId>,
    },
    Alloca(TyId),
    Memcpy {
        dst: ValueId, 
        src: ValueId, 
        len: MemLen,
    }
}

pub struct Instruction {
    pub kind: InstKind,
    pub result: Option<ValueId>,
    pub span: Span,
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
    fn begin_block(&mut self, func_id: FuncId, span: Span) -> BlockId {
        self.blocks.push(BasicBlock { 
            insts: Vec::new(), 
            terminator: Terminator::Unreachable, 
            span
        });
        self.funcs[func_id.0].blocks.push(BlockId(self.blocks.len() - 1));
        BlockId(self.blocks.len() - 1)
    }
    fn finish_block(&mut self, block_id: BlockId, terminator: Terminator) {
        self.blocks[block_id.0].terminator = terminator;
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
    fn emit_void(&mut self, block_id: BlockId, inst: InstKind, span: Span) {
        self.insts.push(Instruction { 
            kind: inst, 
            result: None, 
            span,
        });
        self.blocks[block_id.0].insts.push(InstId(self.insts.len() - 1));
    }
    fn emit_value(&mut self, block_id: BlockId, inst: InstKind, result_ty: IrTy, span: Span) -> ValueId {
        debug_assert!(result_ty != IrTy::Void, "没有结果的指令走 emit_void");
        match &inst {
            InstKind::Alloca(t) => self.note_ty(*t),
            InstKind::Gep { pointee, .. } => self.note_ty(*pointee),
            _ => {}
        }
        let result = Some(self.push_value(ValueKind::Inst(InstId(self.insts.len())), result_ty));
        self.insts.push(Instruction { 
            kind: inst, 
            result, 
            span,
        });
        self.blocks[block_id.0].insts.push(InstId(self.insts.len() - 1));
        result.unwrap()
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

    fn const_int(&mut self, value: i64, ty: IrTy) -> ValueId {
        let cid = self.push_const(ConstKind::Int(value), ty);
        self.push_value(ValueKind::Const(cid), ty)
    }

    fn const_null(&mut self, ty: IrTy) -> ValueId {
        debug_assert!(matches!(ty, IrTy::Ptr(_)), "Null 只能挂指针");
        let cid = self.push_const(ConstKind::Null, ty);
        self.push_value(ValueKind::Const(cid), ty)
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