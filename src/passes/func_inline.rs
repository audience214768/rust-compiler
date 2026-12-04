use crate::ir::{FuncId, Function, InstId, InstKind, IrTy, Module, Terminator, ValueId, ValueKind};

use std::collections::HashMap;

const MAX_INLINE_INSTS: usize = 16;

fn is_inlinable(module: &Module, func: &Function) -> bool {
    let [block_id] = func.blocks.as_slice() else { return false; };
    if func.sret.is_some() || func.var_args {
        return false;
    }
    if !func.params.iter().all(|param| {
        matches!(module.values[param.0].ty, IrTy::I1 | IrTy::I32 | IrTy::Ptr(_))
    }) {
        return false;
    }

    let block = &module.blocks[block_id.0];
    match (func.ret, &block.terminator) {
        (IrTy::I1 | IrTy::I32, Terminator::Ret(Some(_))) | (IrTy::Void, Terminator::Ret(None)) => {}
        _ => return false,
    }

    let mut inst_count = 0;
    for &inst_id in &block.insts {
        match module.insts[inst_id.0].kind {
            InstKind::Nop => continue,
            InstKind::Binary { .. } | InstKind::Unary { .. } | InstKind::Cmp { .. }
            | InstKind::Zext { .. } | InstKind::Load(_) | InstKind::Store { .. }
            | InstKind::Gep { .. } | InstKind::Memcpy { .. } => {}
            _ => return false,
        }
        inst_count += 1;
        if inst_count > MAX_INLINE_INSTS {
            return false;
        }
    }
    true
}

pub fn run(module: &mut Module) {
    let mut inlinable = vec![false; module.funcs.len()];
    for (func_id, func) in module.funcs.iter().enumerate() {
        inlinable[func_id] = is_inlinable(module, func);
    }

    for func_id in 0..module.funcs.len() {
        if inlinable[func_id] {
            continue;
        }
        let mut replacements = HashMap::new();
        for index in 0..module.funcs[func_id].blocks.len() {
            let block_id = module.funcs[func_id].blocks[index];
            let old_insts = std::mem::take(&mut module.blocks[block_id.0].insts);
            let mut new_insts = Vec::with_capacity(old_insts.len());
            for inst_id in old_insts {
                if let InstKind::Call { callee, .. } = module.insts[inst_id.0].kind
                    && inlinable[callee.0]
                {
                    inline_call(module, inst_id, &mut new_insts, &mut replacements);
                } else {
                    new_insts.push(inst_id);
                }
            }
            module.blocks[block_id.0].insts = new_insts;
        }
        if !replacements.is_empty() {
            replace_uses(module, FuncId(func_id), &replacements);
        }
    }
}

fn inline_call(
    module: &mut Module,
    call_id: InstId,
    new_insts: &mut Vec<InstId>,
    replacements: &mut HashMap<ValueId, ValueId>,
) {
    let call = &module.insts[call_id.0];
    let InstKind::Call { callee, args } = &call.kind else { unreachable!() };
    let call_result = call.result;
    let func = &module.funcs[callee.0];
    let block_id = func.blocks[0];
    let Terminator::Ret(ret) = module.blocks[block_id.0].terminator else { unreachable!() };
    let mut args_map: HashMap<_, _> = func.params.iter().copied().zip(args.iter().copied()).collect();

    for index in 0..module.blocks[block_id.0].insts.len() {
        let inline_inst_id = module.blocks[block_id.0].insts[index];
        let inst = &module.insts[inline_inst_id.0];
        if matches!(inst.kind, InstKind::Nop) {
            continue;
        }
        let mut kind = inst.kind.clone();
        for (index, operand) in kind.operands().into_iter().enumerate() {
            if let Some(&value) = args_map.get(&operand) {
                kind.set_operand(index, value);
            }
        }
        let span = inst.span;
        let inst_id = if let Some(value) = inst.result {
            let (inst_id, result) = if Some(value) == ret {
                let result = call_result.expect("有返回值的调用应有结果");
                (module.push_inst(kind, Some(result), span), result)
            } else {
                module.push_value_inst(kind, module.values[value.0].ty, span)
            };
            args_map.insert(value, result);
            inst_id
        } else {
            module.push_inst(kind, None, span)
        };
        new_insts.push(inst_id);
    }

    if let (Some(old), Some(ret)) = (call_result, ret) {
        let value = args_map.get(&ret).copied().unwrap_or(ret);
        if let ValueKind::Const(const_id) = module.values[value.0].kind {
            module.values[old.0].kind = ValueKind::Const(const_id);
        } else if old != value {
            replacements.insert(old, value);
        }
    }
    module.insts[call_id.0].make_nop();
}

fn replace_uses(module: &mut Module, func_id: FuncId, replacements: &HashMap<ValueId, ValueId>) {
    module.remap_operands(func_id, |mut value| {
        while let Some(&replacement) = replacements.get(&value) {
            value = replacement;
        }
        value
    });
}

#[cfg(test)]
mod tests {
    use super::{is_inlinable, run};
    use crate::frontend::parser;
    use crate::ir::{BinOp, ConstKind, FuncId, InstKind, Module, Terminator, ValueKind, lower};
    use crate::{passes::mem2reg, sema};

    fn after_mem2reg(src: &[u8]) -> Module {
        let ast = parser::parse_crate(src).unwrap();
        let checked = sema::check(&ast, src).unwrap();
        let mut module = lower::program(&ast, src, checked);
        for func_id in 0..module.funcs.len() {
            mem2reg::run(&mut module, FuncId(func_id));
        }
        module
    }

    #[test]
    fn selects_small_single_block_functions_after_mem2reg() {
        let src = br"
            fn small(mut x: i32) -> i32 {
                x += 1 + 1;
                x + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                  + 1 + 1 + 1 + 1 + 1 + 1
            }
            fn update(xs: &mut [i32; 2], i: usize) { xs[i] += 1; }
            fn copy(dst: &mut [i32; 2], src: &[i32; 2]) { *dst = *src; }
            fn nested(x: i32) -> i32 { small(x) }
            fn choose(x: i32) -> i32 { if x > 0 { x } else { 0 } }
            fn array() -> [i32; 2] { [0, 1] }
            fn large(x: i32) -> i32 {
                x + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                  + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
            }
            fn main() { }
        ";
        let module = after_mem2reg(src);

        for (name, expected) in [
            ("@__rx.small", true),
            ("@__rx.update", true),
            ("@__rx.copy", true),
            ("@__rx.nested", false),
            ("@__rx.choose", false),
            ("@__rx.array", false),
            ("@__rx.large", false),
        ] {
            let func = module.funcs.iter().find(|func| func.name == name).unwrap();
            assert_eq!(is_inlinable(&module, func), expected, "{name}");
        }
    }

    #[test]
    fn returned_definition_reuses_call_result_before_later_cloned_uses() {
        let src = br"
            fn update(dst: &mut i32, x: i32) -> i32 {
                let y = x + 1;
                *dst = y * 2;
                y
            }
            fn caller(dst: &mut i32, x: i32) -> i32 { update(dst, x) }
            fn main() {}
        ";
        let mut module = after_mem2reg(src);
        let caller = module.funcs.iter().find(|func| func.name == "@__rx.caller").unwrap();
        let block_id = caller.blocks[0];
        let call_id = *module.blocks[block_id.0].insts.iter()
            .find(|id| matches!(module.insts[id.0].kind, InstKind::Call { .. })).unwrap();
        let result = module.insts[call_id.0].result.unwrap();

        run(&mut module);

        let block = &module.blocks[block_id.0];
        assert!(!block.insts.contains(&call_id));
        assert!(matches!(module.insts[call_id.0].kind, InstKind::Nop));
        let ValueKind::Inst(def) = module.values[result.0].kind else { panic!("missing definition") };
        assert!(block.insts.contains(&def));
        assert_eq!(module.insts[def.0].result, Some(result));
        assert!(matches!(module.insts[def.0].kind, InstKind::Binary { op: BinOp::Add, .. }));
        assert!(block.insts.iter().any(|id| matches!(module.insts[id.0].kind,
            InstKind::Binary { op: BinOp::Mul, lhs, .. } if lhs == result)));
        assert!(matches!(block.terminator, Terminator::Ret(Some(value)) if value == result));
    }

    #[test]
    fn forwarded_arguments_and_constants_rewrite_phi_and_terminators() {
        let src = br"
            fn id(x: i32) -> i32 { x }
            fn flag(x: bool) -> bool { x }
            fn seven() -> i32 { 7 }
            fn pick(x: i32, b: bool) -> i32 {
                if flag(b) { id(id(x)) } else { id(seven()) }
            }
            fn forward(x: i32) -> i32 { id(x) }
            fn main() {}
        ";
        let mut module = after_mem2reg(src);
        run(&mut module);

        let pick = module.funcs.iter().find(|func| func.name == "@__rx.pick").unwrap();
        let [x, b] = pick.params[..] else { panic!("expected two parameters") };
        assert!(matches!(module.blocks[pick.blocks[0].0].terminator,
            Terminator::CondBr { cond, .. } if cond == b));
        let mut insts = pick.blocks.iter().flat_map(|block| &module.blocks[block.0].insts)
            .map(|id| &module.insts[id.0].kind);
        assert!(!insts.clone().any(|kind| matches!(kind, InstKind::Call { .. })));
        let Some(InstKind::Phi { incomings }) = insts.find(|kind| matches!(kind, InstKind::Phi { .. }))
            else { panic!("expected a phi") };
        assert!(incomings.iter().any(|&(value, _)| value == x));
        assert!(incomings.iter().any(|&(value, _)| {
            let ValueKind::Const(id) = module.values[value.0].kind else { return false; };
            matches!(module.consts[id.0].kind, ConstKind::Int(7))
        }));

        let forward = module.funcs.iter().find(|func| func.name == "@__rx.forward").unwrap();
        assert!(matches!(module.blocks[forward.blocks[0].0].terminator,
            Terminator::Ret(Some(value)) if value == forward.params[0]));
    }
}
