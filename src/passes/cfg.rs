use std::iter::Successors;

use crate::ir::{BlockId, FuncId, Function, Module, Terminator};

/// 一个函数的 CFG；`succ` / `pred` / `reachable` 都按 `BlockId.0` 索引。
pub struct Cfg {
    pub succ: Vec<Vec<BlockId>>,
    pub pred: Vec<Vec<BlockId>>,
    pub reachable: Vec<bool>,
    pub rpo_index: Vec<usize>,
}

impl Cfg {
    fn dfs(block_id: BlockId, succ: &Vec<Vec<BlockId>>, rpo_index: &mut Vec<usize>, index: &mut usize) {
        if succ.is_empty() {
            rpo_index[block_id.0] = *index;
            *index += 1;
        }
        for successor in succ[block_id.0].iter() {
            Self::dfs(*successor, succ, rpo_index, index);
            rpo_index[block_id.0] = *index;
            *index += 1;
        }
    }
    pub fn build(module: &Module, func_id: FuncId) -> Cfg {
        let n = module.blocks.len();
        let mut succ = vec![Vec::new(); n];
        for block_id in module.funcs[func_id.0].blocks.iter() {
            succ[block_id.0] = successors(&module.blocks[block_id.0].terminator);
        }
        let mut pred = vec![Vec::new(); n];
        for block_id in module.funcs[func_id.0].blocks.iter() {
            for &s in &succ[block_id.0] {
                pred[s.0].push(*block_id);
            }
        }
        let reachable = reach_from_entry(&module.funcs[func_id.0].blocks, &succ);
        let mut rpo_index = vec![0, module.funcs[func_id.0].blocks.len()];
        let mut index = 0;
        Self::dfs(Function::ENTRY, &succ, &mut rpo_index, &mut index);
        Cfg { succ, pred, reachable, rpo_index}
    }

    pub fn remove_unreachable(&self, m: &mut Module, func_id: FuncId) {
        let reachable = &self.reachable;
        m.funcs[func_id.0].blocks.retain(|b| reachable[b.0]);
    }
}

pub fn successors(t: &Terminator) -> Vec<BlockId> {
    match t {
        Terminator::Br(b) => vec![*b],
        Terminator::CondBr { then_branch, else_branch, .. } => vec![*then_branch, *else_branch],
        Terminator::Ret(_) | Terminator::Unreachable => Vec::new(),
    }
}

/// 从 entry（`blocks[0]`）做一次 DFS。
fn reach_from_entry(blocks: &[BlockId], succ: &[Vec<BlockId>]) -> Vec<bool> {
    let mut reachable = vec![false; succ.len()];
    let Some(&entry) = blocks.first() else {
        return reachable;
    };
    let mut stack = vec![entry];
    reachable[entry.0] = true;
    while let Some(block_id) = stack.pop() {
        for successor in succ[block_id.0].iter() {
            if !reachable[successor.0] {
                reachable[successor.0] = true;
                stack.push(*successor);
            }
        }
    }
    reachable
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
        assert!(cfg.succ[m.funcs[f.0].blocks[0].0].is_empty());
        cfg.remove_unreachable(&mut m, f);

        assert!(m.funcs[f.0].blocks.len() < before);
        assert_eq!(m.funcs[f.0].blocks.len(), 1);
    }
}
