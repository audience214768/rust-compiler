pub mod cfg;
pub mod dom;
pub mod mem2reg;
pub mod constant_folding;
pub mod dce;

use crate::ir::{FuncId, Module};

pub fn optimize(module: &mut Module) {
    for i in 0..module.funcs.len() {
        mem2reg::run(module, FuncId(i));
    }
    constant_folding::run(module);
    dce::run(module);
}
