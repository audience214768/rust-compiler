use std::collections::HashMap;

use crate::ir::{BlockId, FuncId, InstKind, Module, Terminator};

/// 一个函数的 CFG；所有数组按本函数块的下标索引，`blocks[下标]` 取回真实 `BlockId`。
pub struct Cfg {
    pub blocks: Vec<BlockId>,
    pub succ: Vec<Vec<usize>>,
    pub pred: Vec<Vec<usize>>,
    /// 从入口可达的块从 1 开始编号，不可达块为 0。
    pub rpo_index: Vec<usize>,
}

impl Cfg {
    fn dfs(block: usize, succ: &[Vec<usize>], visited: &mut [bool], postorder: &mut Vec<usize>) {
        visited[block] = true;
        for &successor in &succ[block] {
            if !visited[successor] {
                Self::dfs(successor, succ, visited, postorder);
            }
        }
        postorder.push(block);
    }

    pub fn build(module: &Module, func_id: FuncId) -> Cfg {
        let blocks = module.funcs[func_id.0].blocks.clone();
        let n = blocks.len();
        let mut local = vec![0; module.blocks.len()];
        for (index, &block_id) in blocks.iter().enumerate() {
            local[block_id.0] = index;
        }

        let mut succ = vec![Vec::new(); n];
        for (index, &block_id) in blocks.iter().enumerate() {
            for target in successors(&module.blocks[block_id.0].terminator) {
                succ[index].push(local[target.0]);
            }
        }

        let mut pred = vec![Vec::new(); n];
        for (index, targets) in succ.iter().enumerate() {
            for &target in targets {
                pred[target].push(index);
            }
        }

        let mut rpo_index = vec![0; n];
        if n > 0 {
            let mut visited = vec![false; n];
            let mut postorder = Vec::new();
            Self::dfs(0, &succ, &mut visited, &mut postorder);
            for (rank, &block) in postorder.iter().rev().enumerate() {
                rpo_index[block] = rank + 1;
            }
        }

        Cfg { blocks, succ, pred, rpo_index }
    }

    pub fn remove_unreachable(&self, m: &mut Module, func_id: FuncId) {
        let mut index = 0;
        m.funcs[func_id.0].blocks.retain(|_| {
            let keep = self.rpo_index[index] != 0;
            index += 1;
            keep
        });
    }
}

pub fn prune_unreachable_and_repair_phis(module: &mut Module, func_id: FuncId) {
    let cfg = Cfg::build(module, func_id);
    cfg.remove_unreachable(module, func_id);

    for (index, &block_id) in cfg.blocks.iter().enumerate() {
        if cfg.rpo_index[index] == 0 {
            continue;
        }

        let mut edge_counts = HashMap::new();
        for &pred in &cfg.pred[index] {
            if cfg.rpo_index[pred] != 0 {
                *edge_counts.entry(cfg.blocks[pred]).or_insert(0usize) += 1;
            }
        }

        for inst_id in &module.blocks[block_id.0].insts {
            match &mut module.insts[inst_id.0].kind {
                InstKind::Phi { incomings } => {
                    let mut remaining = edge_counts.clone();
                    incomings.retain(|(_, pred)| {
                        let Some(count) = remaining.get_mut(pred) else { return false; };
                        if *count == 0 {
                            return false;
                        }
                        *count -= 1;
                        true
                    });
                }
                InstKind::Nop => {}
                _ => break,
            }
        }
    }
}

pub fn successors(t: &Terminator) -> Vec<BlockId> {
    match t {
        Terminator::Br(b) => vec![*b],
        Terminator::CondBr { then_branch, else_branch, .. } => vec![*then_branch, *else_branch],
        Terminator::Ret(_) | Terminator::Unreachable => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parser;
    use crate::ir::lower;
    use crate::sema;

    #[test]
    fn reachability_drops_an_orphan_loop_after_return() {
        let src = b"fn f(x: i32) -> i32 { return x; while true { } 0 }\nfn main() { }\n";
        let ast = parser::parse_crate(src).unwrap();
        let checked = sema::check(&ast, src).unwrap();
        let mut m = lower::program(&ast, src, checked);
        let f = m.funcs.iter().position(|f| f.name == "@__rx.f").map(FuncId).unwrap();

        let before = m.funcs[f.0].blocks.len();
        let cfg = Cfg::build(&m, f);
        assert!(cfg.succ[0].is_empty());
        cfg.remove_unreachable(&mut m, f);

        assert!(m.funcs[f.0].blocks.len() < before);
        assert_eq!(m.funcs[f.0].blocks.len(), 1);
    }
}
