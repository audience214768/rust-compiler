use std::collections::{HashMap, VecDeque};

use crate::frontend::Span;
use crate::sema::tables::TyId;
use crate::sema::{Builtin, TyArena, TyKind};

use super::{BlockId, BinOp, ConstKind, FuncId, InstKind, IrTy, Linkage, MemLen, Module, Terminator, ValueId, ValueKind, is_aggregate, GepIndex, CmpOp};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum HelperKind {
    Clone,
    Eq,
    VecPush,
    VecRemove,
}

/// 运行时的固定符号：全局一份，首次用到时发进 `Module`。
/// 包装函数建 body，`printf`/`scanf` 只发声明。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
enum RuntimeSym {
    Alloc,
    GetI32,
    PrintI32,
    PrintlnI32,
    Printf,
    Scanf,
}

/// 运行时用到的私有全局（目前只有 `printf`/`scanf` 的格式串）。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
enum RuntimeGlobal {
    FmtInt,
    FmtIntNl,
}

impl RuntimeGlobal {
    fn name(self) -> &'static str {
        match self {
            RuntimeGlobal::FmtInt => "@.fmt_int",
            RuntimeGlobal::FmtIntNl => "@.fmt_int_nl",
        }
    }

    fn bytes(self) -> &'static [u8] {
        match self {
            RuntimeGlobal::FmtInt => b"%d\0",
            RuntimeGlobal::FmtIntNl => b"%d\n\0",
        }
    }
}

struct Job {
    kind: HelperKind,
    ty: TyId,
    func: FuncId,
    span: Span,
}

#[derive(Default)]
pub struct Helpers {
    helpers: HashMap<(HelperKind, TyId), FuncId>,
    pending: VecDeque<Job>,
    runtime: HashMap<RuntimeSym, FuncId>,
    globals: HashMap<RuntimeGlobal, ValueId>,
}

impl Helpers {
    /// 同一 `(kind, ty)` 只登记一次；壳先入 map，body 后生成，递归类型因此终止。
    pub fn ensure(&mut self, module: &mut Module, kind: HelperKind, ty: TyId, span: Span) -> FuncId {
        if let Some(&func) = self.helpers.get(&(kind, ty)) {
            return func;
        }
        let (ret, sret, params) = helper_abi(module, kind, ty);
        let name = helper_name(module, kind, ty);
        let func = module.begin_raw_fn(name, ret, sret, &params, Linkage::Internal, span);
        self.helpers.insert((kind, ty), func);
        self.pending.push_back(Job { kind, ty, func, span });
        func
    }

    fn runtime_fn(&mut self, module: &mut Module, sym: RuntimeSym, span: Span) -> FuncId {
        if let Some(&func) = self.runtime.get(&sym) {
            return func;
        }
        let func = match sym {
            RuntimeSym::Alloc => build_alloc(module, span),
            RuntimeSym::GetI32 => {
                let scanf = self.runtime_fn(module, RuntimeSym::Scanf, span);
                let fmt = self.global(module, RuntimeGlobal::FmtInt);
                build_get_i32(module, span, scanf, fmt)
            }
            RuntimeSym::PrintI32 => {
                let printf = self.runtime_fn(module, RuntimeSym::Printf, span);
                let fmt = self.global(module, RuntimeGlobal::FmtInt);
                build_print(module, span, printf, fmt, "@print_i32")
            }
            RuntimeSym::PrintlnI32 => {
                let printf = self.runtime_fn(module, RuntimeSym::Printf, span);
                let fmt = self.global(module, RuntimeGlobal::FmtIntNl);
                build_print(module, span, printf, fmt, "@println_i32")
            }
            RuntimeSym::Printf => {
                let unit = module.tys.intern(TyKind::Unit);
                module.declare("@printf".to_string(), IrTy::I32, &[IrTy::Ptr(unit)], true, span)
            }
            RuntimeSym::Scanf => {
                let unit = module.tys.intern(TyKind::Unit);
                module.declare("@scanf".to_string(), IrTy::I32, &[IrTy::Ptr(unit)], true, span)
            }
        };
        self.runtime.insert(sym, func);
        func
    }

    fn global(&mut self, module: &mut Module, sym: RuntimeGlobal) -> ValueId {
        if let Some(&value) = self.globals.get(&sym) {
            return value;
        }
        let value = module.global_str(sym.name().to_string(), sym.bytes().to_vec());
        self.globals.insert(sym, value);
        value
    }

    pub fn drain(&mut self, module: &mut Module) {
        while let Some(job) = self.pending.pop_front() {
            self.build_body(module, job);
        }
    }

    fn build_body(&mut self, module: &mut Module, job: Job) {
        match job.kind {
            HelperKind::Clone => build_clone(self, module, job),
            HelperKind::Eq => build_eq(self, module, job),
            HelperKind::VecPush => build_push(self, module, job),
            HelperKind::VecRemove => build_remove(self, module, job),
        }
    }

    pub fn call(
        &mut self,
        module: &mut Module,
        caller: FuncId,
        block: BlockId,
        builtin: Builtin,
        args: &[ValueId],
        dst: Option<ValueId>,
        span: Span,
    ) -> (BlockId, Option<ValueId>) {
        let value = match builtin {
            Builtin::GetI32 => {
                let func = self.runtime_fn(module, RuntimeSym::GetI32, span);
                Some(module.emit_value(
                    block,
                    InstKind::Call { callee: func, args: Vec::new() },
                    IrTy::I32,
                    span,
                ))
            }
            Builtin::PrintI32 | Builtin::PrintlnI32 => {
                let sym = if matches!(builtin, Builtin::PrintlnI32) {
                    RuntimeSym::PrintlnI32
                } else {
                    RuntimeSym::PrintI32
                };
                let func = self.runtime_fn(module, sym, span);
                module.emit_void(
                    block,
                    InstKind::Call { callee: func, args: vec![args[0]] },
                    span,
                );
                None
            }
            Builtin::ContainerNew(ty_id) => {
                match module.tys.kind_of(ty_id) {
                    TyKind::Vec(inner) => {
                        let data = module.emit_value(
                            block, 
                            InstKind::Gep { 
                                pointee: ty_id, 
                                base: dst.expect("聚合类型必然有目标地址"), 
                                steps: vec![GepIndex::Const(0), GepIndex::Const(0)]
                            }, 
                            IrTy::Ptr(inner), 
                            span
                        );
                        let usize_ty = module.tys.intern(TyKind::Usize);
                        let len = module.emit_value(
                            block,
                            InstKind::Gep {
                                pointee: ty_id,
                                base: dst.expect("聚合类型必然有目标地址"),
                                steps: vec![GepIndex::Const(0), GepIndex::Const(1)]
                            },
                            IrTy::Ptr(usize_ty),
                            span
                        );
                        let cap = module.emit_value(
                            block,
                            InstKind::Gep {
                                pointee: ty_id,
                                base: dst.expect("聚合类型必然有目标地址"),
                                steps: vec![GepIndex::Const(0), GepIndex::Const(2)]
                            },
                            IrTy::Ptr(usize_ty),
                            span
                        );
                        let null_const = module.push_const(ConstKind::Null, IrTy::Ptr(inner));
                        let null = module.push_value(ValueKind::Const(null_const), IrTy::Ptr(inner));
                        let zero_const = module.push_const(ConstKind::Zero, IrTy::I32);
                        let zero = module.push_value(ValueKind::Const(zero_const), IrTy::I32);
                        module.emit_void(block, InstKind::Store { ptr: data, value: null }, span);
                        module.emit_void(block, InstKind::Store { ptr: len, value: zero }, span);
                        module.emit_void(block, InstKind::Store { ptr: cap, value: zero }, span);
                        None
                    }
                    TyKind::Boxed(inner) => {
                        let size = module.tys.size_of(inner);
                        let align = module.tys.align_of(inner);
                        let alloc = self.runtime_fn(module, RuntimeSym::Alloc, span);
                        let size_const = module.push_const(ConstKind::Int(size as i32), IrTy::I32);
                        let size_value = module.push_value(ValueKind::Const(size_const), IrTy::I32);
                        let align_const = module.push_const(ConstKind::Int(align as i32), IrTy::I32);
                        let align_value = module.push_value(ValueKind::Const(align_const), IrTy::I32);
                        let ptr = module.emit_value(
                            block,
                            InstKind::Call {
                                callee: alloc,
                                args: vec![size_value, align_value],
                            },
                            IrTy::Ptr(inner),
                            span,
                        );
                        if size > 0 {
                            if is_aggregate(&module.tys, inner) {
                                module.emit_void(
                                    block,
                                    InstKind::Memcpy {
                                        dst: ptr,
                                        src: args[0],
                                        len: MemLen::Const(size),
                                    },
                                    span,
                                );
                            } else {
                                module.emit_void(
                                    block,
                                    InstKind::Store { ptr, value: args[0] },
                                    span,
                                );
                            }
                        }
                        Some(ptr)
                    },
                    _ => { unreachable!("not container") }
                }
            },
            Builtin::Clone(ty_id) => {
                if module.tys.size_of(ty_id) == 0 {
                    return (block, None);
                }
                match module.tys.kind_of(ty_id) {
                    TyKind::Boxed(inner) => {
                        let func = self.ensure(module, HelperKind::Clone, ty_id, span);
                        Some(module.emit_value(
                            block,
                            InstKind::Call { callee: func, args: vec![args[0]] },
                            IrTy::Ptr(inner),
                            span,
                        ))
                    }
                    TyKind::Vec(_) | TyKind::Array { .. } | TyKind::Struct(_) => {
                        let dst = dst.expect("聚合返回必须有落点");
                        let func = self.ensure(module, HelperKind::Clone, ty_id, span);
                        module.emit_void(
                            block,
                            InstKind::Call { callee: func, args: vec![dst, args[0]] },
                            span,
                        );
                        Some(dst)
                    }
                    _ => {
                        let value = module.emit_value(
                            block,
                            InstKind::Load(args[0]),
                            IrTy::of(&module.tys, ty_id),
                            span,
                        );
                        Some(value)
                    }
                }
            }
            Builtin::ArrayLen(ty) => {
                let TyKind::Array { len, .. } = module.tys.kind_of(ty) else {
                    unreachable!("ArrayLen 的载荷应当是数组");
                };
                let const_id = module.push_const(ConstKind::Int(len as i32), IrTy::I32);
                Some(module.push_value(ValueKind::Const(const_id), IrTy::I32))
            }
            Builtin::VecLen(ty_id) => {
                let usize_ty = module.tys.intern(TyKind::Usize);
                let len_addr = module.emit_value(
                    block, 
                    InstKind::Gep { 
                        pointee: ty_id, 
                        base: args[0], 
                        steps: vec![GepIndex::Const(0), GepIndex::Const(1)]
                    }, 
                    IrTy::Ptr(usize_ty), 
                    span
                );
                let len = module.emit_value(
                    block, 
                    InstKind::Load(len_addr),
                    IrTy::I32, 
                    span
                );
                Some(len)
            }
            Builtin::VecIsEmpty(ty_id) => {
                let usize_ty = module.tys.intern(TyKind::Usize);
                let len_addr = module.emit_value(
                    block, 
                    InstKind::Gep { 
                        pointee: ty_id, 
                        base: args[0], 
                        steps: vec![GepIndex::Const(0), GepIndex::Const(1)]
                    }, 
                    IrTy::Ptr(usize_ty), 
                    span
                );
                let len = module.emit_value(
                    block, 
                    InstKind::Load(len_addr),
                    IrTy::I32, 
                    span
                );
                let zero_const = module.push_const(ConstKind::Zero, IrTy::I32);
                let zero = module.push_value(ValueKind::Const(zero_const), IrTy::I32);
                let cmp = module.emit_value(
                    block, 
                    InstKind::Cmp { 
                        lhs: len, 
                        rhs: zero, 
                        op: super::CmpOp::Eq
                    }, 
                    IrTy::I1, 
                    span
                );
                Some(cmp)
            }
            Builtin::VecPush(ty_id) => {
                if module.tys.size_of(vec_elem(&module.tys, ty_id)) == 0 {
                    // 零大小元素的堆操作属于 UB。
                    return (block, None);
                }
                let func = self.ensure(module, HelperKind::VecPush, ty_id, span);
                let push = VecPush::new(module, block, ty_id, args[0], span);
                let full = push.is_full(module, block, span);
                let append = module.begin_block(caller, span);
                let grow = module.begin_block(caller, span);
                let next = module.begin_block(caller, span);
                module.finish_block(block, Terminator::CondBr { cond: full, then_branch: grow, else_branch: append });
                push.append(module, append, args[1], span);
                module.finish_block(append, Terminator::Br(next));
                module.emit_void(grow, InstKind::Call { callee: func, args: args.to_vec() }, span);
                module.finish_block(grow, Terminator::Br(next));
                return (next, None);
            }
            Builtin::VecRemove(ty_id) => {
                let elem = vec_elem(&module.tys, ty_id);
                let func = self.ensure(module, HelperKind::VecRemove, ty_id, span);
                if is_aggregate(&module.tys, elem) {
                    let dst = dst.expect("聚合返回必须有落点");
                    let mut all = Vec::with_capacity(args.len() + 1);
                    all.push(dst);
                    all.extend_from_slice(args);
                    module.emit_void(
                        block,
                        InstKind::Call { callee: func, args: all },
                        span,
                    );
                    Some(dst)
                } else if module.tys.size_of(elem) == 0 {
                    module.emit_void(
                        block,
                        InstKind::Call { callee: func, args: args.to_vec() },
                        span,
                    );
                    None
                } else {
                    let ret = IrTy::of(&module.tys, elem);
                    Some(module.emit_value(
                        block,
                        InstKind::Call { callee: func, args: args.to_vec() },
                        ret,
                        span,
                    ))
                }
            }
        };
        (block, value)
    }
}

/// `@get_i32`：`scanf("%d", &slot)` 后读回。
fn build_get_i32(module: &mut Module, span: Span, scanf: FuncId, fmt: ValueId) -> FuncId {
    let func = module.begin_raw_fn(
        "@get_i32".to_string(),
        IrTy::I32,
        None,
        &[],
        Linkage::External,
        span,
    );
    let mut builder = FnBuilder::new(module, func);
    let i32_ty = module.tys.intern(TyKind::I32);
    let slot = builder.alloca(module, i32_ty, span);
    builder.emit_value(
        module,
        InstKind::Call { callee: scanf, args: vec![fmt, slot] },
        IrTy::I32,
        span,
    );
    let value = builder.emit_value(module, InstKind::Load(slot), IrTy::I32, span);
    builder.seal(module, Terminator::Ret(Some(value)));
    func
}

/// `@print_i32` / `@println_i32`：`printf` 的包装。
fn build_print(
    module: &mut Module,
    span: Span,
    printf: FuncId,
    fmt: ValueId,
    name: &str,
) -> FuncId {
    let func = module.begin_raw_fn(
        name.to_string(),
        IrTy::Void,
        None,
        &[IrTy::I32],
        Linkage::External,
        span,
    );
    let mut builder = FnBuilder::new(module, func);
    let value = builder.param(module, 0);
    builder.emit_value(
        module,
        InstKind::Call { callee: printf, args: vec![fmt, value] },
        IrTy::I32,
        span,
    );
    builder.seal(module, Terminator::Ret(None));
    func
}

fn i32_const(module: &mut Module, value: i32) -> ValueId {
    let cid = module.push_const(ConstKind::Int(value as i32), IrTy::I32);
    module.push_value(ValueKind::Const(cid), IrTy::I32)
}

/// `push` 在容量检查前取得的头部地址和字段值，供直接追加或扩容使用。
struct VecPush {
    elem: TyId,
    data_addr: ValueId,
    len_addr: ValueId,
    cap_addr: ValueId,
    len: ValueId,
    cap: ValueId,
}

impl VecPush {
    fn new(module: &mut Module, block: BlockId, vec_ty: TyId, vec: ValueId, span: Span) -> Self {
        let elem = vec_elem(&module.tys, vec_ty);
        let usize_ty = module.tys.intern(TyKind::Usize);
        let mut field_addr = |field, ty| module.emit_value(
            block,
            InstKind::Gep { pointee: vec_ty, base: vec, steps: vec![GepIndex::Const(0), GepIndex::Const(field)] },
            IrTy::Ptr(ty),
            span,
        );
        let data_addr = field_addr(0, elem);
        let len_addr = field_addr(1, usize_ty);
        let cap_addr = field_addr(2, usize_ty);
        let len = module.emit_value(block, InstKind::Load(len_addr), IrTy::I32, span);
        let cap = module.emit_value(block, InstKind::Load(cap_addr), IrTy::I32, span);
        Self { elem, data_addr, len_addr, cap_addr, len, cap }
    }

    fn is_full(&self, module: &mut Module, block: BlockId, span: Span) -> ValueId {
        module.emit_value(block, InstKind::Cmp { lhs: self.len, rhs: self.cap, op: CmpOp::Eq }, IrTy::I1, span)
    }

    fn append(&self, module: &mut Module, block: BlockId, value: ValueId, span: Span) {
        let elem = self.elem;
        let data = module.emit_value(block, InstKind::Load(self.data_addr), IrTy::Ptr(elem), span);
        let slot = module.emit_value(
            block,
            InstKind::Gep { pointee: elem, base: data, steps: vec![GepIndex::Value(self.len)] },
            IrTy::Ptr(elem),
            span,
        );
        let store = if is_aggregate(&module.tys, elem) {
            InstKind::Memcpy { dst: slot, src: value, len: MemLen::Const(module.tys.size_of(elem)) }
        } else {
            InstKind::Store { ptr: slot, value }
        };
        module.emit_void(block, store, span);
        let one = i32_const(module, 1);
        let new_len = module.emit_value(
            block,
            InstKind::Binary { lhs: self.len, rhs: one, op: BinOp::Add },
            IrTy::I32,
            span,
        );
        module.emit_void(block, InstKind::Store { ptr: self.len_addr, value: new_len }, span);
    }
}

/// `push`：`len == cap` 时扩容到 `cap * 2`（空表从 1 开始），再把元素放到 `data[len]`。
fn build_push(helpers: &mut Helpers, module: &mut Module, job: Job) {
    let mut builder = FnBuilder::new(module, job.func);
    let vec = builder.param(module, 0);
    let value = builder.param(module, 1);
    let push = VecPush::new(module, builder.cur, job.ty, vec, job.span);
    let VecPush { elem, data_addr, cap_addr, len, cap, .. } = push;
    let elem_size = module.tys.size_of(elem);
    let elem_align = module.tys.align_of(elem);
    let zero = i32_const(module, 0);
    let two = i32_const(module, 2);
    let size = i32_const(module, elem_size as i32);
    let align = i32_const(module, elem_align as i32);

    let full = push.is_full(module, builder.cur, job.span);
    let grow = builder.new_block(module, job.span);
    let append = builder.new_block(module, job.span);
    builder.seal(
        module,
        Terminator::CondBr { cond: full, then_branch: grow, else_branch: append },
    );

    builder.goto(grow);
    let doubled = builder.emit_value(
        module,
        InstKind::Binary { lhs: cap, rhs: two, op: BinOp::Mul },
        IrTy::I32,
        job.span,
    );
    let cap_empty = builder.emit_value(
        module,
        InstKind::Cmp { lhs: cap, rhs: zero, op: CmpOp::Eq },
        IrTy::I1,
        job.span,
    );
    let bump = builder.emit_value(module, InstKind::Zext { value: cap_empty }, IrTy::I32, job.span);
    let new_cap = builder.emit_value(
        module,
        InstKind::Binary { lhs: doubled, rhs: bump, op: BinOp::Add },
        IrTy::I32,
        job.span,
    );
    let bytes = builder.emit_value(
        module,
        InstKind::Binary { lhs: new_cap, rhs: size, op: BinOp::Mul },
        IrTy::I32,
        job.span,
    );
    let old_data = builder.emit_value(module, InstKind::Load(data_addr), IrTy::Ptr(elem), job.span);
    let alloc = helpers.runtime_fn(module, RuntimeSym::Alloc, job.span);
    let new_data = builder.emit_value(
        module,
        InstKind::Call { callee: alloc, args: vec![bytes, align] },
        IrTy::Ptr(elem),
        job.span,
    );
    let empty = builder.emit_value(
        module,
        InstKind::Cmp { lhs: len, rhs: zero, op: CmpOp::Eq },
        IrTy::I1,
        job.span,
    );
    let copy = builder.new_block(module, job.span);
    let header = builder.new_block(module, job.span);
    builder.seal(
        module,
        Terminator::CondBr { cond: empty, then_branch: header, else_branch: copy },
    );

    builder.goto(copy);
    let copy_bytes = builder.emit_value(
        module,
        InstKind::Binary { lhs: len, rhs: size, op: BinOp::Mul },
        IrTy::I32,
        job.span,
    );
    builder.emit_void(
        module,
        InstKind::Memcpy { dst: new_data, src: old_data, len: MemLen::Value(copy_bytes) },
        job.span,
    );
    builder.seal(module, Terminator::Br(header));

    builder.goto(header);
    builder.emit_void(module, InstKind::Store { ptr: data_addr, value: new_data }, job.span);
    builder.emit_void(module, InstKind::Store { ptr: cap_addr, value: new_cap }, job.span);
    builder.seal(module, Terminator::Br(append));

    builder.goto(append);
    push.append(module, append, value, job.span);
    builder.seal(module, Terminator::Ret(None));
}

/// `remove`：先取出 `data[idx]`，再把 `idx+1 .. len` 逐格左移，最后 `len -= 1`。
fn build_remove(_helpers: &mut Helpers, module: &mut Module, job: Job) {
    let vec_ty = job.ty;
    let elem = vec_elem(&module.tys, vec_ty);
    let elem_size = module.tys.size_of(elem);
    let aggregate = is_aggregate(&module.tys, elem);
    let usize_ty = module.tys.intern(TyKind::Usize);
    let mut builder = FnBuilder::new(module, job.func);
    let (sret, vec, idx) = if aggregate {
        (
            Some(builder.param(module, 0)),
            builder.param(module, 1),
            builder.param(module, 2),
        )
    } else {
        (None, builder.param(module, 0), builder.param(module, 1))
    };

    let data_addr = builder.emit_value(
        module,
        InstKind::Gep {
            pointee: vec_ty,
            base: vec,
            steps: vec![GepIndex::Const(0), GepIndex::Const(0)],
        },
        IrTy::Ptr(elem),
        job.span,
    );
    let len_addr = builder.emit_value(
        module,
        InstKind::Gep {
            pointee: vec_ty,
            base: vec,
            steps: vec![GepIndex::Const(0), GepIndex::Const(1)],
        },
        IrTy::Ptr(usize_ty),
        job.span,
    );
    
    let len = builder.emit_value(module, InstKind::Load(len_addr), IrTy::I32, job.span);
    let data = builder.emit_value(module, InstKind::Load(data_addr), IrTy::Ptr(elem), job.span);
    let slot = builder.emit_value(
        module,
        InstKind::Gep { pointee: elem, base: data, steps: vec![GepIndex::Value(idx)] },
        IrTy::Ptr(elem),
        job.span,
    );
    let removed = if elem_size == 0 {
        None
    } else if aggregate {
        builder.emit_void(
            module,
            InstKind::Memcpy {
                dst: sret.expect("聚合元素有 sret"),
                src: slot,
                len: MemLen::Const(elem_size),
            },
            job.span,
        );
        None
    } else {
        Some(builder.emit_value(
            module,
            InstKind::Load(slot),
            IrTy::of(&module.tys, elem),
            job.span,
        ))
    };

    let j_slot = builder.alloca(module, usize_ty, job.span);
    let one = i32_const(module, 1);
    let start = builder.emit_value(
        module,
        InstKind::Binary { lhs: idx, rhs: one, op: BinOp::Add },
        IrTy::I32,
        job.span,
    );
    builder.emit_void(module, InstKind::Store { ptr: j_slot, value: start }, job.span);

    let head = builder.new_block(module, job.span);
    let done = builder.new_block(module, job.span);
    builder.seal(module, Terminator::Br(head));

    builder.goto(head);
    let j = builder.emit_value(module, InstKind::Load(j_slot), IrTy::I32, job.span);
    let more = builder.emit_value(
        module,
        InstKind::Cmp { lhs: j, rhs: len, op: CmpOp::Ult },
        IrTy::I1,
        job.span,
    );
    let body = builder.new_block(module, job.span);
    builder.seal(
        module,
        Terminator::CondBr { cond: more, then_branch: body, else_branch: done },
    );

    builder.goto(body);
    let src = builder.emit_value(
        module,
        InstKind::Gep { pointee: elem, base: data, steps: vec![GepIndex::Value(j)] },
        IrTy::Ptr(elem),
        job.span,
    );
    let prev = builder.emit_value(
        module,
        InstKind::Binary { lhs: j, rhs: one, op: BinOp::Sub },
        IrTy::I32,
        job.span,
    );
    let dst = builder.emit_value(
        module,
        InstKind::Gep { pointee: elem, base: data, steps: vec![GepIndex::Value(prev)] },
        IrTy::Ptr(elem),
        job.span,
    );
    if elem_size > 0 {
        if aggregate {
            builder.emit_void(
                module,
                InstKind::Memcpy { dst, src, len: MemLen::Const(elem_size) },
                job.span,
            );
        } else {
            let value = builder.emit_value(
                module,
                InstKind::Load(src),
                IrTy::of(&module.tys, elem),
                job.span,
            );
            builder.emit_void(module, InstKind::Store { ptr: dst, value }, job.span);
        }
    }
    let next = builder.emit_value(
        module,
        InstKind::Binary { lhs: j, rhs: one, op: BinOp::Add },
        IrTy::I32,
        job.span,
    );
    builder.emit_void(module, InstKind::Store { ptr: j_slot, value: next }, job.span);
    builder.seal(module, Terminator::Br(head));

    builder.goto(done);
    let new_len = builder.emit_value(
        module,
        InstKind::Binary { lhs: len, rhs: one, op: BinOp::Sub },
        IrTy::I32,
        job.span,
    );
    builder.emit_void(module, InstKind::Store { ptr: len_addr, value: new_len }, job.span);
    builder.seal(module, Terminator::Ret(removed));
}

/// 只有 `Box` / `Vec` 以及含有它们的聚合需要深拷贝；标量与引用按位复制即可。
fn needs_deep_clone(tys: &TyArena, ty: TyId) -> bool {
    match tys.kind_of(ty) {
        TyKind::Boxed(_) | TyKind::Vec(_) => true,
        TyKind::Array { elem, .. } => needs_deep_clone(tys, elem),
        TyKind::Struct(id) => tys
            .struct_def(id)
            .fields
            .iter()
            .any(|(_, field)| needs_deep_clone(tys, *field)),
        _ => false,
    }
}

/// 把 `src` 指向的值克隆进 `dst` 指向的槽；`src` / `dst` 都是地址。
fn emit_clone_at(
    helpers: &mut Helpers,
    module: &mut Module,
    builder: &mut FnBuilder,
    dst: ValueId,
    src: ValueId,
    ty: TyId,
    span: Span,
) {
    let size = module.tys.size_of(ty);
    if size == 0 {
        return;
    }
    if !needs_deep_clone(&module.tys, ty) {
        builder.emit_void(
            module,
            InstKind::Memcpy { dst, src, len: MemLen::Const(size) },
            span,
        );
        return;
    }
    match module.tys.kind_of(ty) {
        TyKind::Boxed(inner) => {
            let func = helpers.ensure(module, HelperKind::Clone, ty, span);
            let ptr = builder.emit_value(
                module,
                InstKind::Call { callee: func, args: vec![src] },
                IrTy::Ptr(inner),
                span,
            );
            builder.emit_void(module, InstKind::Store { ptr: dst, value: ptr }, span);
        }
        _ => {
            let func = helpers.ensure(module, HelperKind::Clone, ty, span);
            builder.emit_void(
                module,
                InstKind::Call { callee: func, args: vec![dst, src] },
                span,
            );
        }
    }
}

/// `clone`：`Box` 重新分配并克隆内层；其余聚合逐字段 / 逐元素；标量恒等。
///
/// 顶层类型在 body 里**内联**处理，只有字段 / 元素才走 `ensure`，递归类型因此终止。
fn build_clone(helpers: &mut Helpers, module: &mut Module, job: Job) {
    let ty = job.ty;
    let span = job.span;
    let mut builder = FnBuilder::new(module, job.func);

    if let TyKind::Boxed(inner) = module.tys.kind_of(ty) {
        let src = builder.param(module, 0);
        let old = builder.emit_value(module, InstKind::Load(src), IrTy::Ptr(inner), span);
        let size = i32_const(module, module.tys.size_of(inner) as i32);
        let align = i32_const(module, module.tys.align_of(inner) as i32);
        let alloc = helpers.runtime_fn(module, RuntimeSym::Alloc, span);
        let new_ptr = builder.emit_value(
            module,
            InstKind::Call { callee: alloc, args: vec![size, align] },
            IrTy::Ptr(inner),
            span,
        );
        emit_clone_at(helpers, module, &mut builder, new_ptr, old, inner, span);
        builder.seal(module, Terminator::Ret(Some(new_ptr)));
        return;
    }

    let dst = builder.param(module, 0);
    let src = builder.param(module, 1);
    let size = module.tys.size_of(ty);
    if size == 0 {
        builder.seal(module, Terminator::Ret(None));
        return;
    }
    if !needs_deep_clone(&module.tys, ty) {
        builder.emit_void(
            module,
            InstKind::Memcpy { dst, src, len: MemLen::Const(size) },
            span,
        );
        builder.seal(module, Terminator::Ret(None));
        return;
    }

    match module.tys.kind_of(ty) {
        TyKind::Struct(id) => {
            let fields: Vec<TyId> = module
                .tys
                .struct_def(id)
                .fields
                .iter()
                .map(|(_, field)| *field)
                .collect();
            for (k, field_ty) in fields.into_iter().enumerate() {
                let field_dst = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: dst,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(field_ty),
                    span,
                );
                let field_src = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: src,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(field_ty),
                    span,
                );
                emit_clone_at(helpers, module, &mut builder, field_dst, field_src, field_ty, span);
            }
            builder.seal(module, Terminator::Ret(None));
        }
        TyKind::Array { elem, len } => {
            for k in 0..len {
                let elem_dst = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: dst,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(elem),
                    span,
                );
                let elem_src = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: src,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(elem),
                    span,
                );
                emit_clone_at(helpers, module, &mut builder, elem_dst, elem_src, elem, span);
            }
            builder.seal(module, Terminator::Ret(None));
        }
        TyKind::Vec(inner) => {
            let usize_ty = module.tys.intern(TyKind::Usize);
            let elem_size = i32_const(module, module.tys.size_of(inner) as i32);
            let elem_align = i32_const(module, module.tys.align_of(inner) as i32);
            let zero = i32_const(module, 0);
            let one = i32_const(module, 1);
            let field = |builder: &mut FnBuilder, module: &mut Module, base, k, out: IrTy| {
                builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k)],
                    },
                    out,
                    span,
                )
            };
            let src_data_addr = field(&mut builder, module, src, 0, IrTy::Ptr(inner));
            let src_len_addr = field(&mut builder, module, src, 1, IrTy::Ptr(usize_ty));
            let dst_data_addr = field(&mut builder, module, dst, 0, IrTy::Ptr(inner));
            let dst_len_addr = field(&mut builder, module, dst, 1, IrTy::Ptr(usize_ty));
            let dst_cap_addr = field(&mut builder, module, dst, 2, IrTy::Ptr(usize_ty));
            let len = builder.emit_value(module, InstKind::Load(src_len_addr), IrTy::I32, span);
            let old_data = builder.emit_value(module, InstKind::Load(src_data_addr), IrTy::Ptr(inner), span);
            let i_slot = builder.alloca(module, usize_ty, span);
            let empty = builder.emit_value(
                module,
                InstKind::Cmp { lhs: len, rhs: zero, op: CmpOp::Eq },
                IrTy::I1,
                span,
            );
            let empty_block = builder.new_block(module, span);
            let nonempty = builder.new_block(module, span);
            let done = builder.new_block(module, span);
            builder.seal(
                module,
                Terminator::CondBr {
                    cond: empty,
                    then_branch: empty_block,
                    else_branch: nonempty,
                },
            );

            builder.goto(empty_block);
            let null_const = module.push_const(ConstKind::Null, IrTy::Ptr(inner));
            let null = module.push_value(ValueKind::Const(null_const), IrTy::Ptr(inner));
            builder.emit_void(module, InstKind::Store { ptr: dst_data_addr, value: null }, span);
            builder.emit_void(module, InstKind::Store { ptr: dst_len_addr, value: zero }, span);
            builder.emit_void(module, InstKind::Store { ptr: dst_cap_addr, value: zero }, span);
            builder.seal(module, Terminator::Br(done));

            builder.goto(nonempty);
            let bytes = builder.emit_value(
                module,
                InstKind::Binary { lhs: len, rhs: elem_size, op: BinOp::Mul },
                IrTy::I32,
                span,
            );
            let alloc = helpers.runtime_fn(module, RuntimeSym::Alloc, span);
            let new_data = builder.emit_value(
                module,
                InstKind::Call {
                    callee: alloc,
                    args: vec![bytes, elem_align],
                },
                IrTy::Ptr(inner),
                span,
            );
            builder.emit_void(module, InstKind::Store { ptr: dst_data_addr, value: new_data }, span);
            builder.emit_void(module, InstKind::Store { ptr: dst_len_addr, value: len }, span);
            builder.emit_void(module, InstKind::Store { ptr: dst_cap_addr, value: len }, span);
            if !needs_deep_clone(&module.tys, inner) {
                builder.emit_void(
                    module,
                    InstKind::Memcpy {
                        dst: new_data,
                        src: old_data,
                        len: MemLen::Value(bytes),
                    },
                    span,
                );
                builder.seal(module, Terminator::Br(done));
            } else {
                builder.emit_void(module, InstKind::Store { ptr: i_slot, value: zero }, span);
                let head = builder.new_block(module, span);
                let tail = builder.new_block(module, span);
                builder.seal(module, Terminator::Br(head));
                builder.goto(head);
                let i = builder.emit_value(module, InstKind::Load(i_slot), IrTy::I32, span);
                let more = builder.emit_value(
                    module,
                    InstKind::Cmp { lhs: i, rhs: len, op: CmpOp::Ult },
                    IrTy::I1,
                    span,
                );
                let body = builder.new_block(module, span);
                builder.seal(
                    module,
                    Terminator::CondBr { cond: more, then_branch: body, else_branch: tail },
                );
                builder.goto(body);
                let elem_dst = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: inner,
                        base: new_data,
                        steps: vec![GepIndex::Value(i)],
                    },
                    IrTy::Ptr(inner),
                    span,
                );
                let elem_src = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: inner,
                        base: old_data,
                        steps: vec![GepIndex::Value(i)],
                    },
                    IrTy::Ptr(inner),
                    span,
                );
                emit_clone_at(helpers, module, &mut builder, elem_dst, elem_src, inner, span);
                let next = builder.emit_value(
                    module,
                    InstKind::Binary { lhs: i, rhs: one, op: BinOp::Add },
                    IrTy::I32,
                    span,
                );
                builder.emit_void(module, InstKind::Store { ptr: i_slot, value: next }, span);
                builder.seal(module, Terminator::Br(head));
                builder.goto(tail);
                builder.seal(module, Terminator::Br(done));
            }

            builder.goto(done);
            builder.seal(module, Terminator::Ret(None));
        }
        _ => unreachable!("需要深克隆的顶层类型只有 struct / array / Vec"),
    }
}

fn bool_const(module: &mut Module, value: bool) -> ValueId {
    let cid = module.push_const(ConstKind::Int(value as i32), IrTy::I1);
    module.push_value(ValueKind::Const(cid), IrTy::I1)
}

/// 比较 `a` / `c` 指向的两个值（两者都是地址）。标量一条 `Cmp`；
/// 引用与 `Box` 比被指目标；聚合调 `eq` helper。
fn emit_eq_at(
    helpers: &mut Helpers,
    module: &mut Module,
    builder: &mut FnBuilder,
    lhs: ValueId,
    rhs: ValueId,
    ty: TyId,
    span: Span,
) -> ValueId {
    if module.tys.size_of(ty) == 0 {
        return bool_const(module, true);
    }
    match module.tys.kind_of(ty) {
        TyKind::Ref { inner, .. } | TyKind::Boxed(inner) => {
            let left = builder.emit_value(module, InstKind::Load(lhs), IrTy::Ptr(inner), span);
            let right = builder.emit_value(module, InstKind::Load(rhs), IrTy::Ptr(inner), span);
            emit_eq_at(helpers, module, builder, left, right, inner, span)
        }
        _ if is_aggregate(&module.tys, ty) => {
            let func = helpers.ensure(module, HelperKind::Eq, ty, span);
            builder.emit_value(
                module,
                InstKind::Call { callee: func, args: vec![lhs, rhs] },
                IrTy::I1,
                span,
            )
        }
        _ => {
            let value_ty = IrTy::of(&module.tys, ty);
            let left = builder.emit_value(module, InstKind::Load(lhs), value_ty, span);
            let right = builder.emit_value(module, InstKind::Load(rhs), value_ty, span);
            builder.emit_value(
                module,
                InstKind::Cmp { lhs: left, rhs: right, op: CmpOp::Eq },
                IrTy::I1,
                span,
            )
        }
    }
}

/// `eq`：struct / 数组逐字段短路，`Vec` 先比长度再循环；顶层类型内联，子类型走 `ensure`。
fn build_eq(helpers: &mut Helpers, module: &mut Module, job: Job) {
    let ty = job.ty;
    let span = job.span;
    let mut builder = FnBuilder::new(module, job.func);
    let lhs = builder.param(module, 0);
    let rhs = builder.param(module, 1);
    if module.tys.size_of(ty) == 0 {
        let yes = bool_const(module, true);
        builder.seal(module, Terminator::Ret(Some(yes)));
        return;
    }

    match module.tys.kind_of(ty) {
        TyKind::Struct(id) => {
            let fields: Vec<TyId> = module
                .tys
                .struct_def(id)
                .fields
                .iter()
                .map(|(_, field)| *field)
                .collect();
            let no = builder.new_block(module, span);
            for (k, field_ty) in fields.iter().enumerate() {
                let field_lhs = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: lhs,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(*field_ty),
                    span,
                );
                let field_rhs = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: rhs,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(*field_ty),
                    span,
                );
                let same = emit_eq_at(helpers, module, &mut builder, field_lhs, field_rhs, *field_ty, span);
                let next = builder.new_block(module, span);
                builder.seal(
                    module,
                    Terminator::CondBr { cond: same, then_branch: next, else_branch: no },
                );
                builder.goto(next);
            }
            let yes = bool_const(module, true);
            builder.seal(module, Terminator::Ret(Some(yes)));
            builder.goto(no);
            let no_value = bool_const(module, false);
            builder.seal(module, Terminator::Ret(Some(no_value)));
        }
        TyKind::Array { elem, len } => {
            let no = builder.new_block(module, span);
            for k in 0..len {
                let elem_lhs = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: lhs,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(elem),
                    span,
                );
                let elem_rhs = builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base: rhs,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k as i32)],
                    },
                    IrTy::Ptr(elem),
                    span,
                );
                let same = emit_eq_at(helpers, module, &mut builder, elem_lhs, elem_rhs, elem, span);
                let next = builder.new_block(module, span);
                builder.seal(
                    module,
                    Terminator::CondBr { cond: same, then_branch: next, else_branch: no },
                );
                builder.goto(next);
            }
            let yes = bool_const(module, true);
            builder.seal(module, Terminator::Ret(Some(yes)));
            builder.goto(no);
            let no_value = bool_const(module, false);
            builder.seal(module, Terminator::Ret(Some(no_value)));
        }
        TyKind::Vec(inner) => {
            let usize_ty = module.tys.intern(TyKind::Usize);
            let zero = i32_const(module, 0);
            let one = i32_const(module, 1);
            let field = |builder: &mut FnBuilder, module: &mut Module, base, k, out: IrTy| {
                builder.emit_value(
                    module,
                    InstKind::Gep {
                        pointee: ty,
                        base,
                        steps: vec![GepIndex::Const(0), GepIndex::Const(k)],
                    },
                    out,
                    span,
                )
            };
            let lhs_data_addr = field(&mut builder, module, lhs, 0, IrTy::Ptr(inner));
            let lhs_len_addr = field(&mut builder, module, lhs, 1, IrTy::Ptr(usize_ty));
            let rhs_data_addr = field(&mut builder, module, rhs, 0, IrTy::Ptr(inner));
            let rhs_len_addr = field(&mut builder, module, rhs, 1, IrTy::Ptr(usize_ty));
            let len_lhs = builder.emit_value(module, InstKind::Load(lhs_len_addr), IrTy::I32, span);
            let len_rhs = builder.emit_value(module, InstKind::Load(rhs_len_addr), IrTy::I32, span);
            let data_lhs = builder.emit_value(module, InstKind::Load(lhs_data_addr), IrTy::Ptr(inner), span);
            let data_rhs = builder.emit_value(module, InstKind::Load(rhs_data_addr), IrTy::Ptr(inner), span);
            let i_slot = builder.alloca(module, usize_ty, span);
            builder.emit_void(
                module, 
                InstKind::Store { 
                    ptr: i_slot, 
                    value: zero 
                }, 
                span
            );
            let same_len = builder.emit_value(
                module,
                InstKind::Cmp { 
                    lhs: len_lhs, 
                    rhs: len_rhs, 
                    op: CmpOp::Eq 
                },
                IrTy::I1,
                span,
            );
            let no = builder.new_block(module, span);
            let head = builder.new_block(module, span);
            builder.seal(
                module,
                Terminator::CondBr { cond: same_len, then_branch: head, else_branch: no },
            );

            builder.goto(head);
            let i = builder.emit_value(module, InstKind::Load(i_slot), IrTy::I32, span);
            let more = builder.emit_value(
                module,
                InstKind::Cmp { lhs: i, rhs: len_lhs, op: CmpOp::Ult },
                IrTy::I1,
                span,
            );
            let body = builder.new_block(module, span);
            let yes = builder.new_block(module, span);
            builder.seal(
                module,
                Terminator::CondBr { cond: more, then_branch: body, else_branch: yes },
            );

            builder.goto(body);
            let elem_lhs = builder.emit_value(
                module,
                InstKind::Gep {
                    pointee: inner,
                    base: data_lhs,
                    steps: vec![GepIndex::Value(i)],
                },
                IrTy::Ptr(inner),
                span,
            );
            let elem_rhs = builder.emit_value(
                module,
                InstKind::Gep {
                    pointee: inner,
                    base: data_rhs,
                    steps: vec![GepIndex::Value(i)],
                },
                IrTy::Ptr(inner),
                span,
            );
            let same = emit_eq_at(helpers, module, &mut builder, elem_lhs, elem_rhs, inner, span);
            let inc = builder.new_block(module, span);
            builder.seal(
                module,
                Terminator::CondBr { cond: same, then_branch: inc, else_branch: no },
            );
            builder.goto(inc);
            let next = builder.emit_value(
                module,
                InstKind::Binary { lhs: i, rhs: one, op: BinOp::Add },
                IrTy::I32,
                span,
            );
            builder.emit_void(module, InstKind::Store { ptr: i_slot, value: next }, span);
            builder.seal(module, Terminator::Br(head));

            builder.goto(yes);
            let yes_value = bool_const(module, true);
            builder.seal(module, Terminator::Ret(Some(yes_value)));
            builder.goto(no);
            let no_value = bool_const(module, false);
            builder.seal(module, Terminator::Ret(Some(no_value)));
        }
        _ => {
            let same = emit_eq_at(helpers, module, &mut builder, lhs, rhs, ty, span);
            builder.seal(module, Terminator::Ret(Some(same)));
        }
    }
}

/// `@__rx_alloc`：`malloc` 的包装。`align` 只按 ABI 占位——REIMU 的 `malloc` 已满足对齐。
fn build_alloc(module: &mut Module, span: Span) -> FuncId {
    let unit = module.tys.intern(TyKind::Unit);
    let ptr = IrTy::Ptr(unit);
    let func = module.begin_raw_fn(
        "@__rx_alloc".to_string(),
        ptr,
        None,
        &[IrTy::I32, IrTy::I32],
        Linkage::External,
        span,
    );
    let malloc = module.declare("@malloc".to_string(), ptr, &[IrTy::I32], false, span);
    let mut builder = FnBuilder::new(module, func);
    let size = builder.param(module, 0);
    let p = builder.emit_value(
        module,
        InstKind::Call {
            callee: malloc,
            args: vec![size],
        },
        ptr,
        span,
    );
    builder.seal(module, Terminator::Ret(Some(p)));
    func
}

fn helper_abi(module: &Module, kind: HelperKind, ty: TyId) -> (IrTy, Option<TyId>, Vec<IrTy>) {
    let tys = &module.tys;
    match kind {
        HelperKind::Clone => match tys.kind_of(ty) {
            TyKind::Boxed(inner) => (IrTy::Ptr(inner), None, vec![IrTy::Ptr(ty)]),
            _ => (IrTy::Void, Some(ty), vec![IrTy::Ptr(ty)]),
        },
        HelperKind::Eq => (IrTy::I1, None, vec![IrTy::Ptr(ty), IrTy::Ptr(ty)]),
        HelperKind::VecPush => {
            let elem = vec_elem(tys, ty);
            (IrTy::Void, None, vec![IrTy::Ptr(ty), IrTy::param(tys, elem)])
        }
        HelperKind::VecRemove => {
            let elem = vec_elem(tys, ty);
            if is_aggregate(tys, elem) {
                (IrTy::Void, Some(elem), vec![IrTy::Ptr(ty), IrTy::I32])
            } else {
                (IrTy::of(tys, elem), None, vec![IrTy::Ptr(ty), IrTy::I32])
            }
        }
    }
}

fn vec_elem(tys: &TyArena, ty: TyId) -> TyId {
    match tys.kind_of(ty) {
        TyKind::Vec(inner) => inner,
        _ => unreachable!("Vec helper 的载荷应当是 Vec"),
    }
}

pub fn ty_mangle(tys: &TyArena, ty: TyId) -> String {
    match tys.kind_of(ty) {
        TyKind::I32 => "i32".to_string(),
        TyKind::U32 => "u32".to_string(),
        TyKind::Isize => "isize".to_string(),
        TyKind::Usize => "usize".to_string(),
        TyKind::Bool => "bool".to_string(),
        TyKind::Unit => "unit".to_string(),
        TyKind::Never => "never".to_string(),
        TyKind::Ref { mutable, inner } => format!(
            "Ref{}.{}",
            if mutable { "Mut" } else { "" },
            ty_mangle(tys, inner)
        ),
        TyKind::Boxed(inner) => format!("Box.{}", ty_mangle(tys, inner)),
        TyKind::Vec(inner) => format!("Vec.{}", ty_mangle(tys, inner)),
        TyKind::Array { elem, len } => format!("Arr.{}.{}", ty_mangle(tys, elem), len),
        TyKind::Struct(id) => tys.struct_def(id).name.clone(),
    }
}

fn helper_name(module: &Module, kind: HelperKind, ty: TyId) -> String {
    let tys = &module.tys;
    let (kind, mangled) = match kind {
        HelperKind::Clone => ("clone", ty_mangle(tys, ty)),
        HelperKind::Eq => ("eq", ty_mangle(tys, ty)),
        HelperKind::VecPush => ("vec.push", ty_mangle(tys, vec_elem(tys, ty))),
        HelperKind::VecRemove => ("vec.remove", ty_mangle(tys, vec_elem(tys, ty))),
    };
    format!("@__rx.__h.{}.{}", kind, mangled)
}

/// helper body 的指令入口：`alloca` 一律落 entry 块，其余落当前块。
pub struct FnBuilder {
    func: FuncId,
    entry: BlockId,
    cur: BlockId,
}

impl FnBuilder {
    pub fn new(module: &Module, func: FuncId) -> Self {
        let entry = module.funcs[func.0].blocks[0];
        Self { func, entry, cur: entry }
    }

    pub fn param(&self, module: &Module, index: usize) -> ValueId {
        module.param(self.func, index)
    }

    pub fn emit_value(
        &mut self,
        module: &mut Module,
        inst: InstKind,
        ty: IrTy,
        span: Span,
    ) -> ValueId {
        module.emit_value(self.cur, inst, ty, span)
    }

    pub fn emit_void(&mut self, module: &mut Module, inst: InstKind, span: Span) {
        module.emit_void(self.cur, inst, span)
    }

    pub fn new_block(&mut self, module: &mut Module, span: Span) -> BlockId {
        module.begin_block(self.func, span)
    }

    pub fn goto(&mut self, block: BlockId) {
        self.cur = block;
    }

    pub fn seal(&mut self, module: &mut Module, term: Terminator) {
        module.finish_block(self.cur, term)
    }

    pub fn alloca(&mut self, module: &mut Module, ty: TyId, span: Span) -> ValueId {
        module.emit_value(self.entry, InstKind::Alloca(ty), IrTy::Ptr(ty), span)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parser;
    use crate::ir::lower::program;
    use crate::sema;

    fn lower(src: &str) -> Module {
        let ast = parser::parse_crate(src.as_bytes()).unwrap();
        let checked = sema::check(&ast, src.as_bytes()).unwrap();
        program(&ast, src.as_bytes(), checked)
    }

    fn span() -> Span {
        Span { start: 0, end: 0 }
    }

    #[test]
    fn push_fast_paths_rejoin_between_calls_and_before_the_return() {
        let module = lower(
            "fn f() -> usize { let mut v = Vec::<i32>::new(); v.push(7); \
             Vec::<i32>::push(&mut v, 8); let len = v.len(); len } fn main() {}",
        );
        let func = module.funcs.iter().position(|f| f.name == "@__rx.f").unwrap();
        let entry = module.funcs[func].blocks[0];
        let mut block = entry;

        let allocas = module.blocks[entry.0].insts.iter().filter(|inst| {
            matches!(module.insts[inst.0].kind, InstKind::Alloca(_))
        }).count();
        assert_eq!(allocas, 2);
        for expected in [7, 8] {
            let Terminator::CondBr { then_branch: grow, else_branch: fast, .. } = module.blocks[block.0].terminator
                else { panic!("push 应当按容量分支") };
            let [call] = module.blocks[grow.0].insts[..] else { panic!("满容量边应调用 helper") };
            let InstKind::Call { callee, .. } = module.insts[call.0].kind else { unreachable!() };
            assert_eq!(module.funcs[callee.0].name, "@__rx.__h.vec.push.i32");
            let fast_insts = module.blocks[fast.0].insts.iter().map(|inst| &module.insts[inst.0].kind);
            assert_eq!(fast_insts.clone().filter(|inst| matches!(inst, InstKind::Store { .. })).count(), 2);
            assert!(fast_insts.clone().filter_map(|inst| match inst {
                InstKind::Store { value, .. } => Some(value),
                _ => None,
            }).any(|value| match module.values[value.0].kind {
                ValueKind::Const(id) => matches!(module.consts[id.0].kind, ConstKind::Int(n) if n == expected),
                _ => false,
            }));
            assert!(!fast_insts.clone().any(|inst| matches!(inst, InstKind::Call { .. })));
            let Terminator::Br(next) = module.blocks[fast.0].terminator else { unreachable!() };
            assert!(matches!(module.blocks[grow.0].terminator, Terminator::Br(target) if target == next));
            block = next;
        }
        assert!(matches!(module.blocks[block.0].terminator, Terminator::Ret(Some(_))));
    }

    #[test]
    fn push_fast_path_copies_aggregate_elements() {
        let module = lower(
            "struct Item { x: i32, y: i32 } fn main() { let mut v = Vec::<Item>::new(); \
             v.push(Item { x: 1, y: 2 }); }",
        );
        let entry = module.funcs.iter().find(|f| f.name == "@__rx.main").unwrap().blocks[0];
        let Terminator::CondBr { else_branch: fast, .. } = module.blocks[entry.0].terminator
            else { panic!("push 应当按容量分支") };
        assert!(module.blocks[fast.0].insts.iter().any(|inst| {
            matches!(module.insts[inst.0].kind, InstKind::Memcpy { len: MemLen::Const(8), .. })
        }));
    }

    /// 壳先入 map、body 后生成：递归类型的第二次 `ensure` 必须拿到同一个 `FuncId`。
    #[test]
    fn ensure_registers_the_shell_before_its_body() {
        let mut module = lower("fn main() {}");
        let i32_ty = module.tys.intern(TyKind::I32);
        let vec_ty = module.tys.intern(TyKind::Vec(i32_ty));
        let mut helpers = Helpers::default();

        let first = helpers.ensure(&mut module, HelperKind::Clone, vec_ty, span());
        let second = helpers.ensure(&mut module, HelperKind::Clone, vec_ty, span());
        assert_eq!(first, second);
        assert_eq!(helpers.pending.len(), 1);

        let func = &module.funcs[first.0];
        assert_eq!(func.name, "@__rx.__h.clone.Vec.i32");
        assert_eq!(func.ret, IrTy::Void);
        assert_eq!(func.sret, Some(vec_ty));
        assert_eq!(func.params.len(), 2);
        assert_eq!(module.values[func.params[0].0].ty, IrTy::Ptr(vec_ty));
        assert_eq!(module.values[func.params[1].0].ty, IrTy::Ptr(vec_ty));
    }

    /// 运行时包装惰性生成：同一符号问两次只发一份，`@malloc` 的声明也只发一次。
    #[test]
    fn runtime_wrappers_are_emitted_once() {
        let mut module = lower("fn main() {}");
        let mut helpers = Helpers::default();

        let first = helpers.runtime_fn(&mut module, RuntimeSym::Alloc, span());
        let second = helpers.runtime_fn(&mut module, RuntimeSym::Alloc, span());

        assert_eq!(first, second);
        assert_eq!(
            module.funcs.iter().filter(|f| f.name == "@__rx_alloc").count(),
            1
        );
        assert_eq!(
            module.funcs.iter().filter(|f| f.name == "@malloc").count(),
            1
        );
        let func = &module.funcs[first.0];
        assert_eq!(func.params.len(), 2);
        assert!(matches!(func.linkage, Linkage::External));
        let entry = &module.blocks[func.blocks[0].0];
        assert!(matches!(entry.terminator, Terminator::Ret(Some(_))));
    }

    #[test]
    fn helper_names_are_type_mangled_and_never_collide_with_user_methods() {
        let mut module = lower("fn main() {}");
        let i32_ty = module.tys.intern(TyKind::I32);
        let box_ty = module.tys.intern(TyKind::Boxed(i32_ty));
        let vec_ty = module.tys.intern(TyKind::Vec(box_ty));
        let arr_ty = module.tys.intern(TyKind::Array { elem: i32_ty, len: 3 });

        assert_eq!(ty_mangle(&module.tys, vec_ty), "Vec.Box.i32");
        assert_eq!(ty_mangle(&module.tys, arr_ty), "Arr.i32.3");
        let name = helper_name(&module, HelperKind::Clone, vec_ty);
        assert_eq!(name, "@__rx.__h.clone.Vec.Box.i32");
        assert!(name.starts_with("@__rx.__h."));
    }

    /// 无论 helper 当前在哪个块，`alloca` 都落 entry。
    #[test]
    fn fn_builder_puts_allocas_in_the_entry_block() {
        let mut module = lower("fn main() {}");
        let i32_ty = module.tys.intern(TyKind::I32);
        let func = module.begin_raw_fn(
            "@test".to_string(),
            IrTy::Void,
            None,
            &[],
            Linkage::Internal,
            span(),
        );
        let entry = module.funcs[func.0].blocks[0];
        let mut builder = FnBuilder::new(&module, func);
        let second = builder.new_block(&mut module, span());
        builder.goto(second);
        builder.alloca(&mut module, i32_ty, span());

        assert!(
            module.blocks[entry.0]
                .insts
                .iter()
                .any(|i| matches!(&module.insts[i.0].kind, InstKind::Alloca(_)))
        );
        assert!(module.blocks[second.0].insts.is_empty());
    }
}
