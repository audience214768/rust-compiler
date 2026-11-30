//! 最终栈帧布局与栈访存偏移合法化。

use super::abi::{SP, T6};
use super::mach::{AluOp, MFunction, MOp, Reg};

pub fn finish(func: &mut MFunction) {
    func.frame.size = func.frame.size.next_multiple_of(16);
    for block in &mut func.blocks {
        let insts = std::mem::take(&mut block.insts);
        let mut out = Vec::with_capacity(insts.len());
        for mut op in insts {
            if let MOp::Load { base, off, .. } | MOp::Store { base, off, .. } = &mut op
                && *base == Reg::P(SP)
                && !(-2048..=2047).contains(off)
            {
                out.push(MOp::Li {
                    dst: Reg::P(T6),
                    imm: *off,
                });
                out.push(MOp::AluRR {
                    op: AluOp::Add,
                    rd: Reg::P(T6),
                    rs1: Reg::P(SP),
                    rs2: Reg::P(T6),
                });
                *base = Reg::P(T6);
                *off = 0;
            }
            out.push(op);
        }
        block.insts = out;
    }
}
