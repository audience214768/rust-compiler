use super::mach::{MBlock, MBlockId, MFunction, MOp, MTerm, Operand, Reg, VReg};
use std::collections::HashMap;

pub fn run(func: &mut MFunction) {
    for block_index in 0..func.blocks.len() {
        let block = MBlockId(block_index);
        let phis = std::mem::take(&mut func.blocks[block_index].phis);
        if phis.is_empty() {
            continue;
        }
        let preds = func.blocks[block_index].preds.clone();
        for pred in preds {
            let copies = phis
                .iter()
                .map(|phi| {
                    let src = phi
                        .incoming
                        .iter()
                        .find(|(incoming_pred, _)| *incoming_pred == pred)
                        .expect("phi must have an incoming for each predecessor")
                        .1;
                    (phi.dst, src)
                })
                .collect();
            let insts = sequentialize(func, copies);
            if insts.is_empty() {
                continue;
            }
            let insert_block = if func.blocks[pred.0].succs.len() > 1 {
                split_edge(func, pred, block)
            } else {
                pred
            };
            func.blocks[insert_block.0].insts.extend(insts);
        }
    }
}

fn split_edge(func: &mut MFunction, pred: MBlockId, target: MBlockId) -> MBlockId {
    let edge = MBlockId(func.blocks.len());
    match &mut func.blocks[pred.0].term {
        MTerm::Jump { target: next } => {
            assert_eq!(*next, target);
            *next = edge;
        }
        MTerm::CondBr {
            then_bb, else_bb, ..
        } => {
            assert!(*then_bb == target || *else_bb == target);
            if *then_bb == target {
                *then_bb = edge;
            }
            if *else_bb == target {
                *else_bb = edge;
            }
        }
        _ => panic!("phi predecessor must branch to target"),
    }
    for succ in &mut func.blocks[pred.0].succs {
        if *succ == target {
            *succ = edge;
        }
    }
    for incoming_pred in &mut func.blocks[target.0].preds {
        if *incoming_pred == pred {
            *incoming_pred = edge;
        }
    }
    func.blocks.push(MBlock {
        phis: Vec::new(),
        insts: Vec::new(),
        term: MTerm::Jump { target },
        preds: vec![pred],
        succs: vec![target],
    });
    edge
}

fn sequentialize(func: &mut MFunction, mut pending: Vec<(VReg, Operand)>) -> Vec<MOp> {
    pending.retain(|(dst, src)| *src != Operand::Reg(Reg::V(*dst)));
    let mut source_uses: HashMap<Reg, usize> = HashMap::new();
    for (_, src) in &pending {
        if let Operand::Reg(src) = src {
            *source_uses.entry(*src).or_default() += 1;
        }
    }
    let mut insts = Vec::new();
    while !pending.is_empty() {
        let ready = pending
            .iter()
            .position(|(dst, _)| !source_uses.contains_key(&Reg::V(*dst)));
        if let Some(index) = ready {
            let (dst, src) = pending.remove(index);
            insts.push(MOp::assign(Reg::V(dst), src));
            if let Operand::Reg(src) = src {
                let uses = source_uses.get_mut(&src).expect("missing source use count");
                *uses -= 1;
                if *uses == 0 {
                    source_uses.remove(&src);
                }
            }
        } else {
            let Operand::Reg(src) = pending[0].1 else {
                unreachable!("a copy cycle must have register sources");
            };
            let temp = Reg::V(func.alloc_vreg());
            insts.push(MOp::assign(temp, Operand::Reg(src)));
            for (_, pending_src) in &mut pending {
                if *pending_src == Operand::Reg(src) {
                    *pending_src = Operand::Reg(temp);
                }
            }
            let uses = source_uses
                .remove(&src)
                .expect("missing cycle source use count");
            source_uses.insert(temp, uses);
        }
    }
    insts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::mach::{BrOp, Frame, MPhi, PReg};
    use std::collections::HashMap;

    fn function(blocks: Vec<MBlock>) -> MFunction {
        MFunction {
            name: "test".into(),
            blocks,
            params: Vec::new(),
            next_vreg: 4,
            frame: Frame::default(),
            has_calls: false,
        }
    }

    fn block(preds: &[usize], succs: &[usize], term: MTerm) -> MBlock {
        MBlock {
            phis: Vec::new(),
            insts: Vec::new(),
            term,
            preds: preds.iter().copied().map(MBlockId).collect(),
            succs: succs.iter().copied().map(MBlockId).collect(),
        }
    }

    fn reg(index: usize) -> Reg {
        Reg::V(VReg(index))
    }

    fn execute(insts: &[MOp], values: &mut HashMap<Reg, i32>) {
        for inst in insts {
            match *inst {
                MOp::Copy { dst, src } => {
                    values.insert(dst, values[&src]);
                }
                MOp::Li { dst, imm } => {
                    values.insert(dst, imm);
                }
                _ => panic!("unexpected instruction: {inst:?}"),
            }
        }
    }

    #[test]
    fn parallel_copies_match_simultaneous_assignment() {
        // 枚举 6^4 组：自复制、链、扇出、二/三/四元环、多环、立即数和物理源。
        let sources = [
            Operand::Reg(reg(0)),
            Operand::Reg(reg(1)),
            Operand::Reg(reg(2)),
            Operand::Reg(reg(3)),
            Operand::Reg(Reg::P(PReg(10))),
            Operand::Imm(7),
        ];
        for mut encoding in 0..6usize.pow(4) {
            let mut copies = Vec::new();
            for dst in 0..4 {
                copies.push((VReg(dst), sources[encoding % 6]));
                encoding /= 6;
            }
            let initial: HashMap<_, _> = [
                (reg(0), 11),
                (reg(1), 22),
                (reg(2), 33),
                (reg(3), 44),
                (Reg::P(PReg(10)), 55),
            ]
            .into_iter()
            .collect();
            let expected: Vec<_> = copies
                .iter()
                .map(|(_, src)| match src {
                    Operand::Reg(src) => initial[src],
                    Operand::Imm(imm) => *imm,
                })
                .collect();
            let mut actual = initial;
            let insts = sequentialize(&mut function(Vec::new()), copies.clone());
            execute(&insts, &mut actual);
            for (dst, expected) in expected.into_iter().enumerate() {
                assert_eq!(actual[&reg(dst)], expected, "copies: {copies:?}");
            }
        }
    }

    #[test]
    fn split_edges_update_both_branch_targets_and_cfg() {
        let branch = MTerm::CondBr {
            cond: BrOp::Eq,
            rs1: reg(0),
            rs2: reg(1),
            then_bb: MBlockId(1),
            else_bb: MBlockId(2),
        };
        let mut func = function(vec![
            block(&[], &[1, 2], branch),
            block(&[0], &[], MTerm::Ret { has_value: false }),
            block(&[0], &[], MTerm::Ret { has_value: false }),
        ]);
        for target in 1..=2 {
            func.blocks[target].phis = vec![
                MPhi {
                    dst: VReg(2),
                    incoming: vec![(MBlockId(0), Operand::Reg(reg(0)))],
                },
                MPhi {
                    dst: VReg(3),
                    incoming: vec![(MBlockId(0), Operand::Imm(9))],
                },
            ];
        }
        run(&mut func);
        assert_eq!(func.blocks.len(), 5);
        assert!(matches!(
            func.blocks[0].term,
            MTerm::CondBr {
                then_bb: MBlockId(3),
                else_bb: MBlockId(4),
                ..
            }
        ));
        assert_eq!(func.blocks[0].succs, vec![MBlockId(3), MBlockId(4)]);
        for (edge, target) in [(3, 1), (4, 2)] {
            assert_eq!(func.blocks[target].preds, vec![MBlockId(edge)]);
            assert_eq!(func.blocks[edge].preds, vec![MBlockId(0)]);
            assert_eq!(func.blocks[edge].succs, vec![MBlockId(target)]);
            assert!(matches!(func.blocks[edge].term, MTerm::Jump { target: t } if t.0 == target));
            assert_eq!(func.blocks[edge].insts.len(), 2);
        }
        assert!(func.blocks.iter().all(|b| b.phis.is_empty()));
        // 再跑一次不产生新块或新复制。
        run(&mut func);
        assert_eq!(func.blocks.len(), 5);
        assert_eq!(func.blocks[3].insts.len(), 2);
    }

    #[test]
    fn copies_follow_existing_instructions_and_precede_jump() {
        let mut func = function(vec![
            block(
                &[],
                &[1],
                MTerm::Jump {
                    target: MBlockId(1),
                },
            ),
            block(&[0], &[], MTerm::Ret { has_value: false }),
        ]);
        func.blocks[0].insts.insert(
            0,
            MOp::Li {
                dst: reg(0),
                imm: 42,
            },
        );
        func.blocks[1].phis.push(MPhi {
            dst: VReg(1),
            incoming: vec![(MBlockId(0), Operand::Reg(reg(0)))],
        });
        run(&mut func);
        assert_eq!(func.blocks.len(), 2);
        let mut values = HashMap::new();
        execute(&func.blocks[0].insts, &mut values);
        assert_eq!(values[&reg(1)], 42);
        assert!(matches!(func.blocks[0].term, MTerm::Jump { .. }));
    }

    #[test]
    fn self_loop_copies_run_on_split_backedge() {
        let mut func = function(vec![
            block(
                &[],
                &[1],
                MTerm::Jump {
                    target: MBlockId(1),
                },
            ),
            block(
                &[0, 1],
                &[1, 2],
                MTerm::CondBr {
                    cond: BrOp::Eq,
                    rs1: reg(0),
                    rs2: reg(1),
                    then_bb: MBlockId(1),
                    else_bb: MBlockId(2),
                },
            ),
            block(&[1], &[], MTerm::Ret { has_value: false }),
        ]);
        func.blocks[1].phis = vec![
            MPhi {
                dst: VReg(0),
                incoming: vec![
                    (MBlockId(0), Operand::Imm(11)),
                    (MBlockId(1), Operand::Reg(reg(1))),
                ],
            },
            MPhi {
                dst: VReg(1),
                incoming: vec![
                    (MBlockId(0), Operand::Imm(22)),
                    (MBlockId(1), Operand::Reg(reg(0))),
                ],
            },
        ];
        run(&mut func);
        assert_eq!(func.blocks[1].preds, vec![MBlockId(0), MBlockId(3)]);
        assert_eq!(func.blocks[1].succs, vec![MBlockId(3), MBlockId(2)]);
        let mut values = HashMap::new();
        execute(&func.blocks[0].insts, &mut values);
        execute(&func.blocks[3].insts, &mut values);
        assert_eq!((values[&reg(0)], values[&reg(1)]), (22, 11));
        assert_eq!(func.next_vreg, 5);
    }

    #[test]
    fn identity_copies_do_not_split_edges_or_allocate_temporaries() {
        let mut func = function(vec![
            block(
                &[],
                &[1, 2],
                MTerm::CondBr {
                    cond: BrOp::Eq,
                    rs1: reg(0),
                    rs2: reg(1),
                    then_bb: MBlockId(1),
                    else_bb: MBlockId(2),
                },
            ),
            block(&[0], &[], MTerm::Ret { has_value: false }),
            block(&[0], &[], MTerm::Ret { has_value: false }),
        ]);
        func.blocks[1].phis.push(MPhi {
            dst: VReg(0),
            incoming: vec![(MBlockId(0), Operand::Reg(reg(0)))],
        });
        run(&mut func);
        assert_eq!(func.blocks.len(), 3);
        assert_eq!(func.next_vreg, 4);
        assert!(func.blocks[1].phis.is_empty());
    }
}
