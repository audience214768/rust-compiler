use crate::ir::{
    Const, ConstId, ConstKind, FuncId, InstKind, IrTy, Module,
    ValueKind, BinOp, CmpOp, UnOp, Terminator
};

use super::cfg::prune_unreachable_and_repair_phis;

fn fold_int(module: &mut Module) {
    for block in module.blocks.iter() {
        for inst_id in block.insts.iter() {
            let result = module.insts[inst_id.0].result;
            let mut fold = false;
            match &module.insts[inst_id.0].kind {
                InstKind::Binary { lhs, rhs, op } => {
                    if let ValueKind::Const(lhs_id) = module.values[lhs.0].kind && let ValueKind::Const(rhs_id) = module.values[rhs.0].kind {
                        let lhs = match module.consts[lhs_id.0].kind {
                            ConstKind::Int(num) => {
                                num
                            }
                            _ => {
                                unreachable!("binary operand should be num for const")
                            }
                        };
                        let rhs = match module.consts[rhs_id.0].kind {
                            ConstKind::Int(num) => {
                                num
                            }
                            _ => {
                                unreachable!("binary operand should be num for const")
                            }
                        };
                        let result_num = match op {
                            BinOp::Add => {
                                Some(lhs.wrapping_add(rhs))
                            },
                            BinOp::And => {
                                Some(lhs & rhs)
                            }
                            BinOp::Ashr => {
                                Some(lhs >> rhs)
                            }
                            BinOp::LShr => {
                                Some(((lhs as u32) >> rhs) as i32)
                            }
                            BinOp::Mul => {
                                Some(lhs.wrapping_mul(rhs))
                            }
                            BinOp::Or => {
                                Some(lhs | rhs)
                            }
                            BinOp::SDiv => {
                                lhs.checked_div(rhs)
                            }
                            BinOp::SRem => {
                                lhs.checked_rem(rhs)
                            }
                            BinOp::Shl => {
                                Some(lhs << rhs)
                            }
                            BinOp::Sub => {
                                Some(lhs.wrapping_sub(rhs))
                            }
                            BinOp::UDiv => {
                                (lhs as u32).checked_div(rhs as u32).map(|num| num as i32)
                            }
                            BinOp::URem => {
                                (lhs as u32).checked_rem(rhs as u32).map(|num| num as i32)
                            }
                            BinOp::Xor => {
                                Some(lhs ^ rhs)
                            }
                        };
                        let Some(result_num) = result_num else { continue; };
                        let result = result.unwrap();
                        let ty = module.values[result.0].ty;
                        let const_id = ConstId(module.consts.len());
                        module.consts.push(Const { kind: ConstKind::Int(result_num), ty });
                        module.values[result.0].kind = ValueKind::Const(const_id);
                        fold = true;
                    }
                }
                InstKind::Cmp { lhs, rhs, op } => {
                    if let ValueKind::Const(lhs_id) = module.values[lhs.0].kind && let ValueKind::Const(rhs_id) = module.values[rhs.0].kind {
                        fold = true;
                        module.values[result.unwrap().0].kind = ValueKind::Const(ConstId(module.consts.len()));
                        let lhs = match module.consts[lhs_id.0].kind {
                            ConstKind::Int(num) => {
                                num
                            }
                            _ => {
                                unreachable!("binary operand should be num for const")
                            }
                        };
                        let rhs = match module.consts[rhs_id.0].kind {
                            ConstKind::Int(num) => {
                                num
                            }
                            _ => {
                                unreachable!("binary operand should be num for const")
                            }
                        };
                        let result_num = match op {
                            CmpOp::Eq => {
                                lhs == rhs
                            },
                            CmpOp::Ne => {
                                lhs != rhs
                            },
                            CmpOp::Sge => {
                                lhs >= rhs
                            },
                            CmpOp::Sgt => {
                                lhs > rhs
                            },
                            CmpOp::Sle => {
                                lhs <= rhs
                            },
                            CmpOp::Slt => {
                                lhs < rhs
                            },
                            CmpOp::Uge => {
                                lhs as u32 >= rhs as u32
                            },
                            CmpOp::Ugt => {
                                lhs as u32 > rhs as u32
                            },
                            CmpOp::Ule => {
                                lhs as u32 <= rhs as u32
                            },
                            CmpOp::Ult => {
                                (lhs as u32) < rhs as u32
                            },
                        };
                        let ty = module.values[result.unwrap().0].ty;
                        module.consts.push(Const { kind: ConstKind::Int(result_num as i32), ty });
                    }
                }
                InstKind::Unary { op, value } => {
                    if let ValueKind::Const(const_id) = module.values[value.0].kind {
                        fold = true;
                        module.values[result.unwrap().0].kind = ValueKind::Const(ConstId(module.consts.len()));
                        let value = match module.consts[const_id.0].kind {
                            ConstKind::Int(num) => {
                                num
                            }
                            _ => {
                                unreachable!("it should be int")
                            }
                        };
                        let result_num = match op {
                            UnOp::Neg => {
                                value.wrapping_neg()
                            }
                            UnOp::Not => {
                                match module.values[result.unwrap().0].ty {
                                    IrTy::I1 => {
                                        value ^ 1
                                    }
                                    IrTy::I32 => {
                                        !value
                                    }
                                    _ => {
                                        unreachable!("it should be num")
                                    }
                                }
                            }
                        };
                        let ty = module.values[result.unwrap().0].ty;
                        module.consts.push(Const { kind: ConstKind::Int(result_num), ty });
                    }
                }
                InstKind::Zext { value } => {
                    if let ValueKind::Const(const_id) = module.values[value.0].kind {
                        fold = true;
                        module.values[result.unwrap().0].kind = ValueKind::Const(ConstId(module.consts.len()));
                        let value = match module.consts[const_id.0].kind {
                            ConstKind::Int(num) => {
                                num
                            }
                            _ => {
                                unreachable!("it should be int")
                            }
                        };
                        module.consts.push(Const { kind: ConstKind::Int(value), ty: IrTy::I32 });
                    }
                }
                _ => {}
            }
            if fold {
                module.insts[inst_id.0].kind = InstKind::Nop;
                module.insts[inst_id.0].result = None;
            }
        }
    }
}

fn fold_condbr(module: &mut Module, func_id: FuncId) -> bool {
    let mut changed = false;
    for &block_id in &module.funcs[func_id.0].blocks {
        let block = &mut module.blocks[block_id.0];
        if let Terminator::CondBr { cond, then_branch, else_branch } = block.terminator
            && let ValueKind::Const(const_id) = module.values[cond.0].kind
            && let ConstKind::Int(num) = module.consts[const_id.0].kind
        {
            let target = if num == 1 { then_branch } else { else_branch };
            block.terminator = Terminator::Br(target);
            changed = true;
        }
    }
    changed
}

pub fn run(module: &mut Module) {
    fold_int(module);
    for index in 0..module.funcs.len() {
        let func_id = FuncId(index);
        if fold_condbr(module, func_id) {
            prune_unreachable_and_repair_phis(module, func_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parser;
    use crate::ir::{BlockId, ValueId, lower};
    use crate::sema;

    fn lower_with_phis(src: &[u8]) -> (Module, FuncId) {
        let ast = parser::parse_crate(src).unwrap();
        let checked = sema::check(&ast, src).unwrap();
        let mut module = lower::program(&ast, src, checked);
        let func_id = FuncId(module.funcs.iter().position(|func| func.name == "@__rx.f").unwrap());
        super::super::mem2reg::run(&mut module, func_id);
        (module, func_id)
    }

    fn phi_incomings(module: &Module, block: BlockId) -> &[(ValueId, BlockId)] {
        let inst = module.blocks[block.0].insts[0];
        let InstKind::Phi { incomings } = &module.insts[inst.0].kind else {
            panic!("汇合块应有 phi");
        };
        incomings
    }

    #[test]
    fn folds_integer_arithmetic_with_target_semantics() {
        for (expr, expected) in [
            ("2147483647i32 + 1", i32::MIN),
            ("-2147483648i32 - 1", i32::MAX),
            ("1073741824i32 * 2", i32::MIN),
            ("-(-2147483648i32)", i32::MIN),
            ("-7i32 / 3", -2),
            ("-7i32 % 3", -1),
            ("(4294967295u32 / 2u32) as i32", i32::MAX),
            ("(4294967295u32 % 2u32) as i32", 1),
        ] {
            let src = format!("fn f() -> i32 {{ {expr} }} fn main() {{}}");
            let (mut module, func_id) = lower_with_phis(src.as_bytes());
            run(&mut module);

            let entry = module.funcs[func_id.0].blocks[0];
            let Terminator::Ret(Some(value)) = module.blocks[entry.0].terminator else {
                panic!("应返回计算结果 {expr}");
            };
            let ValueKind::Const(const_id) = module.values[value.0].kind else {
                panic!("应折叠为常量 {expr}");
            };
            assert!(matches!(module.consts[const_id.0].kind, ConstKind::Int(num) if num == expected), "{expr}");
        }
    }

    #[test]
    fn skips_invalid_constant_division_and_remainder() {
        for expr in [
            "1i32 / 0",
            "1i32 % 0",
            "(1u32 / 0u32) as i32",
            "(1u32 % 0u32) as i32",
            "-2147483648i32 / -1",
            "-2147483648i32 % -1",
        ] {
            let src = format!("fn f() -> i32 {{ {expr} }} fn main() {{}}");
            let (mut module, func_id) = lower_with_phis(src.as_bytes());
            run(&mut module);

            let entry = module.funcs[func_id.0].blocks[0];
            let Terminator::Ret(Some(value)) = module.blocks[entry.0].terminator else {
                panic!("应保留原返回值 {expr}");
            };
            let ValueKind::Inst(inst_id) = module.values[value.0].kind else {
                panic!("应保留原指令定义 {expr}");
            };
            assert!(matches!(module.insts[inst_id.0].kind, InstKind::Binary { .. }), "{expr}");
            assert_eq!(module.insts[inst_id.0].result, Some(value), "{expr}");
        }
    }

    #[test]
    fn prunes_dead_branch_containing_constant_division_by_zero() {
        let (mut module, func_id) = lower_with_phis(
            b"fn f() -> i32 { if false { 1 / 0 } else { 7 } } fn main() {}",
        );
        let entry = module.funcs[func_id.0].blocks[0];
        let Terminator::CondBr { then_branch, .. } = module.blocks[entry.0].terminator else {
            panic!("入口应有条件分支");
        };

        run(&mut module);

        assert!(!module.funcs[func_id.0].blocks.contains(&then_branch));
    }

    #[test]
    fn folded_branch_prunes_dead_predecessor_from_phi() {
        let (mut module, func_id) = lower_with_phis(
            b"fn f() -> i32 { if true { 1 } else { 2 } } fn main() {}",
        );
        let entry = module.funcs[func_id.0].blocks[0];
        let Terminator::CondBr { then_branch, else_branch, .. } = module.blocks[entry.0].terminator else {
            panic!("入口应有条件分支");
        };
        let Terminator::Br(join) = module.blocks[then_branch.0].terminator else {
            panic!("then 块应跳到汇合块");
        };
        let incoming = *phi_incomings(&module, join).iter().find(|(_, pred)| *pred == then_branch).unwrap();

        run(&mut module);

        assert!(!module.funcs[func_id.0].blocks.contains(&else_branch));
        assert_eq!(phi_incomings(&module, join), &[incoming]);
    }

    #[test]
    fn folded_branch_prunes_removed_edge_between_live_blocks() {
        let (mut module, func_id) = lower_with_phis(
            b"fn f() -> i32 { let mut x = 1; if true { x = 2; } x } fn main() {}",
        );
        let entry = module.funcs[func_id.0].blocks[0];
        let Terminator::CondBr { then_branch, else_branch: join, .. } = module.blocks[entry.0].terminator else {
            panic!("入口应有到汇合块的条件边");
        };
        let incoming = *phi_incomings(&module, join).iter().find(|(_, pred)| *pred == then_branch).unwrap();
        let blocks = module.funcs[func_id.0].blocks.clone();

        run(&mut module);

        assert_eq!(module.funcs[func_id.0].blocks, blocks);
        assert_eq!(phi_incomings(&module, join), &[incoming]);
    }

    #[test]
    fn folded_branch_prunes_duplicate_phi_edge() {
        let (mut module, func_id) = lower_with_phis(
            b"fn f() -> i32 { if true { 1 } else { 2 } } fn main() {}",
        );
        let entry = module.funcs[func_id.0].blocks[0];
        let Terminator::CondBr { cond, then_branch, .. } = module.blocks[entry.0].terminator else {
            panic!("入口应有条件分支");
        };
        let Terminator::Br(join) = module.blocks[then_branch.0].terminator else {
            panic!("then 块应跳到汇合块");
        };
        module.blocks[then_branch.0].terminator = Terminator::CondBr {
            cond,
            then_branch: join,
            else_branch: join,
        };
        let phi = module.blocks[join.0].insts[0];
        let InstKind::Phi { incomings } = &mut module.insts[phi.0].kind else {
            panic!("汇合块应有 phi");
        };
        let incoming = *incomings.iter().find(|(_, pred)| *pred == then_branch).unwrap();
        incomings.push(incoming);

        run(&mut module);

        assert!(matches!(module.blocks[then_branch.0].terminator, Terminator::Br(target) if target == join));
        assert_eq!(phi_incomings(&module, join), &[incoming]);
    }
}
