use std::collections::HashMap;

use crate::ir::{BlockId, FuncId, InstId, InstKind, IrTy, Module, Terminator};

pub fn run(module: &mut Module) {
    for func_id in 0..module.funcs.len() {
        let func = &module.funcs[func_id];
        let Some(&head) = func.blocks.first() else { 
            continue; 
        };
        if func.sret.is_some() || func.var_args || !matches!(func.ret, IrTy::I1 | IrTy::I32)
            || !func.params.iter().all(|param| matches!(module.values[param.0].ty, IrTy::I1 | IrTy::I32))
        {
            continue;
        }

        let mut tail_calls = Vec::new();
        for &block_id in &func.blocks {
            let block = &module.blocks[block_id.0];
            let Terminator::Ret(Some(ret)) = block.terminator else { 
                continue; 
            };
            let Some(&inst_id) = block.insts.iter().rev().find(|id| {
                !matches!(module.insts[id.0].kind, InstKind::Nop)
            }) else { 
                continue; 
            };
            let inst = &module.insts[inst_id.0];
            if let InstKind::Call { callee, .. } = inst.kind
                && callee.0 == func_id && inst.result == Some(ret)
            {
                tail_calls.push((block_id, inst_id));
            }
        }

        if tail_calls.is_empty() || func.blocks.iter().any(|id| {
            module.blocks[id.0].insts.iter().any(|id| matches!(module.insts[id.0].kind, InstKind::Alloca(_)))
        }) {
            continue;
        }
        rewrite(module, FuncId(func_id), head, &tail_calls);
    }
}

fn rewrite(module: &mut Module, func_id: FuncId, head: BlockId, tail_calls: &[(BlockId, InstId)]) {
    let params = module.funcs[func_id.0].params.clone();
    let entry = module.begin_block(func_id, module.blocks[head.0].span);
    module.funcs[func_id.0].blocks.rotate_right(1);
    module.finish_block(entry, Terminator::Br(head));

    let mut phis = Vec::with_capacity(params.len());
    for &param in params.iter().rev() {
        phis.push(module.prepend_phi(head, module.values[param.0].ty));
    }
    phis.reverse();
    let replacements: HashMap<_, _> = params.iter().copied().zip(phis.iter().map(|&(_, value)| value)).collect();
    module.remap_operands(func_id, |value| replacements.get(&value).copied().unwrap_or(value));

    for (index, (&param, (phi, _))) in params.iter().zip(phis).enumerate() {
        let mut incomings = vec![(param, entry)];
        for &(block_id, inst_id) in tail_calls {
            let InstKind::Call { args, .. } = &module.insts[inst_id.0].kind else { 
                unreachable!() 
            };
            incomings.push((args[index], block_id));
        }
        module.insts[phi.0].kind = InstKind::Phi { incomings };
    }

    for &(block_id, inst_id) in tail_calls {
        module.insts[inst_id.0].make_nop();
        module.finish_block(block_id, Terminator::Br(head));
    }
}

#[cfg(test)]
mod tests {
    use super::run;
    use crate::frontend::parser;
    use crate::ir::{FuncId, InstKind, Module, Terminator, lower};
    use crate::{passes::mem2reg, sema};

    fn after_mem2reg(src: &[u8]) -> (Module, FuncId) {
        let ast = parser::parse_crate(src).unwrap();
        let checked = sema::check(&ast, src).unwrap();
        let mut module = lower::program(&ast, src, checked);
        let func_id = FuncId(module.funcs.iter().position(|func| func.name == "@__rx.f").unwrap());
        mem2reg::run(&mut module, func_id);
        (module, func_id)
    }

    #[test]
    fn parameter_phis_use_remapped_arguments_on_each_back_edge() {
        let (mut module, func_id) = after_mem2reg(br"
            fn f(n: i32, a: i32, b: i32) -> i32 {
                if n > 1 { return f(n - 1, b, a); }
                if n == 1 { return f(0, a, b); }
                a
            }
            fn main() {}
        ");
        let head = module.funcs[func_id.0].blocks[0];
        run(&mut module);

        let func = &module.funcs[func_id.0];
        let entry = func.blocks[0];
        assert_eq!(func.blocks[1], head);
        assert!(matches!(module.blocks[entry.0].terminator, Terminator::Br(target) if target == head));
        let back_edges: Vec<_> = func.blocks[2..].iter().copied().filter(|block| {
            matches!(module.blocks[block.0].terminator, Terminator::Br(target) if target == head)
        }).collect();
        assert_eq!(back_edges.len(), 2);
        let insts = &module.blocks[head.0].insts;
        let a = module.insts[insts[1].0].result.unwrap();
        let b = module.insts[insts[2].0].result.unwrap();
        let InstKind::Phi { incomings } = &module.insts[insts[1].0].kind else { panic!("缺少参数 phi") };
        assert_eq!(incomings, &[(func.params[1], entry), (b, back_edges[0]), (a, back_edges[1])]);
        assert!(!func.blocks.iter().flat_map(|block| &module.blocks[block.0].insts).any(|inst| {
            matches!(module.insts[inst.0].kind, InstKind::Call { callee, .. } if callee == func_id)
        }));
    }

    #[test]
    fn skips_self_call_when_its_result_is_discarded_or_frame_has_alloca() {
        for body in [
            "f(n - 1); return n;",
            "let buf = [n, n - 1]; return f(buf[1]);",
        ] {
            let src = format!("fn f(n: i32) -> i32 {{ if n == 0 {{ return 0; }} {body} }} fn main() {{}}");
            let (mut module, func_id) = after_mem2reg(src.as_bytes());
            let blocks = module.funcs[func_id.0].blocks.clone();
            assert!(blocks.iter().flat_map(|block| &module.blocks[block.0].insts).any(|inst| {
                matches!(module.insts[inst.0].kind, InstKind::Call { callee, .. } if callee == func_id)
            }));
            run(&mut module);
            assert_eq!(module.funcs[func_id.0].blocks, blocks, "{body}");
        }
    }
}
