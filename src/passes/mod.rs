pub mod cfg;
pub mod dom;
pub mod mem2reg;
pub mod constant_folding;
pub mod local_memory;
pub mod dce;
pub mod func_inline;
pub mod tail_recursive;

use crate::ir::{FuncId, Module};

pub fn optimize(module: &mut Module) {
    for i in 0..module.funcs.len() {
        mem2reg::run(module, FuncId(i));
    }
    func_inline::run(module);
    tail_recursive::run(module);
    constant_folding::run(module);
    local_memory::run(module);
    dce::run(module);
}

