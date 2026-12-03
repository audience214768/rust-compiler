use crate::ir::{InstKind, Module, ValueKind};

pub fn run(module: &mut Module) {
    let mut worklist = Vec::new();
    let mut dead_inst = vec![true; module.insts.len()];
    for &block_id in module.funcs.iter().flat_map(|func| &func.blocks) {
        let block = &module.blocks[block_id.0];
        for &inst_id in &block.insts {
            if dead_inst[inst_id.0] && matches!(
                module.insts[inst_id.0].kind,
                InstKind::Memcpy { .. } | InstKind::Store { .. } | InstKind::Call { .. }
            ) {
                dead_inst[inst_id.0] = false;
                worklist.push(inst_id);
            }
        }
        for operand in block.terminator.operands() {
            if let ValueKind::Inst(src_inst) = module.values[operand.0].kind
                && dead_inst[src_inst.0]
            {
                dead_inst[src_inst.0] = false;
                worklist.push(src_inst);
            }
        }
    }
    while let Some(inst_id) = worklist.pop() {
        for operand in module.insts[inst_id.0].kind.operands() {
            if let ValueKind::Inst(src_inst) = module.values[operand.0].kind
                && dead_inst[src_inst.0]
            {
                dead_inst[src_inst.0] = false;
                worklist.push(src_inst);
            }
        }
    }
    for &block_id in module.funcs.iter().flat_map(|func| &func.blocks) {
        for &inst_id in &module.blocks[block_id.0].insts {
            if dead_inst[inst_id.0] {
                let inst = &mut module.insts[inst_id.0];
                inst.kind = InstKind::Nop;
                inst.result = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::frontend::parser;
    use crate::ir::{BinOp, InstKind, lower};
    use crate::{passes, sema};

    #[test]
    fn pruned_call_and_return_do_not_keep_computations_alive() {
        let src = br"
            use rx::core::*;
            fn f(x: i32) -> i32 {
                let dead_call = x * 12345;
                let dead_ret = x * 23456;
                if true { x + 1 } else {
                    println_i32(dead_call);
                    return dead_ret;
                }
            }
            fn main() { println_i32(f(get_i32())); }
        ";
        let ast = parser::parse_crate(src).unwrap();
        let checked = sema::check(&ast, src).unwrap();
        let mut module = lower::program(&ast, src, checked);
        passes::optimize(&mut module);

        let func = module.funcs.iter().find(|func| func.name == "@__rx.f").unwrap();
        let mut insts = func.blocks.iter()
            .flat_map(|block_id| &module.blocks[block_id.0].insts)
            .map(|inst_id| &module.insts[inst_id.0].kind);
        assert!(!insts.clone().any(|inst| matches!(inst, InstKind::Binary { op: BinOp::Mul, .. })));
        assert!(insts.any(|inst| matches!(inst, InstKind::Binary { op: BinOp::Add, .. })));
    }
}
