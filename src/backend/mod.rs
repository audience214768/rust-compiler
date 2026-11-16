//! 后端入口：IR → RV32IM/ILP32 汇编。
#![allow(dead_code)] // M1 骨架；后续里程碑逐项接上后删除。

pub mod abi;
pub mod emit;
pub mod frame;
pub mod mach;
pub mod phi;
pub mod regalloc;
pub mod select;

#[cfg(test)]
mod tests;

use crate::ir::{FuncId, Module};
use mach::MFunction;

/// 逐函数选择、消 phi、分配、定帧，最后整模块发射。
pub fn generate(m: &Module) -> String {
    let funcs: Vec<MFunction> = (0..m.funcs.len())
        .map(FuncId)
        .filter(|id| !m.funcs[id.0].blocks.is_empty())
        .map(|id| {
            let mut f = select::function(m, id);
            phi::run(&mut f);
            regalloc::run(&mut f);
            frame::finish(&mut f);
            f
        })
        .collect();
    emit::module(m, &funcs)
}
