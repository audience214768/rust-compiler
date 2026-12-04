use std::collections::HashMap;

use crate::frontend::ast;
use crate::frontend::ast::{Ast, ExprId, ExprKind, ItemId, ItemKind, StmtId, StmtKind, Lit, AssignOp};
use crate::frontend::Span;

use crate::sema::tables::{Category, Checked, Coercion, Tables, TyId};
use crate::sema::{BindingId, ValueSym, TyKind, ConstVal, Builtin};

use super::Module;
use super::{BlockId, ValueId, FuncId, InstKind, IrTy, MemLen, ConstKind, ValueKind, CmpOp, UnOp, is_aggregate, GepIndex, Terminator, Linkage};
use super::builtins::{HelperKind, Helpers};

struct LowerCtx<'a> {
    ast: &'a Ast,
    src: &'a [u8],
    tables: &'a Tables,
    module: &'a mut Module,
    cur_func: Option<FuncId>,
    /// 当前落笔点；`None` 表示上一个块已经封口。
    cur_block: Option<BlockId>,
    vars: HashMap<BindingId, ValueId>,
    decls: HashMap<ItemId, FuncId>,
    /// 源码里根层的 `main`；收尾时用它发 `@main` 的 C 入口包装。
    main_func: Option<(FuncId, Span)>,
    helpers: Helpers,
    loops: Vec<LoopCtx>,
}

struct LoopCtx {
    cont: BlockId,
    exit: BlockId,
    result: Option<ValueId>,
}

impl<'a> LowerCtx<'a> {
    fn new(ast: &'a Ast, src: &'a [u8], tables: &'a Tables, module: &'a mut Module) -> Self {
        Self {
            ast,
            src,
            tables,
            module,
            cur_func: None,
            cur_block: None,
            vars: HashMap::new(),
            decls: HashMap::new(),
            main_func: None,
            helpers: Helpers::default(),
            loops: Vec::new(),
        }
    }
    fn cur(&mut self, span: Span) -> BlockId {
        match self.cur_block {
            Some(block) => block,
            None => {
                let block = self.module.begin_block(self.cur_func.unwrap(), span);
                self.cur_block = Some(block);
                block
            }
        }
    }
    fn goto(&mut self, block: BlockId) {
        self.cur_block = Some(block);
    }
    fn seal(&mut self, term: Terminator) {
        let block = self.cur_block.expect("seal 要求当前块还开着");
        self.module.finish_block(block, term);
        self.cur_block = None;
    }
    fn close(&mut self, term: Terminator) {
        if self.cur_block.is_some() {
            self.seal(term);
        }
    }
    fn emit_value(&mut self, inst: InstKind, ty: IrTy, span: Span) -> ValueId {
        let block = self.cur(span);
        self.module.emit_value(block, inst, ty, span)
    }
    fn emit_void(&mut self, inst: InstKind, span: Span) {
        let block = self.cur(span);
        self.module.emit_void(block, inst, span);
    }
    fn join_value(&mut self, slot: Option<ValueId>, ty_id: TyId, span: Span) -> Option<ValueId> {
        match slot {
            None => None,
            Some(slot) if is_aggregate(&self.module.tys, ty_id) => Some(slot),
            Some(slot) => Some(self.emit_load(slot, ty_id, span)),
        }
    }
    fn mangle(&self, item_id: ItemId, name: String) -> String {
        match self.tables.value_to_impl.get(&item_id) {
            Some(struct_id) => "@__rx.".to_string() + &self.module.tys.struct_def(*struct_id).name + "." + &name,
            None => "@__rx.".to_string() + &name,
        }
    }
    fn text(&self, span: Span) -> &'a str {
        std::str::from_utf8(&self.src[span.start as usize..span.end as usize])
            .expect("lexer 保证非 ASCII 已被拒绝")
    }
    fn decl_func(&mut self) {
        for item_id in &self.ast.root {
            match &self.ast.items[item_id.0].kind {
                ItemKind::Fn { name, .. } => {
                    let sig = &self.tables.fn_sig[&item_id];
                    let func_id = self.module.begin_fn(self.mangle(*item_id, self.text(name.span).to_string()), sig, self.ast.items[item_id.0].span);
                    self.decls.insert(*item_id, func_id);
                    if self.text(name.span) == "main" {
                        self.main_func = Some((func_id, self.ast.items[item_id.0].span));
                    }
                }
                ItemKind::Impl { items, .. } => {
                    for item_id in items {
                        if let ItemKind::Fn { name, .. } = &self.ast.items[item_id.0].kind {
                            let sig = &self.tables.fn_sig[&item_id];
                            let func_id = self.module.begin_fn(self.mangle(*item_id, self.text(name.span).to_string()), sig, self.ast.items[item_id.0].span);
                            self.decls.insert(*item_id, func_id);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fn lower_operand(&mut self, expr: ExprId, to_target: bool) -> Option<(ValueId, TyId)> {
        let mut ty = self.tables.exprs[expr.0].ty_id.unwrap();
        let mut value_id = self.lower_value(expr)?;
        while let TyKind::Ref { inner, .. } = self.module.tys.kind_of(ty) {
            value_id = self.emit_load(value_id, inner, self.ast.exprs[expr.0].span);
            ty = inner;
            if !to_target {
                break;
            }
        }
        Some((value_id, ty))
    }

    fn bin_op(&self, op: &ast::BinOp, result_ty: TyId) -> super::BinOp {
        match op {
            ast::BinOp::Add => super::BinOp::Add,
            ast::BinOp::Sub => super::BinOp::Sub,
            ast::BinOp::Mul => super::BinOp::Mul,
            ast::BinOp::BitAnd => super::BinOp::And,
            ast::BinOp::BitOr => super::BinOp::Or,
            ast::BinOp::BitXor => super::BinOp::Xor,
            ast::BinOp::Div => match self.module.tys.kind_of(result_ty) {
                TyKind::I32 | TyKind::Isize => super::BinOp::SDiv,
                TyKind::U32 | TyKind::Usize => super::BinOp::UDiv,
                _ => unreachable!(),
            },
            ast::BinOp::Rem => match self.module.tys.kind_of(result_ty) {
                TyKind::I32 | TyKind::Isize => super::BinOp::SRem,
                TyKind::U32 | TyKind::Usize => super::BinOp::URem,
                _ => unreachable!(),
            },
            ast::BinOp::Shl => super::BinOp::Shl,
            ast::BinOp::Shr => match self.module.tys.kind_of(result_ty) {
                TyKind::I32 | TyKind::Isize => super::BinOp::Ashr,
                TyKind::U32 | TyKind::Usize => super::BinOp::LShr,
                _ => unreachable!(),
            },
            ast::BinOp::And | ast::BinOp::Or => {
                unreachable!()
            }
            _ => unreachable!(),
        }
    }

    fn cmp_pred(&self, op: &ast::BinOp, operand_ty: TyId) -> CmpOp {
        let signed = match self.module.tys.kind_of(operand_ty) {
            TyKind::I32 | TyKind::Isize => true,
            TyKind::U32 | TyKind::Usize => false,
            TyKind::Bool => false,
            _ => unreachable!(),
        };
        match op {
            ast::BinOp::Eq => CmpOp::Eq,
            ast::BinOp::Ne => CmpOp::Ne,
            ast::BinOp::Lt => if signed { CmpOp::Slt } else { CmpOp::Ult },
            ast::BinOp::Le => if signed { CmpOp::Sle } else { CmpOp::Ule },
            ast::BinOp::Gt => if signed { CmpOp::Sgt } else { CmpOp::Ugt },
            ast::BinOp::Ge => if signed { CmpOp::Sge } else { CmpOp::Uge },
            _ => unreachable!(),
        }
    }

    fn entry(&self) -> BlockId {
        self.module.funcs[self.cur_func.unwrap().0].blocks[0]
    }
    fn ty_of(&self, expr_id: ExprId) -> TyId {
        self.tables.exprs[expr_id.0].ty_id.unwrap()
    }

    fn is_place(&self, expr_id: ExprId) -> bool {
        matches!(self.tables.exprs[expr_id.0].cat, Some(Category::Place(_)))
    }

    fn is_homeless_agg(&self, expr_id: ExprId) -> bool {
        is_aggregate(&self.module.tys, self.ty_of(expr_id))
            && matches!(
                self.ast.exprs[expr_id.0].kind,
                ExprKind::Struct { .. }
                    | ExprKind::Array(_)
                    | ExprKind::ArrayRepeat { .. }
                    | ExprKind::Call { .. }
                    | ExprKind::Method { .. }
            )
    }

    fn emit_load(&mut self, addr: ValueId, ty_id: TyId, span: Span) -> ValueId {
        self.emit_value(InstKind::Load(addr), IrTy::of(&self.module.tys, ty_id), span)
    }
    fn emit_alloca(&mut self, ty_id: TyId, span: Span) -> ValueId {
        self.module.emit_value(self.entry(), InstKind::Alloca(ty_id), IrTy::Ptr(ty_id), span)
    }

    fn copy_value(&mut self, value_id: ValueId, dst: ValueId, ty_id: TyId, span: Span) {
        let inst = if is_aggregate(&self.module.tys, ty_id) {
            InstKind::Memcpy {
                dst,
                src: value_id,
                len: MemLen::Const(self.module.tys.size_of(ty_id)),
            }
        } else {
            InstKind::Store { ptr: dst, value: value_id }
        };
        self.emit_void(inst, span);
    }
    fn lower_base(&mut self, expr_id: ExprId) -> (ValueId, TyId) {
        let mut value_id = self.lower_value(expr_id).expect("聚合类型必然有值");
        if let IrTy::Ptr(mut ptr) = self.module.values[value_id.0].ty {
            while let TyKind::Ref { inner, .. } | TyKind::Boxed(inner) = self.module.tys.kind_of(ptr) {
                value_id = self.emit_value(
                    InstKind::Load(value_id),
                    IrTy::of(&self.module.tys, ptr),
                    self.ast.exprs[expr_id.0].span
                );
                ptr = inner;
            }
            (value_id, ptr)
        } else {
            unreachable!("必然是地址")
        }
    }
    fn lower_place(&mut self, expr_id: ExprId) -> ValueId {
        if self.tables.exprs[expr_id.0].diverges {
            self.lower_place_effects(expr_id);
            return self.module.const_null(IrTy::Ptr(self.ty_of(expr_id)));
        }
        if !self.is_place(expr_id) {
            let ty_id = self.ty_of(expr_id);
            let slot = self.emit_alloca(ty_id, self.ast.exprs[expr_id.0].span);
            self.lower_into(expr_id, slot);
            return slot;
        }
        match &self.ast.exprs[expr_id.0].kind {
            ExprKind::Path(_) => match self.tables.exprs[expr_id.0].res {
                Some(ValueSym::Local(binding_id)) => *self
                    .vars
                    .get(&binding_id)
                    .expect("这个绑定没有槽：0 字节类型，或形参 / 接收者还没接线"),
                _ => unreachable!("`cat` 说这是 place，`res` 就只可能是 Local"),
            },
            ExprKind::Paren(inner) => self.lower_place(*inner),
            ExprKind::Deref(inner) => self.lower_value(*inner).expect("解引用的基座必须有值"),
            ExprKind::Field { recv, name } => {
                let (base, ty_id) = self.lower_base(*recv);
                let TyKind::Struct(struct_id) = self.module.tys.kind_of(ty_id) else {
                    unreachable!("the recv should be struct");
                };
                let struct_def = self.module.tys.struct_def(struct_id);
                let field_name = self.text(name.span);
                if let Some(index) = struct_def.fields.iter().position(|(name, _)| name == field_name) {
                    self.emit_value(
                        InstKind::Gep {
                            pointee: ty_id,
                            base,
                            steps: vec![GepIndex::Const(0), GepIndex::Const(index as i32)]
                        },
                        IrTy::Ptr(struct_def.fields[index].1),
                        self.ast.exprs[expr_id.0].span
                    )
                } else {
                    unreachable!("the recv should be able to deref to a struct");
                }
            }
            ExprKind::Index { recv, index } => {
                let (base, ty_id) = self.lower_base(*recv);
                let index = self.lower_value(*index).expect("下标应该是个值");
                match self.module.tys.kind_of(ty_id) {
                    TyKind::Array { elem, .. } => {
                        self.emit_value(
                            InstKind::Gep {
                                pointee: ty_id,
                                base,
                                steps: vec![GepIndex::Const(0), GepIndex::Value(index)]
                            },
                            IrTy::Ptr(elem),
                            self.ast.exprs[expr_id.0].span,
                        )
                    }
                    TyKind::Vec(inner) => {
                        let data_addr = self.emit_value(
                            InstKind::Gep { 
                                pointee: ty_id, 
                                base, 
                                steps: vec![GepIndex::Const(0), GepIndex::Const(0)]
                            }, 
                            IrTy::Ptr(inner), 
                            self.ast.exprs[expr_id.0].span,
                        );
                        let data_ptr = self.emit_value(
                            InstKind::Load(data_addr), 
                            IrTy::Ptr(inner), 
                            self.ast.exprs[expr_id.0].span,
                        );
                        self.emit_value(
                            InstKind::Gep { 
                                pointee: inner, 
                                base: data_ptr, 
                                steps: vec![GepIndex::Value(index)] 
                            }, 
                            IrTy::Ptr(inner), 
                            self.ast.exprs[expr_id.0].span,
                        )
                    }
                    _ => unreachable!("index只有数组和vec两种情况"),
                }
            } 
            _ => unreachable!("`cat == Place` 只可能来自 Path / Deref / Field / Index / Paren"),
        }
    }
    fn lower_place_effects(&mut self, expr_id: ExprId) {
        match &self.ast.exprs[expr_id.0].kind {
            ExprKind::Path(_) => {}
            ExprKind::Paren(inner) => self.lower_place_effects(*inner),
            ExprKind::Deref(inner) => {
                self.lower_value(*inner);
            }
            ExprKind::Field { recv, .. } => {
                self.lower_value(*recv);
            }
            ExprKind::Index { recv, index } => {
                self.lower_value(*recv);
                self.lower_value(*index);
            }
            _ => {
                self.lower_value(expr_id);
            }
        }
    }
    fn lower_value(&mut self, expr_id: ExprId) -> Option<ValueId> {
        let info = self.tables.exprs[expr_id.0];
        let value = self.lower_value_inner(expr_id)?;
        if info.diverges {
            return None;
        }
        match info.coercion {
            Some(Coercion::RefToInner { from }) => {
                let to = info.ty_id.unwrap();
                Some(self.deref_ref_to(value, from, to, self.ast.exprs[expr_id.0].span))
            }
            _ => Some(value),
        }
    }

    /// 源值指向 `from.inner`；沿内置解引用走到 `to.inner` 再借用。
    fn deref_ref_to(&mut self, mut value: ValueId, from: TyId, to: TyId, span: Span) -> ValueId {
        let TyKind::Ref { inner: mut cur, .. } = self.module.tys.kind_of(from) else {
            unreachable!("RefToInner 的源类型应当是引用");
        };
        let TyKind::Ref { inner: target, .. } = self.module.tys.kind_of(to) else {
            unreachable!("RefToInner 的目标类型应当是引用");
        };
        while cur != target {
            value = self.emit_load(value, cur, span);
            cur = match self.module.tys.kind_of(cur) {
                TyKind::Ref { inner, .. } | TyKind::Boxed(inner) => inner,
                _ => unreachable!("derefs_to 保证还能继续解引用"),
            };
        }
        value
    }

    fn lower_equality(&mut self, op: &ast::BinOp, lhs: ExprId, rhs: ExprId, span: Span) -> Option<ValueId> {
        // 零尺寸操作数没有可比较的位，但子表达式的副作用仍要发
        if self.module.tys.size_of(self.ty_of(lhs)) == 0
            || self.module.tys.size_of(self.ty_of(rhs)) == 0
        {
            self.lower_value(lhs);
            self.lower_value(rhs);
            let value = self.module.const_int(
                if matches!(op, ast::BinOp::Eq) { 1 } else { 0 },
                IrTy::I1,
            );
            return Some(value);
        }
        let (lhs_value, lhs_ty) = self.lower_operand(lhs, true)?;
        let (rhs_value, _) = self.lower_operand(rhs, true)?;
        let same = match self.module.tys.kind_of(lhs_ty) {
            TyKind::Boxed(inner) => {
                let func = self.helpers.ensure(self.module, HelperKind::Eq, inner, span);
                self.emit_value(
                    InstKind::Call {
                        callee: func,
                        args: vec![lhs_value, rhs_value],
                    },
                    IrTy::I1,
                    span,
                )
            }
            _ if is_aggregate(&self.module.tys, lhs_ty) => {
                let func = self.helpers.ensure(self.module, HelperKind::Eq, lhs_ty, span);
                self.emit_value(
                    InstKind::Call {
                        callee: func,
                        args: vec![lhs_value, rhs_value],
                    },
                    IrTy::I1,
                    span,
                )
            }
            _ => self.emit_value(
                InstKind::Cmp { lhs: lhs_value, rhs: rhs_value, op: CmpOp::Eq },
                IrTy::I1,
                span,
            ),
        };
        Some(if matches!(op, ast::BinOp::Ne) {
            self.emit_value(InstKind::Unary { op: UnOp::Not, value: same }, IrTy::I1, span)
        } else {
            same
        })
    }

    fn lower_boolean_op(&mut self, op: &ast::BinOp, lhs: ExprId, rhs: ExprId, target_ty: TyId, span: Span) -> Option<ValueId> {
        let slot = self.emit_alloca(target_ty, span);
        let (l, _) = self.lower_operand(lhs, false)?;
        let rhs_block = self.module.begin_block(
            self.cur_func.unwrap(), 
            span
        );
        let join_block = self.module.begin_block(
            self.cur_func.unwrap(), 
            span
        );
        self.emit_void(
            InstKind::Store { 
                ptr: slot, 
                value: l 
            }, 
            span
        );
        let (then_block, else_block) = if let ast::BinOp::And = *op {
            (rhs_block, join_block)
        } else {
            (join_block, rhs_block)
        };
        self.close(Terminator::CondBr { 
            cond: l, 
            then_branch: then_block, 
            else_branch: else_block 
        });
        self.goto(rhs_block);
        if let Some((r, _)) = self.lower_operand(rhs, false) {
            self.emit_void(
                InstKind::Store {
                    ptr: slot,
                    value: r
                },
                span
            );
        }
        self.close(Terminator::Br(join_block));
        self.goto(join_block);
        Some(self.emit_load(slot, target_ty, span))
    }

    fn lower_value_inner(&mut self, expr_id: ExprId) -> Option<ValueId> {
        let ty_id = self.ty_of(expr_id);
        let span = self.ast.exprs[expr_id.0].span;
        if self.is_homeless_agg(expr_id) {
            let slot = self.emit_alloca(ty_id, span);
            self.lower_agg_at(expr_id, slot);
            return Some(slot);
        }
        if self.is_place(expr_id) {
            if self.module.tys.size_of(ty_id) == 0 {
                if self.tables.exprs[expr_id.0].diverges {
                    self.lower_place_effects(expr_id);
                }
                return None;
            }
            let addr = self.lower_place(expr_id);
            return Some(if is_aggregate(&self.module.tys, ty_id) {
                addr
            } else {
                self.emit_load(addr, ty_id, span)
            });
        }
        match &self.ast.exprs[expr_id.0].kind {
            ExprKind::Lit(lit) => {
                match lit {
                    Lit::Int { value, .. } => {
                        let ir_ty = IrTy::of(&self.module.tys, self.tables.exprs[expr_id.0].ty_id.unwrap());
                        let const_id = self.module.push_const(ConstKind::Int(*value as i32), ir_ty);
                        Some(self.module.push_value(ValueKind::Const(const_id), ir_ty))
                    }
                    Lit::Bool(bool) => {
                        let ir_ty = IrTy::of(&self.module.tys, self.tables.exprs[expr_id.0].ty_id.unwrap());
                        let const_id = self.module.push_const(ConstKind::Int(*bool as i32), ir_ty);
                        Some(self.module.push_value(ValueKind::Const(const_id), ir_ty))
                    }
                }
            }
            ExprKind::Unit => {
                None
            }
            ExprKind::Path(_) => {
                match self.tables.exprs[expr_id.0].res {
                    Some(ValueSym::Const(item_id)) => {
                        match self.tables.const_values[&item_id].0 {
                            ConstVal::Int(value) => {
                                let const_id = self.module.push_const(ConstKind::Int(value as i32), IrTy::I32);
                                Some(self.module.push_value(ValueKind::Const(const_id), IrTy::I32))
                            }
                            ConstVal::Bool(value) => {
                                let const_id = self.module.push_const(ConstKind::Int(value as i32), IrTy::I1);
                                Some(self.module.push_value(ValueKind::Const(const_id), IrTy::I1))
                            }
                        }
                    }
                    _ => unreachable!("fn and builtin shouldn't lower, the callee should acquired by decls")
                }
            }
            ExprKind::Paren(expr_id) => self.lower_value(*expr_id),
            ExprKind::Neg(inner) | ExprKind::Not(inner) => {
                let mut value_id = self.lower_value(*inner)?;
                if let TyKind::Ref { inner: target, .. } = self.module.tys.kind_of(self.tables.exprs[inner.0].ty_id.unwrap()) {
                    value_id = self.emit_load(value_id, target, self.ast.exprs[inner.0].span);
                }
                let op = if matches!(self.ast.exprs[expr_id.0].kind, ExprKind::Neg(_)) {
                    UnOp::Neg
                } else {
                    UnOp::Not
                };
                Some(self.emit_value(
                    InstKind::Unary { op, value: value_id },
                    IrTy::of(&self.module.tys, ty_id),
                    span,
                ))
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let span = self.ast.exprs[expr_id.0].span;
                if matches!(op, ast::BinOp::Eq | ast::BinOp::Ne) {
                    return self.lower_equality(op, *lhs, *rhs, span);
                }
                if matches!(op, ast::BinOp::And | ast::BinOp::Or) {
                    return self.lower_boolean_op(op, *lhs, *rhs, self.tables.exprs[expr_id.0].ty_id.unwrap(), span);
                }
                let result_ty_id = self.tables.exprs[expr_id.0].ty_id.unwrap();
                let is_cmp = matches!(
                    op,
                    ast::BinOp::Lt | ast::BinOp::Le | ast::BinOp::Gt | ast::BinOp::Ge
                );
                let (lhs_value_id, lhs_ty) = self.lower_operand(*lhs, is_cmp)?;
                let (mut rhs_value_id, _) = self.lower_operand(*rhs, is_cmp)?;
                if matches!(op, ast::BinOp::Shl | ast::BinOp::Shr) {
                    let value_31 = self.module.const_int(31, IrTy::I32);
                    rhs_value_id = self.emit_value(
                        InstKind::Binary { 
                            lhs: rhs_value_id, 
                            rhs: value_31, 
                            op: super::BinOp::And 
                        }, 
                        IrTy::of(&self.module.tys, lhs_ty), 
                        span
                    );
                }
                let inst = if is_cmp {
                    InstKind::Cmp {
                        lhs: lhs_value_id,
                        rhs: rhs_value_id,
                        op: self.cmp_pred(op, lhs_ty),
                    }
                } else {
                    InstKind::Binary {
                        lhs: lhs_value_id,
                        rhs: rhs_value_id,
                        op: self.bin_op(op, result_ty_id),
                    }
                };
                Some(self.emit_value(
                    inst,
                    IrTy::of(&self.module.tys, result_ty_id),
                    span,
                ))
            }
            ExprKind::Cast { expr_id: inner, .. } => {
                let mut value_id = self.lower_value(*inner)?;
                let ty_id = self.tables.exprs[inner.0].ty_id.unwrap();
                if TyKind::Bool == self.module.tys.kind_of(ty_id) && self.module.tys.kind_of(self.tables.exprs[expr_id.0].ty_id.unwrap()) != TyKind::Bool {
                    value_id = self.emit_value(
                        InstKind::Zext { value: value_id },
                        IrTy::of(&self.module.tys, self.tables.exprs[expr_id.0].ty_id.unwrap()),
                        self.ast.exprs[expr_id.0].span
                    );
                }
                Some(value_id)
            }
            ExprKind::Ref { mutable: _, inner } => Some(self.lower_place(*inner)),
            ExprKind::Assign { op, lhs, rhs } => {
                let lhs_ty = self.ty_of(*lhs);
                let span = self.ast.exprs[expr_id.0].span;
                let src = match op {
                    AssignOp::Assign => self.lower_value(*rhs)?,
                    _ => self.lower_operand(*rhs, true)?.0,
                };
                let dst = self.lower_place(*lhs);
                if self.tables.exprs[lhs.0].diverges {
                    return None;
                }
                match op {
                    AssignOp::Assign => self.copy_value(src, dst, lhs_ty, span),
                    _ => {
                        let old = self.emit_load(dst, lhs_ty, span);
                        let bop = assign_bin_op(op);
                        let src = if matches!(&bop, ast::BinOp::Shl | ast::BinOp::Shr) {
                            let value_31 = self.module.const_int(31, IrTy::I32);
                            self.emit_value(
                                InstKind::Binary { lhs: src, rhs: value_31, op: super::BinOp::And },
                                IrTy::of(&self.module.tys, lhs_ty),
                                span,
                            )
                        } else {
                            src
                        };
                        let new = self.emit_value(
                            InstKind::Binary {
                                lhs: old,
                                rhs: src,
                                op: self.bin_op(&bop, lhs_ty)
                            },
                            IrTy::of(&self.module.tys, lhs_ty),
                            span,
                        );
                        self.copy_value(new, dst, lhs_ty, span);
                    }
                }
                None
            }
            ExprKind::Block { stmts } => {
                if stmts.is_empty() {
                    return None;
                }
                for stmt_id in &stmts[..stmts.len() - 1] {
                    self.lower_stmt(*stmt_id);
                }
                let last = *stmts.last().unwrap();
                if let StmtKind::Expr { expr, semi: false } = self.ast.stmts[last.0].kind {
                    self.lower_value(expr)
                } else {
                    self.lower_stmt(last);
                    None
                }
            }
            ExprKind::If { cond, then_branch, else_branch} => {
                let then_block = self.module.begin_block(
                    self.cur_func.unwrap(),
                    self.ast.exprs[then_branch.0].span
                );
                let else_block = match else_branch {
                    Some(e) => Some(self.module.begin_block(
                        self.cur_func.unwrap(),
                        self.ast.exprs[e.0].span,
                    )),
                    None => None,
                };
                let join_block = self.module.begin_block(
                    self.cur_func.unwrap(),
                    self.ast.exprs[expr_id.0].span
                );
                let ty_id = self.ty_of(expr_id);
                let result_id = if self.module.tys.size_of(ty_id) == 0 {
                    None
                } else {
                    Some(self.emit_alloca(ty_id, self.ast.exprs[expr_id.0].span))
                };

                if let Some(cond_value) = self.lower_value(*cond) {
                    self.close(Terminator::CondBr {
                        cond: cond_value,
                        then_branch: then_block,
                        else_branch: else_block.unwrap_or(join_block),
                    });
                }

                self.goto(then_block);
                match result_id {
                    Some(slot) => self.lower_into(*then_branch, slot),
                    None => { self.lower_value(*then_branch); }
                }
                self.close(Terminator::Br(join_block));

                if let Some(else_expr) = else_branch {
                    self.goto(else_block.unwrap());
                    match result_id {
                        Some(slot) => self.lower_into(*else_expr, slot),
                        None => { self.lower_value(*else_expr); }
                    }
                    self.close(Terminator::Br(join_block));
                }

                self.goto(join_block);
                self.join_value(result_id, ty_id, self.ast.exprs[expr_id.0].span)
            }
            ExprKind::While { cond , body} => {
                let cond_block = self.module.begin_block(
                    self.cur_func.unwrap(),
                    self.ast.exprs[cond.0].span,
                );
                let body_block = self.module.begin_block(
                    self.cur_func.unwrap(),
                    self.ast.exprs[body.0].span,
                );
                let out_block = self.module.begin_block(
                    self.cur_func.unwrap(),
                    self.ast.exprs[expr_id.0].span,
                );
                self.close(Terminator::Br(cond_block));
                self.goto(cond_block);
                if let Some(cond_value) = self.lower_value(*cond) {
                    self.close(Terminator::CondBr {
                        cond: cond_value,
                        then_branch: body_block,
                        else_branch: out_block,
                    });
                }
                self.loops.push(LoopCtx { cont: cond_block, exit: out_block, result: None });
                self.goto(body_block);
                let _ = self.lower_value(*body);
                self.close(Terminator::Br(cond_block));
                self.loops.pop();
                self.goto(out_block);
                None
            }
            ExprKind::Loop(body) => {
                let body_block = self.module.begin_block(
                    self.cur_func.unwrap(),
                    self.ast.exprs[body.0].span
                );
                let out_block = self.module.begin_block(
                    self.cur_func.unwrap(),
                    self.ast.exprs[expr_id.0].span
                );
                self.close(Terminator::Br(body_block));
                let ty_id = self.ty_of(expr_id);
                let result_id = if self.module.tys.size_of(ty_id) == 0 {
                    None
                } else {
                    Some(self.emit_alloca(ty_id, self.ast.exprs[expr_id.0].span))
                };
                self.loops.push(LoopCtx { cont: body_block, exit: out_block, result: result_id });
                self.goto(body_block);
                let _ = self.lower_value(*body);
                self.close(Terminator::Br(body_block));
                self.loops.pop();
                self.goto(out_block);
                self.join_value(result_id, ty_id, self.ast.exprs[expr_id.0].span)
            }
            ExprKind::Break(break_expr) => {
                let (exit, result) = {
                    let ctx = self.loops.last().expect("必然在循环体内");
                    (ctx.exit, ctx.result)
                };
                if let Some(break_expr) = break_expr {
                    match result {
                        Some(slot) => self.lower_into(*break_expr, slot),
                        None => { self.lower_value(*break_expr); }
                    }
                }
                self.close(Terminator::Br(exit));
                None
            }
            ExprKind::Continue => {
                let cont = self.loops.last().expect("必然在循环体内").cont;
                self.close(Terminator::Br(cont));
                None
            }
            ExprKind::Return(return_expr) => {
                let func_id = self.cur_func.unwrap();
                let ret_id = if let Some(return_expr) = return_expr {
                    let ty_id = self.tables.exprs[return_expr.0].ty_id.unwrap();
                    if is_aggregate(&self.module.tys, ty_id) {
                        self.lower_into(*return_expr, self.module.param(func_id, 0));
                        None
                    } else {
                        self.lower_value(*return_expr)
                    }
                } else {
                    None
                };
                let need_value = matches!(
                    self.module.funcs[func_id.0].ret,
                    IrTy::I1 | IrTy::I32 | IrTy::Ptr(_)
                );
                match ret_id {
                    Some(value) => self.close(Terminator::Ret(Some(value))),
                    None if need_value => self.close(Terminator::Unreachable),
                    None => self.close(Terminator::Ret(None)),
                }
                None
            }
            ExprKind::Call { .. } => self.lower_call(expr_id, None),
            ExprKind::Method { .. } => self.lower_method(expr_id, None),
            _ => unreachable!("place 类与无址聚合在入口那一支就分走了"),
        }
    }
    fn lower_into(&mut self, expr_id: ExprId, dst: ValueId) {
        if self.is_homeless_agg(expr_id) {
            self.lower_agg_at(expr_id, dst);
        } else if let Some(value_id) = self.lower_value(expr_id) {
            self.copy_value(value_id, dst, self.ty_of(expr_id), self.ast.exprs[expr_id.0].span);
        }
    }
    fn lower_agg_at(&mut self, expr_id: ExprId, dst: ValueId) {
        match &self.ast.exprs[expr_id.0].kind {
            ExprKind::Struct { fields, .. } => {
                let ty_id = self.tables.exprs[expr_id.0].ty_id.unwrap();
                let TyKind::Struct(struct_id) = self.module.tys.kind_of(ty_id) else {
                    unreachable!("必然是struct");
                };
                
                let mut field_info = Vec::new();
                {
                    let struct_def = self.module.tys.struct_def(struct_id);
                    for field in fields {
                        let index = struct_def.fields.iter().position(|(name, _)| name == self.text(field.name.span)).unwrap();
                        field_info.push((index, struct_def.fields[index].1));
                    }
                }
                for i in 0..fields.len() {
                    let field = &fields[i];
                    let index = field_info[i].0;
                    let dst = self.emit_value(
                        InstKind::Gep {
                            pointee: ty_id,
                            base: dst,
                            steps: vec![GepIndex::Const(0), GepIndex::Const(index as i32)]
                        },
                        IrTy::Ptr(field_info[i].1),
                        self.ast.exprs[expr_id.0].span
                    );
                    self.lower_into(field.value, dst);
                }
            }
            ExprKind::Array(exprs) => {
                let ty_id = self.tables.exprs[expr_id.0].ty_id.unwrap();
                let TyKind::Array { elem, ..} = self.module.tys.kind_of(ty_id) else {
                    unreachable!();
                };
                for i in 0..exprs.len() {
                    let expr = exprs[i];
                    let dst = self.emit_value(
                        InstKind::Gep {
                            pointee: ty_id,
                            base: dst,
                            steps: vec![GepIndex::Const(0), GepIndex::Const(i as i32)]
                        },
                        IrTy::Ptr(elem),
                        self.ast.exprs[expr_id.0].span
                    );
                    self.lower_into(expr, dst);
                }
            }
            ExprKind::ArrayRepeat { elem, .. } => {
                let ty_id = self.tables.exprs[expr_id.0].ty_id.unwrap();
                let TyKind::Array { elem: elem_ty, len } = self.module.tys.kind_of(ty_id) else {
                    unreachable!();
                };
                let Some(value_id) = self.lower_value(*elem) else {
                    return;
                };
                for i in 0..len {
                    let dst = self.emit_value(
                        InstKind::Gep {
                            pointee: ty_id,
                            base: dst,
                            steps: vec![GepIndex::Const(0), GepIndex::Const(i as i32)]
                        },
                        IrTy::Ptr(elem_ty),
                        self.ast.exprs[expr_id.0].span
                    );
                    self.copy_value(value_id, dst, elem_ty, self.ast.exprs
                    [expr_id.0].span);
                }
            }
            ExprKind::Call { .. } => {
                self.lower_call(expr_id, Some(dst));
            }
            ExprKind::Method { .. } => {
                self.lower_method(expr_id, Some(dst));
            }
            _ => unreachable!("聚合的无址表达式只有 struct / 数组 / 调用"),
        }
    }
    fn lower_call(&mut self, expr_id: ExprId, dst: Option<ValueId>) -> Option<ValueId> {
        let (callee, args) = match &self.ast.exprs[expr_id.0].kind {
            ExprKind::Call { callee, args } => (*callee, args.clone()),
            _ => unreachable!("lower_call 只接 Call"),
        };
        let sym = self.tables.exprs[callee.0].res.expect("sema 已解析被调者");
        let args = self.lower_args(&args)?;
        let span = self.ast.exprs[expr_id.0].span;
        match sym {
            ValueSym::Fn(item_id) => self.lower_fn_call(item_id, args, dst, span),
            ValueSym::Builtin(builtin) => self.lower_builtin_call(builtin, args, dst, span),
            _ => unreachable!("被调者只可能是函数或内建"),
        }
    }
    fn lower_recv(&mut self, recv: ExprId, base: TyId) -> Option<ValueId> {
        if self.tables.exprs[recv.0].diverges {
            self.lower_value(recv);
            return None;
        }
        if self.tables.exprs[recv.0].ty_id.unwrap() == base {
            Some(self.lower_place(recv))
        } else {
            let mut value_id = self.lower_value(recv)?;
            let IrTy::Ptr(mut ty_id) = self.module.values[value_id.0].ty else {
                unreachable!("接收者一定以地址表示")
            };
            while ty_id != base {
                value_id = self.emit_value(
                    InstKind::Load(value_id),
                    IrTy::of(&self.module.tys, ty_id),
                    self.ast.exprs[recv.0].span
                );
                ty_id = match self.module.tys.kind_of(ty_id) {
                    TyKind::Boxed(inner) | TyKind::Ref { inner, ..} => inner,
                    _ => { unreachable!("应该可以解引用到需要的base") }
                };
            }
            Some(value_id)
        }
    }
    fn lower_args(&mut self, args: &[ExprId]) -> Option<Vec<ValueId>> {
        let mut values = Vec::with_capacity(args.len());
        for &arg in args {
            if self.module.tys.size_of(self.ty_of(arg)) == 0 {
                continue;
            }
            values.push(self.lower_value(arg)?);
        }
        Some(values)
    }
    fn lower_fn_call(
        &mut self,
        item_id: ItemId,
        args: Vec<ValueId>,
        dst: Option<ValueId>,
        span: Span,
    ) -> Option<ValueId> {
        let func = self.decls[&item_id];
        let ret_ty = self.tables.fn_sig[&item_id].ret;
        if is_aggregate(&self.module.tys, ret_ty) {
            let dst = dst.expect("聚合返回必须有落点");
            let mut all = Vec::with_capacity(args.len() + 1);
            all.push(dst);
            all.extend(args);
            self.emit_void(InstKind::Call { callee: func, args: all }, span);
            Some(dst)
        } else if matches!(self.module.tys.kind_of(ret_ty), TyKind::Unit | TyKind::Never) {
            self.emit_void(InstKind::Call { callee: func, args }, span);
            None
        } else {
            let ir_ret = IrTy::of(&self.module.tys, ret_ty);
            Some(self.emit_value(InstKind::Call { callee: func, args }, ir_ret, span))
        }
    }
    fn lower_builtin_call(
        &mut self,
        builtin: Builtin,
        args: Vec<ValueId>,
        dst: Option<ValueId>,
        span: Span,
    ) -> Option<ValueId> {
        let block = self.cur(span);
        let func = self.cur_func.unwrap();
        let (next, value) = self.helpers.call(self.module, func, block, builtin, &args, dst, span);
        self.goto(next);
        value
    }

    fn lower_method(&mut self, expr_id: ExprId, dst: Option<ValueId>) -> Option<ValueId> {
        let (recv, args) = match &self.ast.exprs[expr_id.0].kind {
            ExprKind::Method { recv, args, .. } => (*recv, args.clone()),
            _ => unreachable!("lower_method 只接 Method"),
        };
        let sym = self.tables.exprs[expr_id.0].res.expect("sema 已解析方法");
        let recv_ty = match sym {
            ValueSym::Fn(item_id) => self.tables.fn_sig[&item_id].recv.unwrap().ty,
            ValueSym::Builtin(builtin) => builtin.sig(&mut self.module.tys).recv.unwrap().ty,
            _ => unreachable!("方法只可能解析到函数或内建"),
        };
        let base = match self.module.tys.kind_of(recv_ty) {
            TyKind::Ref { inner, .. } => inner,
            _ => recv_ty,
        };
        let mut values = vec![self.lower_recv(recv, base)?];
        values.extend(self.lower_args(&args)?);
        let span = self.ast.exprs[expr_id.0].span;
        match sym {
            ValueSym::Fn(item_id) => self.lower_fn_call(item_id, values, dst, span),
            ValueSym::Builtin(builtin) => self.lower_builtin_call(builtin, values, dst, span),
            _ => unreachable!("方法只可能解析到函数或内建"),
        }
    }
    
    fn lower_stmt(&mut self, stmt_id: StmtId) {
        match &self.ast.stmts[stmt_id.0].kind {
            StmtKind::Let { binding, init, .. } => {
                let ty_id = self.tables.let_tys[stmt_id.0].unwrap();
                if self.module.tys.size_of(ty_id) == 0 {
                    self.lower_value(*init); 
                } else {
                    let slot = self.emit_alloca(ty_id, binding.span);
                    self.vars.insert(BindingId::Let(stmt_id), slot);
                    self.lower_into(*init, slot);
                }
            }
            StmtKind::Expr { expr, .. } => {
                self.lower_value(*expr);
            }
            _ => {}
        }
    }

    fn bind_param(&mut self, binding: BindingId, index: usize, ty_id: TyId, span: Span) {
        if self.module.tys.size_of(ty_id) == 0 {
            return;
        }
        let param = self.module.param(self.cur_func.unwrap(), index);
        let slot = self.emit_alloca(ty_id, span);
        if is_aggregate(&self.module.tys, ty_id) {
            self.emit_void(
                InstKind::Memcpy {
                    dst: slot,
                    src: param,
                    len: MemLen::Const(self.module.tys.size_of(ty_id)),
                },
                span,
            );
        } else {
            self.emit_void(InstKind::Store { ptr: slot, value: param }, span);
        }
        self.vars.insert(binding, slot);
    }
    fn lower_func(&mut self, item_id: ItemId) {
        let func_id = self.decls[&item_id];
        let sig = self.tables.fn_sig[&item_id].clone();
        let span = self.ast.items[item_id.0].span;
        let ItemKind::Fn { body, .. } = self.ast.items[item_id.0].kind else {
            unreachable!();
        };
        self.cur_func = Some(func_id);
        self.cur_block = Some(self.entry());
        self.vars.clear();
        self.loops.clear();
        let ret_ty = sig.ret;
        let mut index = if self.module.funcs[func_id.0].sret.is_some() { 1 } else { 0 };
        if let Some(recv) = sig.recv {
            self.bind_param(BindingId::Recv(item_id), index, recv.ty, span);
            index += 1;
        }
        for (i, param) in sig.params.iter().enumerate() {
            self.bind_param(BindingId::Param { item_id, index: i }, index, param.ty, span);
            index += 1;
        }
        if is_aggregate(&self.module.tys, ret_ty) {
            self.lower_into(body, self.module.param(func_id, 0));
            self.close(Terminator::Ret(None));
        } else {
            let value = self.lower_value(body);
            match self.module.tys.kind_of(ret_ty) {
                TyKind::Unit => self.close(Terminator::Ret(None)),
                TyKind::Never => self.close(Terminator::Unreachable),
                _ => match value {
                    Some(value) => self.close(Terminator::Ret(Some(value))),
                    None => self.close(Terminator::Unreachable),
                },
            }
        }
    }
    /// 发 C 入口：`i32 @main() { call void @__rx.main(); ret i32 0 }`。
    fn wrap_c_main(&mut self) {
        let Some((main_fn, span)) = self.main_func else {
            return;
        };
        let wrapper = self.module.begin_raw_fn(
            "@main".to_string(),
            IrTy::I32,
            None,
            &[],
            Linkage::External,
            span,
        );
        let entry = self.module.funcs[wrapper.0].blocks[0];
        self.module.emit_void(
            entry,
            InstKind::Call { callee: main_fn, args: Vec::new() },
            span,
        );
        let zero = self.module.const_int(0, IrTy::I32);
        self.module.finish_block(entry, Terminator::Ret(Some(zero)));
    }
    fn lower_crate(&mut self) {
        self.decl_func();
        for item_id in &self.ast.root {
            match &self.ast.items[item_id.0].kind {
                ItemKind::Fn { .. } => {
                    self.lower_func(*item_id);
                }
                ItemKind::Impl { items, .. } => {
                    for item_id in items {
                        if let ItemKind::Fn { .. } = self.ast.items[item_id.0].kind {
                            self.lower_func(*item_id);
                        }
                    }
                }
                ItemKind::Const { .. } => {
                    // 使用点自行物化常量
                }
                ItemKind::Struct { .. } => {
                    //不需要单独处理
                }
            }
        }
    }
}


fn assign_bin_op(op: &AssignOp) -> ast::BinOp {
    match op {
        AssignOp::AddAssign => ast::BinOp::Add,
        AssignOp::SubAssign => ast::BinOp::Sub,
        AssignOp::MulAssign => ast::BinOp::Mul,
        AssignOp::DivAssign => ast::BinOp::Div,
        AssignOp::RemAssign => ast::BinOp::Rem,
        AssignOp::BitAndAssign => ast::BinOp::BitAnd,
        AssignOp::BitOrAssign => ast::BinOp::BitOr,
        AssignOp::BitXorAssign => ast::BinOp::BitXor,
        AssignOp::ShlAssign => ast::BinOp::Shl,
        AssignOp::ShrAssign => ast::BinOp::Shr,
        AssignOp::Assign => unreachable!("`=` 不是复合赋值"),
    }
}

pub fn program(ast: &Ast, src: &[u8], ck: Checked) -> Module {
    let tables = ck.tables;
    let mut module = Module::new(ck.tys);
    let mut ctx = LowerCtx::new(ast, src, &tables, &mut module);
    ctx.lower_crate();
    ctx.helpers.drain(ctx.module);
    ctx.wrap_c_main();
    module
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parser;
    use crate::sema;

    fn lower(src: &str) -> Module {
        let ast = parser::parse_crate(src.as_bytes()).unwrap();
        let checked = sema::check(&ast, src.as_bytes()).unwrap();
        program(&ast, src.as_bytes(), checked)
    }

    /// 指令序列（块 0）。`printer` 还没落地，这是唯一能看见 lowering 形状的窗口。
    fn entry_insts(module: &Module) -> Vec<&InstKind> {
        module.blocks[0].insts.iter().map(|i| &module.insts[i.0].kind).collect()
    }

    /// 槽全在块 0，而且 `begin_fn` 开的 entry 壳没有被丢掉：丢了它 `blocks.len()` 就是 2，
    /// `let` 的 alloca 会落在一个没有终结指令、因而谁也进不去的孤儿块里。
    #[test]
    fn slots_land_in_the_entry_block() {
        let module = lower("fn main() { let x = 1 + 2; let y = x; }");
        assert_eq!(module.funcs[0].blocks.len(), 1);
        let insts = entry_insts(&module);
        assert_eq!(insts.len(), 6); // alloca x / add / store x / alloca y / load / store y
        assert!(matches!(insts[0], InstKind::Alloca(_)));
        assert!(matches!(insts[3], InstKind::Alloca(_)));
        assert!(matches!(insts[4], InstKind::Load(_)));
    }

    /// `&place` 是零指令：本层只把那个 place 的地址交出去，不许顺手 `load` 一下。
    #[test]
    fn ref_is_zero_instructions() {
        let module = lower("fn main() { let x = 1; let r = &x; }");
        let insts = entry_insts(&module);
        assert_eq!(insts.len(), 4); // alloca x / store x / alloca r / store r
        assert!(!insts.iter().any(|inst| matches!(inst, InstKind::Load(_))));
    }

    /// 赋值的次序：右值 → 目的地地址 → 存 / 读改写（`operator-expr.md` §Evaluation order）。
    #[test]
    fn assign_stores_and_compound_assign_reads_first() {
        // `=` 不读目的地：alloca / store(1) / store(2)
        let module = lower("fn main() { let mut x = 1; x = 2; }");
        let insts = entry_insts(&module);
        assert_eq!(insts.len(), 3);
        assert!(!insts.iter().any(|inst| matches!(inst, InstKind::Load(_))));

        // 复合赋值读改写：alloca / store(1) / load / binary / store
        let module = lower("fn main() { let mut x = 1; x += 2; }");
        let insts = entry_insts(&module);
        assert_eq!(insts.len(), 5);
        assert!(matches!(insts[2], InstKind::Load(_)));
        assert!(matches!(insts[3], InstKind::Binary { .. }));
        assert!(matches!(insts[4], InstKind::Store { .. }));
    }

    /// sret 固定占 `params[0]`；`Return` 已经按 `param(0)` 写返回槽。
    #[test]
    fn sret_is_param_zero() {
        let module = lower("struct P { x: i32 } fn f() -> P { P { x: 1 } } fn main() {}");
        let f = module
            .funcs
            .iter()
            .find(|f| f.name == "@__rx.f")
            .expect("f 存在");
        assert_eq!(f.ret, IrTy::Void);
        let sret_ty = f.sret.expect("聚合返回必须带 sret");
        assert!(matches!(module.tys.kind_of(sret_ty), TyKind::Struct(_)));
        assert_eq!(f.params.len(), 1);
        assert_eq!(module.values[f.params[0].0].ty, IrTy::Ptr(sret_ty));
        assert!(matches!(&f.linkage, crate::ir::Linkage::Internal));
    }

    /// printer 的类型定义表：struct 按值依赖后序登记；`&T` / `Box<T>` 只写 `ptr`，不展开。
    #[test]
    fn struct_tys_are_registered_post_order() {
        let module = lower(
            "struct Inner { x: i32 }
             struct Outer { i: Inner, r: &Inner }
             fn main() { let a = Inner { x: 1 }; let b = Inner { x: 2 }; let o = Outer { i: a, r: &b }; }",
        );
        let names: Vec<&str> = module.struct_tys.iter()
            .map(|s| module.tys.struct_def(*s).name.as_str())
            .collect();
        assert_eq!(names, vec!["Inner", "Outer"]);
    }

    /// `if` 的三条边：entry 条件跳、两个分支各回 join，结果槽在 join 里读出来。
    #[test]
    fn if_branches_join_and_the_slot_is_loaded_there() {
        let module = lower("fn main() { let x = if true { 1 } else { 2 }; }");
        let main = func(&module, "@__rx.main");
        assert_eq!(main.blocks.len(), 4); // entry / then / else / join
        let join = main.blocks[3];
        assert!(matches!(
            module.blocks[main.blocks[0].0].terminator,
            Terminator::CondBr { .. }
        ));
        for branch in [main.blocks[1], main.blocks[2]] {
            assert!(matches!(
                module.blocks[branch.0].terminator,
                Terminator::Br(b) if b == join
            ));
        }
        assert!(module.blocks[join.0]
            .insts
            .iter()
            .any(|i| matches!(module.insts[i.0].kind, InstKind::Load(_))));
    }

    /// 无 `else` 时假边直接落到 join，不经过一个空的 else 块。
    #[test]
    fn if_without_else_sends_the_false_edge_to_join() {
        let module = lower("fn main() { let mut x = 0; if true { x = 1; } }");
        let main = func(&module, "@__rx.main");
        assert_eq!(main.blocks.len(), 3); // entry / then / join
        let (then_block, join) = (main.blocks[1], main.blocks[2]);
        assert!(matches!(
            module.blocks[main.blocks[0].0].terminator,
            Terminator::CondBr { then_branch, else_branch, .. }
                if then_branch == then_block && else_branch == join
        ));
        assert!(matches!(
            module.blocks[then_block.0].terminator,
            Terminator::Br(b) if b == join
        ));
    }

    /// `while` 的回边回到条件块，出口块只被条件的不成立边指向。
    #[test]
    fn while_condition_is_reentered_by_the_back_edge() {
        let module = lower("fn main() { let mut i = 0; while i < 3 { i += 1; } }");
        let main = func(&module, "@__rx.main");
        assert_eq!(main.blocks.len(), 4); // entry / cond / body / out
        let (cond, body, out) = (main.blocks[1], main.blocks[2], main.blocks[3]);
        assert!(matches!(
            module.blocks[main.blocks[0].0].terminator,
            Terminator::Br(b) if b == cond
        ));
        assert!(matches!(
            module.blocks[cond.0].terminator,
            Terminator::CondBr { then_branch, else_branch, .. }
                if then_branch == body && else_branch == out
        ));
        assert!(matches!(
            module.blocks[body.0].terminator,
            Terminator::Br(b) if b == cond
        ));
    }

    /// `break` 带的值得先写进 loop 的结果槽，再跳出口；出口里再读出来。
    #[test]
    fn loop_break_stores_before_jumping() {
        let module = lower("fn main() { let x = loop { break 1; }; }");
        let main = func(&module, "@__rx.main");
        assert_eq!(main.blocks.len(), 3); // entry / body / out
        let (body, out) = (main.blocks[1], main.blocks[2]);
        assert!(matches!(
            module.blocks[body.0].terminator,
            Terminator::Br(b) if b == out
        ));
        let first_in_body = module.blocks[body.0].insts[0];
        assert!(matches!(module.insts[first_in_body.0].kind, InstKind::Store { .. }));
        let first_in_out = module.blocks[out.0].insts[0];
        assert!(matches!(module.insts[first_in_out.0].kind, InstKind::Load(_)));
    }

    /// 形参先落进 entry 的槽；`return` 封掉当前块后，尾表达式在 join 里收尾。
    #[test]
    fn params_get_slots_and_return_seals_its_block() {
        let module = lower("fn f(x: i32) -> i32 { if x > 0 { return 1; } 2 } fn main() {}");
        let f = func(&module, "@__rx.f");
        assert_eq!(f.blocks.len(), 3); // entry / then / join
        let alloca = f.blocks[0];
        assert!(matches!(
            module.insts[module.blocks[alloca.0].insts[0].0].kind,
            InstKind::Alloca(_)
        ));
        let then_block = f.blocks[1];
        assert!(matches!(
            module.blocks[then_block.0].terminator,
            Terminator::Ret(Some(_))
        ));
        let join = f.blocks[2];
        assert!(matches!(
            module.blocks[join.0].terminator,
            Terminator::Ret(Some(_))
        ));
    }

    /// `Zero` 不挂指针；空指针专门用 `Null`。
    #[test]
    fn null_is_a_pointer_constant() {
        let mut module = lower("fn main() {}");
        let unit = module.tys.intern(TyKind::Unit);
        let value = module.const_null(IrTy::Ptr(unit));
        assert_eq!(module.values[value.0].ty, IrTy::Ptr(unit));
        let ValueKind::Const(cid) = &module.values[value.0].kind else {
            panic!("Null 应当是个常量");
        };
        assert!(matches!(&module.consts[cid.0].kind, ConstKind::Null));
    }

    /// `&&i32 → &i32`：sema 记住源类型，lowering 正好补一条 `Load`。
    #[test]
    fn ref_to_inner_carries_the_source_type_and_loads_one_layer() {
        let src = "fn main() { let x = 1; let r = &x; let rr = &r; let y: &i32 = rr; }";
        let ast = parser::parse_crate(src.as_bytes()).unwrap();
        let mut checked = sema::check(&ast, src.as_bytes()).unwrap();
        let ItemKind::Fn { body, .. } = &ast.items[ast.root[0].0].kind else {
            panic!("main 应当是函数");
        };
        let ExprKind::Block { stmts } = &ast.exprs[body.0].kind else {
            panic!("函数体应当是块");
        };
        let StmtKind::Let { init, .. } = &ast.stmts[stmts.last().unwrap().0].kind else {
            panic!("最后一条应当是 let");
        };
        let coercion = checked.tables.exprs[init.0].coercion;
        let i32_ty = checked.tys.intern(TyKind::I32);
        let r_i32 = checked.tys.intern(TyKind::Ref { mutable: false, inner: i32_ty });
        let rr_i32 = checked.tys.intern(TyKind::Ref { mutable: false, inner: r_i32 });
        assert_eq!(coercion, Some(Coercion::RefToInner { from: rr_i32 }));

        let module = lower(src);
        let loads = entry_insts(&module)
            .iter()
            .filter(|inst| matches!(inst, InstKind::Load(_)))
            .count();
        assert_eq!(loads, 2, "读取 rr 一次 + 转换再解一层");
    }

    fn func<'a>(module: &'a Module, name: &str) -> &'a crate::ir::Function {
        module
            .funcs
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("缺少 {name}"))
    }

    /// 运行时包装惰性生成：用到的才出现，重复用只出现一次；`@main` 包住 `@__rx.main`。
    #[test]
    fn io_wrappers_are_lazy_and_unique() {
        let module = lower("fn main() { println_i32(1); println_i32(2); }");
        assert_eq!(
            module.funcs.iter().filter(|f| f.name == "@println_i32").count(),
            1
        );
        assert!(module.funcs.iter().any(|f| f.name == "@main"));
        assert!(!module.funcs.iter().any(|f| f.name == "@print_i32"));
        assert!(!module.funcs.iter().any(|f| f.name == "@get_i32"));
    }

    #[test]
    fn box_new_allocates_and_stores() {
        let module = lower("fn main() { let b = Box::<i32>::new(1); }");
        assert!(module.funcs.iter().any(|f| f.name == "@__rx_alloc"));
        assert!(module
            .insts
            .iter()
            .any(|i| matches!(&i.kind, InstKind::Store { .. })));
    }

    /// `Vec::new` 只清头（data/len/cap），不许碰分配器。
    #[test]
    fn vec_new_zeroes_header_without_allocating() {
        let module = lower("fn main() { let v = Vec::<i32>::new(); }");
        assert!(!module.funcs.iter().any(|f| f.name == "@__rx_alloc"));
        let main = func(&module, "@__rx.main");
        let entry = main.blocks[0];
        let stores = module.blocks[entry.0]
            .insts
            .iter()
            .filter(|i| matches!(&module.insts[i.0].kind, InstKind::Store { .. }))
            .count();
        assert_eq!(stores, 3);
    }

    #[test]
    fn vec_push_helper_has_growth_and_a_back_edge() {
        let module = lower("fn main() { let mut v = Vec::<i32>::new(); v.push(1); }");
        let push = func(&module, "@__rx.__h.vec.push.i32");
        assert!(module.funcs.iter().any(|f| f.name == "@__rx_alloc"));
        assert!(push
            .blocks
            .iter()
            .any(|b| matches!(&module.blocks[b.0].terminator, Terminator::CondBr { .. })));
        assert!(push.blocks.iter().any(|b| module.blocks[b.0]
            .insts
            .iter()
            .any(|i| matches!(&module.insts[i.0].kind, InstKind::Memcpy { .. }))));
    }

    #[test]
    fn vec_remove_helper_shifts_with_a_loop() {
        let module = lower("fn main() { let mut v = Vec::<i32>::new(); let x = v.remove(0); }");
        let remove = func(&module, "@__rx.__h.vec.remove.i32");
        assert!(remove
            .blocks
            .iter()
            .any(|b| matches!(&module.blocks[b.0].terminator, Terminator::Br(_))));
    }

    /// 递归类型：壳先入 map，`Node` 与 `Vec.Node` 两个 helper 互相调用也能终止。
    #[test]
    fn recursive_clone_terminates_and_cross_calls() {
        let module = lower(
            "#[derive(Clone)] struct Node { next: Vec<Node> } \
             fn main() { let n = Node { next: Vec::<Node>::new() }; let m = n.clone(); }",
        );
        let node = func(&module, "@__rx.__h.clone.Node");
        func(&module, "@__rx.__h.clone.Vec.Node");
        assert!(node.blocks.iter().any(|b| module.blocks[b.0]
            .insts
            .iter()
            .any(|i| matches!(&module.insts[i.0].kind, InstKind::Call { .. }))));
    }

    /// 实参发散：整条调用跳过，不留 `call`。
    #[test]
    fn diverging_argument_skips_the_call() {
        let module = lower("fn g(x: i32) -> i32 { x } fn f() -> i32 { g(return 1); 0 } fn main() {}");
        let f = func(&module, "@__rx.f");
        assert!(f.blocks.iter().all(|b| module.blocks[b.0]
            .insts
            .iter()
            .all(|i| !matches!(module.insts[i.0].kind, InstKind::Call { .. }))));
    }

    /// 右值发散：`let` 的那次 `store` 照发，赋值那次不写。
    #[test]
    fn diverging_assignment_skips_the_store() {
        let module = lower("fn f() -> i32 { let mut x = 0; x = return 1; } fn main() {}");
        let f = func(&module, "@__rx.f");
        let stores = f
            .blocks
            .iter()
            .flat_map(|b| &module.blocks[b.0].insts)
            .filter(|i| matches!(module.insts[i.0].kind, InstKind::Store { .. }))
            .count();
        assert_eq!(stores, 1);
    }

    /// 发散接收者的字段访问：基座换成占位地址，不碰 `lower_base` 的 `expect`。
    #[test]
    fn diverging_field_base_uses_a_placeholder() {
        let module = lower(
            "struct S { f: i32 } fn make(x: i32) -> S { S { f: x } } \
             fn f() -> i32 { make(return 1).f } fn main() {}",
        );
        let f = func(&module, "@__rx.f");
        assert!(f.blocks.iter().all(|b| module.blocks[b.0]
            .insts
            .iter()
            .all(|i| !matches!(module.insts[i.0].kind, InstKind::Call { .. }))));
    }

    /// 初值发散：`[expr; n]` 一个槽也不写。
    #[test]
    fn diverging_array_repeat_writes_nothing() {
        let module = lower("fn g(x: i32) -> i32 { x } fn f() -> i32 { let a = [g(return 1); 1]; 0 } fn main() {}");
        let f = func(&module, "@__rx.f");
        let stores = f
            .blocks
            .iter()
            .flat_map(|b| &module.blocks[b.0].insts)
            .filter(|i| matches!(module.insts[i.0].kind, InstKind::Store { .. }))
            .count();
        assert_eq!(stores, 0);
        let _ = lower("fn f() { let a = [return; 1]; } fn main() {}");
    }

    /// 短路右支发散：不写槽，但 join 仍从槽里读（左支已经写过）。
    #[test]
    fn diverging_short_circuit_rhs_keeps_the_join_load() {
        let module = lower("fn h(x: bool) -> bool { x } fn f() -> bool { true && h(return true) } fn main() {}");
        let f = func(&module, "@__rx.f");
        assert!(f.blocks.iter().any(|b| module.blocks[b.0]
            .insts
            .iter()
            .any(|i| matches!(module.insts[i.0].kind, InstKind::Load(_)))));
    }

    /// 结构相等逐字段比较，不走 `Memcpy`（padding 未初始化时会误判）。
    #[test]
    fn derived_eq_uses_a_helper_not_memcmp() {
        let module = lower(
            "#[derive(PartialEq)] struct P { a: i32, b: bool } \
             fn main() { let x = P { a: 1, b: true }; let y = P { a: 1, b: true }; let z = x == y; }",
        );
        let eq = func(&module, "@__rx.__h.eq.P");
        assert!(eq.blocks.iter().any(|b| module.blocks[b.0]
            .insts
            .iter()
            .any(|i| matches!(&module.insts[i.0].kind, InstKind::Cmp { .. }))));
        assert!(eq.blocks.iter().all(|b| module.blocks[b.0]
            .insts
            .iter()
            .all(|i| !matches!(&module.insts[i.0].kind, InstKind::Memcpy { .. }))));
    }
}
