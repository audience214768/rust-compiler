use crate::ir::{BlockId, FuncId, Module, Terminator};

/// 一个函数的 CFG；所有数组按本函数块的下标索引，`blocks[下标]` 取回真实 `BlockId`。
pub struct Cfg {
    pub blocks: Vec<BlockId>,
    pub succ: Vec<Vec<usize>>,
    pub pred: Vec<Vec<usize>>,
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
        let reachable = reach_from_entry(&self.succ);
        let mut index = 0;
        m.funcs[func_id.0].blocks.retain(|_| {
            let keep = reachable[index];
            index += 1;
            keep
        });
    }
}

pub fn successors(t: &Terminator) -> Vec<BlockId> {
    match t {
        Terminator::Br(b) => vec![*b],
        Terminator::CondBr { then_branch, else_branch, .. } => vec![*then_branch, *else_branch],
        Terminator::Ret(_) | Terminator::Unreachable => Vec::new(),
    }
}

fn reach_from_entry(succ: &[Vec<usize>]) -> Vec<bool> {
    let mut reachable = vec![false; succ.len()];
    if succ.is_empty() {
        return reachable;
    }
    reachable[0] = true;
    let mut stack = vec![0usize];
    while let Some(block) = stack.pop() {
        for &target in &succ[block] {
            if !reachable[target] {
                reachable[target] = true;
                stack.push(target);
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
        assert!(cfg.succ[0].is_empty());
        cfg.remove_unreachable(&mut m, f);

        assert!(m.funcs[f.0].blocks.len() < before);
        assert_eq!(m.funcs[f.0].blocks.len(), 1);
    }
}
