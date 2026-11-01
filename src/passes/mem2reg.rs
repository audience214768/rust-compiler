use crate::ir::{BlockId, FuncId, InstId, InstKind, IrTy, Module, ValueId};
use crate::sema::tables::TyId;

use super::cfg::Cfg;
use super::dom::Dominators;

#[derive(Copy, Clone, Debug)]
pub enum Site {
    Inst(InstId),
    Term(BlockId),
}

#[derive(Copy, Clone, Debug)]
pub struct Use {
    pub site: Site,
    pub operand: u32,
}

/// 按 `ValueId.0` 索引的稠密使用表；每个 pass 入口重建，插 φ 后只对旧值有效。
pub type UseMap = Vec<Vec<Use>>;

/// 一条待填的 φ：rename 走到 `block` 入口时把 `result` 压进 `alloca` 的栈。
pub struct Phi {
    pub alloca: ValueId,
    pub block: BlockId,
    pub result: ValueId,
    pub inst: InstId,
}

/// 一趟 mem2reg：删不可达块 → 使用表 → 选槽 → 支配树 → 放 φ → rename。
pub fn run(m: &mut Module, func_id: FuncId) {
    if m.funcs[func_id.0].blocks.is_empty() {
        return;
    }
    let cfg = Cfg::build(m, func_id);
    cfg.remove_unreachable(m, func_id);
    let cfg = Cfg::build(m, func_id);
    let uses = build_uses(m, func_id);
    let promotable = promotable_allocas(m, func_id, &uses);
    if promotable.is_empty() {
        return;
    }
    let dom = Dominators::compute(m, func_id, &cfg);
    let mut phis = place_phis(m, func_id, &cfg, &dom, &uses, &promotable);
    rename(m, func_id, &cfg, &dom, &uses, &promotable, &mut phis);
}

fn build_uses(m: &Module, func_id: FuncId) -> UseMap {
    let mut uses: UseMap = vec![Vec::new(); m.values.len()];
    for block_id in m.funcs[func_id.0].blocks.iter() {
        for inst_id in m.blocks[block_id.0].insts.iter() {
            for (index, &value_id) in m.insts[inst_id.0].kind.operands().iter().enumerate() {
                uses[value_id.0].push(Use { site: Site::Inst(*inst_id), operand: index as u32 });
            }
        }
        for (index, &value_id) in m.blocks[block_id.0].terminator.operands().iter().enumerate() {
            uses[value_id.0].push(Use { site: Site::Term(*block_id), operand: index as u32 });
        }
    }
    uses
}

fn promotable_allocas(m: &Module, func_id: FuncId, uses: &UseMap) -> Vec<(ValueId, TyId)> {
    let mut out = Vec::new();
    for block_id in m.funcs[func_id.0].blocks.iter() {
        for inst_id in m.blocks[block_id.0].insts.iter() {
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

/// 可提升 ⟺ `IrTy::of(ty)` 是 I1/I32/Ptr，且地址的每个使用点都是 load/store 的 ptr 槽。
fn is_promotable(module: &Module, uses: &UseMap, alloca: ValueId, ty: TyId) -> bool {
    if !matches!(IrTy::of(&module.tys, ty), IrTy::I1 | IrTy::I32 | IrTy::Ptr(_)) {
        return false;
    }
    for use_info in uses[alloca.0].iter() {
        match use_info.site {
            Site::Inst(inst_id) => {
                if !matches!(module.insts[inst_id.0].kind, InstKind::Load(_) | InstKind::Store { .. }) || use_info.operand != 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// 对每个可提升槽，在定义块的迭代 DF 上插 φ；返回待填清单。
fn place_phis(
    m: &mut Module,
    f: FuncId,
    cfg: &Cfg,
    dom: &Dominators,
    uses: &UseMap,
    promotable: &[(ValueId, TyId)],
) -> Vec<Phi> {
    todo!("φ 放置")
}

/// 沿支配树 DFS：每槽一个栈；改 load 使用点、填 φ 入边、把死指令打成 `Nop`（`result = None`）。
fn rename(
    m: &mut Module,
    f: FuncId,
    cfg: &Cfg,
    dom: &Dominators,
    uses: &UseMap,
    promotable: &[(ValueId, TyId)],
    phis: &mut [Phi],
) {
    todo!("rename")
}
