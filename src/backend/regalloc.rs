//! 寄存器分配。M1 先做栈槽基线，M4 换成图着色。

use std::collections::{BTreeSet, HashMap};
use super::abi::{CALLEE_SAVED, SP, T6};
use super::mach::{AluOp, LoadOp, MFunction, MOp, PReg, Reg, RegRole, StoreOp, VReg};

/// 每个实际出现的 vreg 一个槽；use 前载入 t0/t1，def 经 t2 写回。
pub fn run(func: &mut MFunction) {
    let mut vregs = BTreeSet::new();
    let mut collect = |_: RegRole, reg: &mut Reg| {
        if let Reg::V(v) = *reg { vregs.insert(v.0); }
    };
    for block in &mut func.blocks {
        for op in &mut block.insts { op.for_each_reg_mut(&mut collect); }
        block.term.for_each_reg_mut(&mut collect);
    }
    func.frame.size = func.frame.size.next_multiple_of(4);
    for value in vregs {
        func.frame.spill.insert(VReg(value), func.frame.size);
        func.frame.size += 4;
    }
    for block in &mut func.blocks {
        for mut op in std::mem::take(&mut block.insts) {
            let (before, after) = rewrite(&func.frame.spill, |visit| op.for_each_reg_mut(visit));
            block.insts.extend(before);
            block.insts.push(op);
            block.insts.extend(after);
        }
        let (before, _) = rewrite(&func.frame.spill, |visit| block.term.for_each_reg_mut(visit));
        block.insts.extend(before);
    }
    let mut saved = BTreeSet::new();
    for op in func.blocks.iter().flat_map(|b| &b.insts) {
        op.for_each_use_def(|_| {}, |reg| {
            if let Reg::P(p) = reg {
                if CALLEE_SAVED.contains(&p) { saved.insert(p.0); }
            }
        });
    }
    func.frame.callee_saved = saved.into_iter().map(PReg).collect();
}

fn rewrite(
    spill: &HashMap<VReg, u32>,
    mut visit: impl FnMut(&mut dyn FnMut(RegRole, &mut Reg)),
) -> (Vec<MOp>, Vec<MOp>) {
    let (mut before, mut after) = (Vec::new(), Vec::new());
    let mut uses = HashMap::new();
    visit(&mut |role, reg| {
        let Reg::V(value) = *reg else { 
            return 
        };
        let physical = match role {
            RegRole::Use => {
                if !uses.contains_key(&value) {
                    let p = PReg(5 + uses.len());
                    access_slot(&mut before, p, spill[&value], true);
                    uses.insert(value, p);
                }
                uses[&value]
            }
            RegRole::Def => {
                let p = PReg(7);
                access_slot(&mut after, p, spill[&value], false);
                p
            }
        };
        *reg = Reg::P(physical);
    });
    (before, after)
}

fn access_slot(out: &mut Vec<MOp>, reg: PReg, offset: u32, load: bool) {
    let (base, off) = if offset <= 2047 {
        (Reg::P(SP), offset as i32)
    } else {
        out.push(MOp::Li { dst: Reg::P(T6), imm: offset as i32 });
        out.push(MOp::AluRR { op: AluOp::Add, rd: Reg::P(T6), rs1: Reg::P(SP), rs2: Reg::P(T6) });
        (Reg::P(T6), 0)
    };
    out.push(if load {
        MOp::Load { kind: LoadOp::Word, rd: Reg::P(reg), base, off }
    } else {
        MOp::Store { kind: StoreOp::Word, rs: Reg::P(reg), base, off }
    });
}
