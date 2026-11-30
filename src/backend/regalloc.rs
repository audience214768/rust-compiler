//! 寄存器分配：图着色、spill 读写与物理寄存器写回。

use crate::backend::mach::RegRole;

use super::abi::{ALLOCATABLE_WITH_SPILL, CALLEE_SAVED, SP, SPILL_DEF_REG, SPILL_USE_REGS};
use super::mach::{LoadOp, MFunction, MOp, PReg, Reg, StoreOp, VReg};
use std::collections::{BTreeSet, HashSet};

const PHYS_REG_COUNT: usize = 32;

#[derive(Default)]
struct BlockLiveness {
    uses: BTreeSet<usize>,
    defs: BTreeSet<usize>,
    live_in: BTreeSet<usize>,
    live_out: BTreeSet<usize>,
}

struct InterferenceGraph {
    vregs_num: usize,
    edges: Vec<BTreeSet<usize>>,
    // true 表示跳过已入队或已压栈的节点、缺席编号和物理寄存器。
    active: Vec<bool>,
    allocatable: [bool; PHYS_REG_COUNT],
}

struct Coloring {
    colors: Vec<Option<PReg>>,
    spilled: HashSet<VReg>,
}

impl InterferenceGraph {
    fn new(vregs_num: usize, allocatable_regs: &[PReg]) -> Self {
        let mut allocatable = [false; PHYS_REG_COUNT];
        for preg in allocatable_regs {
            allocatable[preg.0] = true;
        }
        Self {
            vregs_num,
            edges: vec![BTreeSet::new(); vregs_num + PHYS_REG_COUNT],
            active: vec![true; vregs_num + PHYS_REG_COUNT],
            allocatable,
        }
    }

    fn node_index(&self, reg: Reg) -> usize {
        match reg {
            Reg::V(vreg) => vreg.0,
            Reg::P(preg) => self.vregs_num + preg.0,
        }
    }

    fn is_color_node(&self, node: usize) -> bool {
        node < self.vregs_num || self.allocatable[node - self.vregs_num]
    }

    fn add_edge(&mut self, left: usize, right: usize) {
        if left == right || (left >= self.vregs_num && right >= self.vregs_num) {
            return;
        }
        if self.is_color_node(left) && self.is_color_node(right) {
            self.edges[left].insert(right);
            self.edges[right].insert(left);
        }
    }
}

fn collect_use_def(func: &MFunction, graph: &InterferenceGraph, liveness: &mut [BlockLiveness]) {
    for (block, live) in func.blocks.iter().zip(liveness) {
        let mut defs = Vec::new();
        for op in &block.insts {
            op.for_each_use_def(
                |reg| {
                    let node = graph.node_index(reg);
                    if !live.defs.contains(&node) {
                        live.uses.insert(node);
                    }
                },
                |reg| defs.push(graph.node_index(reg)),
            );
            live.defs.extend(defs.drain(..));
        }
        block.term.for_each_use_def(
            |reg| {
                let node = graph.node_index(reg);
                if !live.defs.contains(&node) {
                    live.uses.insert(node);
                }
            },
            |_| {},
        );
    }
}

fn solve_liveness(func: &MFunction, liveness: &mut [BlockLiveness]) {
    let mut worklist: Vec<_> = (0..func.blocks.len()).collect();
    while let Some(index) = worklist.pop() {
        let block = &func.blocks[index];
        let mut live_out = std::mem::take(&mut liveness[index].live_out);
        for succ in &block.succs {
            live_out.extend(liveness[succ.0].live_in.iter().copied());
        }
        let live = &mut liveness[index];
        let mut live_in = live.uses.clone();
        live_in.extend(live_out.difference(&live.defs).copied());
        live.live_out = live_out;
        if live_in != live.live_in {
            live.live_in = live_in;
            worklist.extend(block.preds.iter().map(|pred| pred.0));
        }
    }
}

fn saved(func: &mut MFunction) {
    let mut saved = HashSet::new();
    for op in func.blocks.iter().flat_map(|b| &b.insts) {
        op.for_each_use_def(
            |_| {},
            |reg| {
                if let Reg::P(p) = reg {
                    if CALLEE_SAVED.contains(&p) {
                        saved.insert(p.0);
                    }
                }
            },
        );
    }
    func.frame.callee_saved = saved.into_iter().map(PReg).collect();
}

fn build_map(func: &MFunction, liveness: Vec<BlockLiveness>, graph: &mut InterferenceGraph) {
    for (block, info) in func.blocks.iter().zip(liveness) {
        let mut live = info.live_out;
        block.term.for_each_use_def(
            |reg| {
                let node = graph.node_index(reg);
                if node < graph.vregs_num {
                    graph.active[node] = false;
                }
                live.insert(node);
            },
            |_| {},
        );
        for op in block.insts.iter().rev() {
            let mut uses = Vec::new();
            let mut defs = Vec::new();
            op.for_each_use_def(
                |reg| uses.push(graph.node_index(reg)),
                |reg| defs.push(graph.node_index(reg)),
            );
            for &node in uses.iter().chain(&defs) {
                if node < graph.vregs_num {
                    graph.active[node] = false;
                }
            }
            for &def in &defs {
                if !graph.is_color_node(def) {
                    continue;
                }
                for &other in &live {
                    graph.add_edge(def, other);
                }
            }
            for def in defs.iter() {
                live.remove(def);
            }
            live.extend(uses);
        }
    }
}

fn build_interference(func: &MFunction, allocatable: &[PReg]) -> InterferenceGraph {
    let mut graph = InterferenceGraph::new(func.next_vreg, allocatable);
    let mut liveness = Vec::with_capacity(func.blocks.len());
    liveness.resize_with(func.blocks.len(), BlockLiveness::default);
    collect_use_def(func, &graph, &mut liveness);
    solve_liveness(func, &mut liveness);
    build_map(func, liveness, &mut graph);
    graph
}

fn color_graph(graph: &mut InterferenceGraph, allocatable: &[PReg]) -> Coloring {
    let color_count = allocatable.len();
    let mut degrees: Vec<_> = graph.edges[..graph.vregs_num]
        .iter()
        .map(BTreeSet::len)
        .collect();
    let mut worklist = Vec::new();
    for (node, &degree) in degrees.iter().enumerate() {
        if !graph.active[node] && degree < color_count {
            graph.active[node] = true;
            worklist.push(node);
        }
    }
    let mut spill_stack = Vec::new();
    let mut candidates = 0..graph.vregs_num;
    while let Some(node) = worklist
        .pop()
        .or_else(|| candidates.find(|&node| !graph.active[node]))
    {
        graph.active[node] = true;
        spill_stack.push(node);
        for &other in &graph.edges[node] {
            if !graph.active[other] {
                degrees[other] -= 1;
                if degrees[other] < color_count {
                    graph.active[other] = true;
                    worklist.push(other);
                }
            }
        }
    }

    let mut colors: Vec<Option<PReg>> = vec![None; graph.vregs_num];
    let mut spilled = HashSet::new();
    while let Some(node) = spill_stack.pop() {
        let mut used_colors = [false; PHYS_REG_COUNT];
        for &other in &graph.edges[node] {
            let other_color = if other < graph.vregs_num {
                colors[other]
            } else {
                Some(PReg(other - graph.vregs_num))
            };
            if let Some(color) = other_color {
                used_colors[color.0] = true;
            }
        }
        colors[node] = allocatable
            .iter()
            .copied()
            .find(|color| !used_colors[color.0]);
        if colors[node].is_none() {
            spilled.insert(VReg(node));
        }
    }
    Coloring { colors, spilled }
}

/// `allocatable` 按选色优先级排列，需包含互异的可分配寄存器。
fn color_function(func: &MFunction, allocatable: &[PReg]) -> Coloring {
    let mut graph = build_interference(func, allocatable);
    color_graph(&mut graph, allocatable)
}

fn insert_spill(func: &mut MFunction, spilled: HashSet<VReg>) {
    if spilled.is_empty() {
        return;
    }
    func.frame.size = func.frame.size.next_multiple_of(4);
    for spill in spilled.iter() {
        if !func.frame.spill.contains_key(spill) {
            func.frame.spill.insert(*spill, func.frame.size);
            func.frame.size += 4;
        }
    }
    let spill_access = |role, reg: &mut Reg, uses: &mut [Option<VReg>; SPILL_USE_REGS.len()]| {
        let Reg::V(vreg) = *reg else {
            return None;
        };
        if !spilled.contains(&vreg) {
            return None;
        }
        let off = func.frame.spill[&vreg] as i32;
        Some(match role {
            RegRole::Use => {
                let index = uses
                    .iter()
                    .position(|used| used.is_none() || *used == Some(vreg))
                    .expect("instruction needs more than two spill source registers");
                *reg = Reg::P(SPILL_USE_REGS[index]);
                if uses[index].replace(vreg).is_some() {
                    return None;
                }
                MOp::Load {
                    kind: LoadOp::Word,
                    rd: *reg,
                    base: Reg::P(SP),
                    off,
                }
            }
            RegRole::Def => {
                *reg = Reg::P(SPILL_DEF_REG);
                MOp::Store {
                    kind: StoreOp::Word,
                    rs: *reg,
                    base: Reg::P(SP),
                    off,
                }
            }
        })
    };

    for block in &mut func.blocks {
        let mut out = Vec::new();
        for mut op in std::mem::take(&mut block.insts) {
            let mut uses = [None; SPILL_USE_REGS.len()];
            let mut defs = Vec::new();
            op.for_each_reg_mut(|role, reg| match role {
                RegRole::Use => out.extend(spill_access(role, reg, &mut uses)),
                RegRole::Def => defs.extend(spill_access(role, reg, &mut uses)),
            });
            out.push(op);
            out.extend(defs);
        }
        let mut uses = [None; SPILL_USE_REGS.len()];
        block.term.for_each_reg_mut(|role, reg| {
            debug_assert!(matches!(role, RegRole::Use));
            out.extend(spill_access(role, reg, &mut uses));
        });
        block.insts = out;
    }
}

fn write_back(func: &mut MFunction, colors: &[Option<PReg>]) {
    let replace = |_: RegRole, reg: &mut Reg| {
        if let Reg::V(vreg) = *reg {
            let color = colors[vreg.0].unwrap_or_else(|| panic!("unallocated v{}", vreg.0));
            *reg = Reg::P(color);
        }
    };
    for block in &mut func.blocks {
        for op in &mut block.insts {
            op.for_each_reg_mut(replace);
        }
        block.term.for_each_reg_mut(replace);
    }
}

pub fn run(func: &mut MFunction) {
    let coloring = color_function(func, ALLOCATABLE_WITH_SPILL);
    insert_spill(func, coloring.spilled);
    write_back(func, &coloring.colors);
    saved(func);
}

#[cfg(test)]
mod tests {
    use super::super::abi::{ALLOCATABLE, ARG_REGS, CALLER_SAVED, T6, ZERO};
    use super::super::frame;
    use super::super::mach::{AluOp, BrOp, Frame, MBlock, MBlockId, MTerm, VReg};
    use super::*;

    fn function(mut blocks: Vec<MBlock>, next_vreg: usize) -> MFunction {
        for index in 0..blocks.len() {
            let succs = blocks[index].term.successors();
            for succ in &succs {
                blocks[succ.0].preds.push(MBlockId(index));
            }
            blocks[index].succs = succs;
        }
        MFunction {
            name: "test".into(),
            blocks,
            params: Vec::new(),
            next_vreg,
            frame: Frame::default(),
            has_calls: false,
        }
    }

    #[test]
    fn branch_value_across_call_conflicts_with_allocatable_caller_saved_registers() {
        let value = Reg::V(VReg(10));
        let mut entry = MBlock::new();
        entry.emit(MOp::Li { dst: value, imm: 1 });
        entry.emit(MOp::Call {
            callee: "callee".into(),
            reg_args: 0,
        });
        entry.term = MTerm::Jump {
            target: MBlockId(1),
        };
        let mut branch = MBlock::new();
        branch.term = MTerm::CondBr {
            cond: BrOp::Ne,
            rs1: value,
            rs2: Reg::P(ZERO),
            then_bb: MBlockId(1),
            else_bb: MBlockId(2),
        };
        let mut func = function(vec![entry, branch, MBlock::new()], 11);
        for allocatable in [
            &ALLOCATABLE[..],
            ALLOCATABLE_WITH_SPILL,
            &[ARG_REGS[0], CALLEE_SAVED[0]],
        ] {
            let graph = build_interference(&func, allocatable);
            let expected = CALLER_SAVED
                .into_iter()
                .filter(|preg| allocatable.contains(preg))
                .map(|preg| func.next_vreg + preg.0)
                .collect::<BTreeSet<_>>();
            assert_eq!(graph.edges[10], expected);
            for &other in &expected {
                assert_eq!(graph.edges[other], BTreeSet::from([10]));
            }
            let coloring = color_function(&func, allocatable);
            assert!(coloring.spilled.is_empty());
            let color = coloring.colors[10].unwrap();
            assert!(CALLEE_SAVED.contains(&color));
            assert!(allocatable.contains(&color));
        }
        run(&mut func);
        let MTerm::CondBr { rs1: Reg::P(color), .. } = func.blocks[1].term else {
            panic!("expected a physical branch operand");
        };
        assert!(CALLEE_SAVED.contains(&color));
        assert_eq!(func.frame.callee_saved, [color]);
    }

    #[test]
    fn return_value_conflicts_with_later_def_but_not_with_dead_copy_source() {
        let source = Reg::V(VReg(0));
        let a0 = Reg::P(ARG_REGS[0]);
        let mut block = MBlock::new();
        block.emit(MOp::Li {
            dst: source,
            imm: 1,
        });
        block.emit(MOp::Copy {
            dst: a0,
            src: source,
        });
        block.emit(MOp::Li {
            dst: Reg::V(VReg(1)),
            imm: 2,
        });
        block.term = MTerm::Ret { has_value: true };
        let func = function(vec![block], 2);
        let graph = build_interference(&func, &ALLOCATABLE);
        assert!(graph.edges[0].is_empty());
        assert_eq!(
            graph.edges[1],
            BTreeSet::from([func.next_vreg + ARG_REGS[0].0])
        );
    }

    #[test]
    fn single_coloring_spills_directly_to_scratch_registers() {
        let value = VReg(10);
        let a0 = Reg::P(ARG_REGS[0]);
        let mut block = MBlock::new();
        block.emit(MOp::Li {
            dst: Reg::V(value),
            imm: 7,
        });
        for &color in ALLOCATABLE_WITH_SPILL {
            block.emit(MOp::Li {
                dst: Reg::P(color),
                imm: 0,
            });
        }
        block.emit(MOp::Copy {
            dst: a0,
            src: Reg::V(value),
        });
        block.term = MTerm::Ret { has_value: true };
        let mut func = function(vec![block], 11);
        func.frame.size = 64;

        let first = color_function(&func, ALLOCATABLE_WITH_SPILL);
        assert_eq!(first.spilled, HashSet::from([value]));
        assert!(first.colors.iter().all(Option::is_none));
        assert_eq!(func.frame.size, 64);
        assert!(func.frame.spill.is_empty());

        run(&mut func);
        assert_eq!(func.next_vreg, 11);
        assert_eq!(func.frame.spill[&value], 64);
        let insts = &func.blocks[0].insts;
        assert!(matches!(insts[0], MOp::Li { dst: Reg::P(reg), imm: 7 } if reg == SPILL_DEF_REG));
        assert!(matches!(insts[1], MOp::Store { rs: Reg::P(reg), off: 64, .. } if reg == SPILL_DEF_REG));
        let [MOp::Load { rd, off: 64, .. }, MOp::Copy { dst, src }] = &insts[insts.len() - 2..] else {
            panic!("expected spill reload and return-value copy");
        };
        assert_eq!(*rd, Reg::P(SPILL_USE_REGS[0]));
        assert_eq!((*dst, *src), (a0, *rd));
    }

    #[test]
    fn spill_reloads_both_conditional_branch_operands() {
        let lhs = VReg(0);
        let rhs = VReg(1);
        let mut entry = MBlock::new();
        entry.emit(MOp::Li { dst: Reg::V(lhs), imm: 7 });
        entry.emit(MOp::Li { dst: Reg::V(rhs), imm: 9 });
        entry.term = MTerm::CondBr {
            cond: BrOp::Ne,
            rs1: Reg::V(lhs),
            rs2: Reg::V(rhs),
            then_bb: MBlockId(1),
            else_bb: MBlockId(2),
        };
        let mut func = function(vec![entry, MBlock::new(), MBlock::new()], 2);
        func.frame.size = 64;
        insert_spill(&mut func, HashSet::from([lhs, rhs]));

        let entry = &func.blocks[0];
        let MTerm::CondBr { rs1, rs2, .. } = entry.term else {
            panic!("expected conditional branch");
        };
        assert_eq!(rs1, Reg::P(SPILL_USE_REGS[0]));
        assert_eq!(rs2, Reg::P(SPILL_USE_REGS[1]));
        for (op, (value, reg)) in entry.insts[4..].iter().zip([(lhs, rs1), (rhs, rs2)]) {
            assert!(matches!(op, MOp::Load { kind: LoadOp::Word, rd, base: Reg::P(SP), off }
                if *rd == reg && *off == func.frame.spill[&value] as i32));
        }
        assert_eq!(entry.insts.len(), 6);
    }

    #[test]
    fn spill_reuses_reload_for_repeated_sources() {
        let value = VReg(0);
        let reg = Reg::V(value);
        let mut block = MBlock::new();
        block.emit(MOp::Li { dst: reg, imm: 7 });
        block.emit(MOp::AluRR { op: AluOp::Add, rd: reg, rs1: reg, rs2: reg });
        let mut func = function(vec![block], 1);
        func.frame.size = 64;
        insert_spill(&mut func, HashSet::from([value]));

        let [_, _, MOp::Load { rd: loaded, off: 64, .. },
            MOp::AluRR { rd, rs1, rs2, .. }, MOp::Store { rs, off: 64, .. }] =
            func.blocks[0].insts.as_slice() else {
                panic!("expected one reload before add and a store after it");
            };
        assert_eq!((*loaded, *rs1, *rs2), (Reg::P(SPILL_USE_REGS[0]), *loaded, *loaded));
        assert_eq!((*rd, *rs), (Reg::P(SPILL_DEF_REG), *rd));
    }

    #[test]
    fn spill_slots_align_and_large_offsets_expand_at_frame_finish() {
        let value = VReg(0);
        for (size, offset) in [(53, 56), (2044, 2044), (2045, 2048), (4096, 4096)] {
            let mut block = MBlock::new();
            block.emit(MOp::Li { dst: Reg::V(value), imm: 7 });
            block.emit(MOp::Copy { dst: Reg::P(ARG_REGS[0]), src: Reg::V(value) });
            let mut func = function(vec![block], 1);
            func.frame.size = size;

            insert_spill(&mut func, HashSet::from([value]));
            assert_eq!(func.frame.spill[&value], offset);
            assert_eq!(func.frame.size, offset + 4);
            let [_, MOp::Store { base: Reg::P(SP), off: store, .. },
                MOp::Load { base: Reg::P(SP), off: load, .. }, _] =
                func.blocks[0].insts.as_slice() else {
                    panic!("expected spill accesses before frame finish");
                };
            assert_eq!((*store, *load), (offset as i32, offset as i32));

            frame::finish(&mut func);
            let insts = &func.blocks[0].insts;
            let (store, load, base, off) = if offset <= 2047 {
                assert_eq!(insts.len(), 4);
                (1, 2, Reg::P(SP), offset as i32)
            } else {
                assert_eq!(insts.len(), 8);
                for start in [1, 4] {
                    assert!(matches!(insts[start], MOp::Li { dst: Reg::P(T6), imm } if imm == offset as i32));
                    assert!(matches!(insts[start + 1], MOp::AluRR {
                        op: AluOp::Add, rd: Reg::P(T6), rs1: Reg::P(SP), rs2: Reg::P(T6),
                    }));
                }
                (3, 6, Reg::P(T6), 0)
            };
            assert!(matches!(insts[store], MOp::Store {
                kind: StoreOp::Word, rs: Reg::P(rs), base: actual_base, off: actual_off,
            } if rs == SPILL_DEF_REG && actual_base == base && actual_off == off));
            assert!(matches!(insts[load], MOp::Load {
                kind: LoadOp::Word, rd: Reg::P(rd), base: actual_base, off: actual_off,
            } if rd == SPILL_USE_REGS[0] && actual_base == base && actual_off == off));
            assert_eq!(func.frame.size % 16, 0);
        }
    }
}
