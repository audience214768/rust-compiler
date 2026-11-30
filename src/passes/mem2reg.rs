use crate::ir::{
    Const, ConstId, ConstKind, FuncId, InstId, InstKind, Instruction, IrTy, Module, Value, ValueId,
    ValueKind,
};
use crate::sema::tables::TyId;

use super::cfg::Cfg;
use super::dom::Dominators;

#[derive(Copy, Clone, Debug)]
pub enum Site {
    Inst { block: usize, inst_id: InstId },
    Term(usize),
}

#[derive(Copy, Clone, Debug)]
pub struct Use {
    pub site: Site,
    pub operand: u32,
}

pub type UseMap = Vec<Vec<Use>>;

#[derive(Copy, Clone, Debug)]
pub struct Phi {
    pub alloca: ValueId,
    pub result: ValueId,
    pub inst: InstId,
}

pub fn run(module: &mut Module, func_id: FuncId) {
    if module.funcs[func_id.0].blocks.is_empty() {
        return;
    }
    let cfg = Cfg::build(module, func_id);
    cfg.remove_unreachable(module, func_id);
    let cfg = Cfg::build(module, func_id);
    let uses = build_uses(module, &cfg);
    let promotable = promotable_allocas(module, &cfg, &uses);
    if promotable.is_empty() {
        return;
    }

    let dom = Dominators::compute(&cfg);
    let phis = place_phis(module, &cfg, &dom, &uses, &promotable);
    let mut promoted = vec![false; module.values.len()];
    for &(alloca, _) in &promotable {
        promoted[alloca.0] = true;
    }
    let mut name_stack = vec![Vec::new(); module.values.len()];
    rename(module, &cfg, &dom, &phis, &promoted, &uses, 0, &mut name_stack);

    for &(alloca, _) in &promotable {
        let inst = match &module.values[alloca.0].kind {
            ValueKind::Inst(inst) => *inst,
            _ => unreachable!("alloca 的值由指令定义"),
        };
        module.insts[inst.0].kind = InstKind::Nop;
        module.insts[inst.0].result = None;
    }
}

fn build_uses(module: &Module, cfg: &Cfg) -> UseMap {
    let mut uses: UseMap = vec![Vec::new(); module.values.len()];
    for (block, &block_id) in cfg.blocks.iter().enumerate() {
        for inst_id in &module.blocks[block_id.0].insts {
            for (index, &value_id) in module.insts[inst_id.0].kind.operands().iter().enumerate() {
                uses[value_id.0].push(Use {
                    site: Site::Inst { block, inst_id: *inst_id },
                    operand: index as u32,
                });
            }
        }
        for (index, &value_id) in module.blocks[block_id.0].terminator.operands().iter().enumerate() {
            uses[value_id.0].push(Use { site: Site::Term(block), operand: index as u32 });
        }
    }
    uses
}

fn promotable_allocas(m: &Module, cfg: &Cfg, uses: &UseMap) -> Vec<(ValueId, TyId)> {
    let mut out = Vec::new();
    for &block_id in &cfg.blocks {
        for inst_id in &m.blocks[block_id.0].insts {
            if let InstKind::Alloca(ty) = &m.insts[inst_id.0].kind {
                let alloca = m.insts[inst_id.0].result.expect("Alloca 有结果");
                if is_promotable(m, uses, alloca, *ty) {
                    out.push((alloca, *ty));
                }
            }
        }
    }
    out
}

fn is_promotable(module: &Module, uses: &UseMap, alloca: ValueId, ty: TyId) -> bool {
    if !matches!(IrTy::of(&module.tys, ty), IrTy::I1 | IrTy::I32 | IrTy::Ptr(_)) {
        return false;
    }
    for use_info in &uses[alloca.0] {
        match use_info.site {
            Site::Inst { inst_id, .. } => {
                if use_info.operand != 0
                    || !matches!(&module.insts[inst_id.0].kind, InstKind::Load(_) | InstKind::Store { .. })
                {
                    return false;
                }
            }
            Site::Term(_) => return false,
        }
    }
    true
}

fn place_phis(
    module: &mut Module,
    cfg: &Cfg,
    dom: &Dominators,
    uses: &UseMap,
    promotable: &[(ValueId, TyId)],
) -> Vec<Vec<Phi>> {
    let mut phis = vec![Vec::new(); cfg.blocks.len()];
    let df = dom.frontier(cfg);
    for &(alloca, ty) in promotable {
        let mut worklist = Vec::new();
        for use_info in &uses[alloca.0] {
            let Site::Inst { block, inst_id } = use_info.site else { continue; };
            if matches!(&module.insts[inst_id.0].kind, InstKind::Store { .. }) {
                worklist.push(block);
            }
        }

        let mut has_phi = vec![false; cfg.blocks.len()];
        while let Some(block) = worklist.pop() {
            for &df_block in &df[block] {
                if has_phi[df_block] {
                    continue;
                }
                has_phi[df_block] = true;
                let inst = InstId(module.insts.len());
                let result = ValueId(module.values.len());
                module.values.push(Value {
                    kind: ValueKind::Inst(inst),
                    ty: IrTy::of(&module.tys, ty),
                });
                module.insts.push(Instruction {
                    kind: InstKind::Phi { incomings: Vec::new() },
                    result: Some(result),
                    span: module.blocks[cfg.blocks[df_block].0].span,
                });
                module.blocks[cfg.blocks[df_block].0].insts.insert(0, inst);
                phis[df_block].push(Phi { alloca, result, inst });
                worklist.push(df_block);
            }
        }
    }
    phis
}

fn rename(
    module: &mut Module,
    cfg: &Cfg,
    dom: &Dominators,
    phis: &[Vec<Phi>],
    promoted: &[bool],
    uses: &UseMap,
    block: usize,
    name_stack: &mut [Vec<ValueId>],
) {
    let mut pushed = Vec::new();
    for phi in &phis[block] {
        name_stack[phi.alloca.0].push(phi.result);
        pushed.push(phi.alloca);
    }

    let block_id = cfg.blocks[block];
    for index in 0..module.blocks[block_id.0].insts.len() {
        let inst_id = module.blocks[block_id.0].insts[index];
        let kind = std::mem::replace(&mut module.insts[inst_id.0].kind, InstKind::Nop);
        match kind {
            InstKind::Load(ptr) if is_promoted(promoted, ptr) => {
                let old = module.insts[inst_id.0].result.expect("load 有结果");
                let value = match name_stack.get(ptr.0).and_then(|stack| stack.last()) {
                    Some(value) => *value,
                    None => {
                        let ty = module.values[old.0].ty;
                        zero_of(module, ty)
                    }
                };
                module.insts[inst_id.0].result = None;
                replace_all_uses(module, cfg, uses, old, value);
            }
            InstKind::Store { ptr, value } if is_promoted(promoted, ptr) => {
                name_stack[ptr.0].push(value);
                pushed.push(ptr);
            }
            other => module.insts[inst_id.0].kind = other,
        }
    }

    for &succ in &cfg.succ[block] {
        for phi in &phis[succ] {
            let value = match name_stack.get(phi.alloca.0).and_then(|stack| stack.last()) {
                Some(value) => *value,
                None => zero_of(module, module.values[phi.result.0].ty),
            };
            if let InstKind::Phi { incomings } = &mut module.insts[phi.inst.0].kind {
                incomings.push((value, block_id));
            } else {
                unreachable!("phi指令被覆盖");
            }
        }
    }

    for &child in &dom.children[block] {
        rename(module, cfg, dom, phis, promoted, uses, child, name_stack);
    }

    for alloca in pushed.into_iter().rev() {
        name_stack[alloca.0].pop();
    }
}

fn is_promoted(promoted: &[bool], value: ValueId) -> bool {
    promoted.get(value.0).copied().unwrap_or(false)
}

fn replace_all_uses(module: &mut Module, cfg: &Cfg, uses: &UseMap, old: ValueId, new: ValueId) {
    for use_info in &uses[old.0] {
        match use_info.site {
            Site::Inst { inst_id, .. } => {
                module.insts[inst_id.0].kind.set_operand(use_info.operand, new)
            }
            Site::Term(block) => {
                let block_id = cfg.blocks[block];
                module.blocks[block_id.0].terminator.set_operand(use_info.operand, new)
            }
        }
    }
}

fn zero_of(module: &mut Module, ty: IrTy) -> ValueId {
    let kind = match ty {
        IrTy::Ptr(_) => ConstKind::Null,
        IrTy::I1 | IrTy::I32 => ConstKind::Int(0),
        _ => ConstKind::Zero,
    };
    let const_id = ConstId(module.consts.len());
    module.consts.push(Const { kind, ty });
    let value_id = ValueId(module.values.len());
    module.values.push(Value { kind: ValueKind::Const(const_id), ty });
    value_id
}
