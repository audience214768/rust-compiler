use std::collections::HashMap;

use crate::ir::{ConstKind, FuncId, GepIndex, InstKind, Module, ValueId, ValueKind};

pub fn run(module: &mut Module) {
    for index in 0..module.funcs.len() {
        let mut replacements = HashMap::new();
        for &block in &module.funcs[index].blocks {
            let mut addresses = HashMap::new();
            let mut memory = HashMap::new();
            for &inst_id in &module.blocks[block.0].insts {
                let inst = &module.insts[inst_id.0];
                let replacement = match &inst.kind {
                    InstKind::Gep { pointee, base, steps } => {
                        let result = inst.result.unwrap();
                        let base = resolve(&replacements, *base);
                        let steps: Vec<_> = steps.iter().map(|&step| match step {
                            GepIndex::Const(_) => step,
                            GepIndex::Value(value) => {
                                let value = resolve(&replacements, value);
                                normalize_index(module, value)
                            }
                        }).collect();
                        let key = (*pointee, base, steps, module.values[result.0].ty);
                        *addresses.entry(key).or_insert(result)
                    }
                    InstKind::Load(ptr) => {
                        let result = inst.result.unwrap();
                        let ptr = resolve(&replacements, *ptr);
                        let key = (ptr, module.values[result.0].ty);
                        *memory.entry(key).or_insert(result)
                    }
                    InstKind::Store { ptr, value } => {
                        memory.clear();
                        let ptr = resolve(&replacements, *ptr);
                        let value = resolve(&replacements, *value);
                        memory.insert((ptr, module.values[value.0].ty), value);
                        continue;
                    }
                    InstKind::Call { .. } | InstKind::Memcpy { .. } => {
                        memory.clear();
                        continue;
                    }
                    _ => continue,
                };
                let result = inst.result.unwrap();
                if result != replacement {
                    replacements.insert(result, replacement);
                    module.insts[inst_id.0].make_nop();
                }
            }
        }
        if !replacements.is_empty() {
            module.remap_operands(FuncId(index), |value| resolve(&replacements, value));
        }
    }
}

fn resolve(replacements: &HashMap<ValueId, ValueId>, mut value: ValueId) -> ValueId {
    while let Some(&replacement) = replacements.get(&value) {
        value = replacement;
    }
    value
}

fn normalize_index(module: &Module, value: ValueId) -> GepIndex {
    if let ValueKind::Const(const_id) = module.values[value.0].kind {
        match module.consts[const_id.0].kind {
            ConstKind::Int(index) => return GepIndex::Const(index),
            ConstKind::Zero => return GepIndex::Const(0),
            _ => {}
        }
    }
    GepIndex::Value(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parser;
    use crate::ir::{BlockId, InstId, IrTy, MemLen, Terminator, lower};
    use crate::sema;

    fn function() -> (Module, FuncId, BlockId) {
        let src = br"
            fn touch(p: &i32) {}
            fn f(p: &i32, q: &i32, index: usize, choose: bool) -> i32 { 0 }
            fn main() {}
        ";
        let ast = parser::parse_crate(src).unwrap();
        let checked = sema::check(&ast, src).unwrap();
        let module = lower::program(&ast, src, checked);
        let func = FuncId(module.funcs.iter().position(|f| f.name == "@__rx.f").unwrap());
        let entry = module.funcs[func.0].blocks[0];
        (module, func, entry)
    }

    fn value(module: &mut Module, block: BlockId, kind: InstKind, ty: IrTy) -> (InstId, ValueId) {
        let (inst, value) = module.push_value_inst(kind, ty, module.blocks[block.0].span);
        module.blocks[block.0].insts.push(inst);
        (inst, value)
    }

    fn effect(module: &mut Module, block: BlockId, kind: InstKind) {
        let inst = module.push_inst(kind, None, module.blocks[block.0].span);
        module.blocks[block.0].insts.push(inst);
    }

    #[test]
    fn reuses_dynamic_address_and_remaps_phi_without_reusing_across_blocks() {
        let (mut module, func, entry) = function();
        let [base, _, index, choose] = module.funcs[func.0].params[..] else { unreachable!() };
        let ty = module.values[base.0].ty;
        let IrTy::Ptr(pointee) = ty else { unreachable!() };
        let gep = || InstKind::Gep { pointee, base, steps: vec![GepIndex::Value(index)] };
        let (_, first_addr) = value(&mut module, entry, gep(), ty);
        let (_, first) = value(&mut module, entry, InstKind::Load(first_addr), IrTy::I32);
        let (addr_inst, second_addr) = value(&mut module, entry, gep(), ty);
        let (second_inst, second) = value(&mut module, entry, InstKind::Load(second_addr), IrTy::I32);

        let span = module.blocks[entry.0].span;
        let other = module.begin_block(func, span);
        let join = module.begin_block(func, span);
        let (other_inst, fresh) = value(&mut module, other, InstKind::Load(second_addr), IrTy::I32);
        let (phi, result) = module.prepend_phi(join, IrTy::I32);
        module.insts[phi.0].kind = InstKind::Phi { incomings: vec![(second, entry), (fresh, other)] };
        module.finish_block(entry, Terminator::CondBr { cond: choose, then_branch: join, else_branch: other });
        module.finish_block(other, Terminator::Br(join));
        module.finish_block(join, Terminator::Ret(Some(result)));

        run(&mut module);

        assert!(matches!(module.insts[addr_inst.0].kind, InstKind::Nop));
        assert!(matches!(module.insts[second_inst.0].kind, InstKind::Nop));
        assert!(matches!(module.insts[other_inst.0].kind, InstKind::Load(ptr) if ptr == first_addr));
        assert!(matches!(&module.insts[phi.0].kind, InstKind::Phi { incomings }
            if incomings == &[(first, entry), (fresh, other)]));
    }

    #[test]
    fn forwards_stored_value_and_rewrites_return_only_for_matching_types() {
        let (mut module, func, entry) = function();
        let ptr = module.funcs[func.0].params[0];
        let stored = module.const_value(ConstKind::Int(21), IrTy::I32);
        effect(&mut module, entry, InstKind::Store { ptr, value: stored });
        let (byte, _) = value(&mut module, entry, InstKind::Load(ptr), IrTy::I1);
        let (word, forwarded) = value(&mut module, entry, InstKind::Load(ptr), IrTy::I32);
        module.finish_block(entry, Terminator::Ret(Some(forwarded)));

        run(&mut module);

        assert!(matches!(module.insts[byte.0].kind, InstKind::Load(_)));
        assert!(matches!(module.insts[word.0].kind, InstKind::Nop));
        assert!(matches!(module.blocks[entry.0].terminator, Terminator::Ret(Some(value)) if value == stored));
    }

    #[test]
    fn potentially_aliasing_store_call_and_memcpy_invalidate_known_load() {
        let (mut module, func, entry) = function();
        let [ptr, other, input, _] = module.funcs[func.0].params[..] else { unreachable!() };
        let callee = FuncId(module.funcs.iter().position(|f| f.name == "@__rx.touch").unwrap());
        value(&mut module, entry, InstKind::Load(ptr), IrTy::I32);
        let mut reloads = Vec::new();
        for barrier in [
            InstKind::Store { ptr: other, value: input },
            InstKind::Call { callee, args: vec![other] },
            InstKind::Memcpy { dst: other, src: ptr, len: MemLen::Const(4) },
        ] {
            effect(&mut module, entry, barrier);
            let (load, _) = value(&mut module, entry, InstKind::Load(ptr), IrTy::I32);
            reloads.push(load);
        }

        run(&mut module);

        for inst in reloads {
            assert!(matches!(module.insts[inst.0].kind, InstKind::Load(address) if address == ptr));
        }
    }
}
