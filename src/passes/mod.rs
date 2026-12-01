pub mod cfg;
pub mod dom;
pub mod mem2reg;
pub mod constant_folding;

use crate::ir::{FuncId, Module};

/// 中端优化入口：目前只跑 mem2reg。
pub fn optimize(module: &mut Module) {
    for i in 0..module.funcs.len() {
        mem2reg::run(module, FuncId(i));
    }
    constant_folding::run(module);
}
