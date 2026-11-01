pub mod cfg;
pub mod dom;
pub mod mem2reg;

use crate::ir::{FuncId, Module};

/// 中端优化入口：目前只跑 mem2reg。
pub fn optimize(m: &mut Module) {
    for i in 0..m.funcs.len() {
        mem2reg::run(m, FuncId(i));
    }
}
