use std::collections::HashSet;

use super::cfg::Cfg;

/// 支配树；`idoms` / `children` 都按本函数块的下标索引。
pub struct Dominators {
    pub idoms: Vec<Option<usize>>,
    pub children: Vec<Vec<usize>>,
}

impl Dominators {
    /// Cooper–Harvey–Kennedy 的交点：沿 RPO 编号大的那侧向上爬。
    fn intersect(idoms: &[Option<usize>], cfg: &Cfg, mut left: usize, mut right: usize) -> usize {
        while left != right {
            while cfg.rpo_index[left] > cfg.rpo_index[right] {
                left = idoms[left].expect("idom 未就绪");
            }
            while cfg.rpo_index[right] > cfg.rpo_index[left] {
                right = idoms[right].expect("idom 未就绪");
            }
        }
        left
    }

    pub fn compute(cfg: &Cfg) -> Dominators {
        let n = cfg.blocks.len();
        let mut idoms = vec![None; n];
        if n > 0 {
            idoms[0] = Some(0);
        }
        loop {
            let mut changed = false;
            for block in 1..n {
                let mut new_idom = None;
                for &pred in &cfg.pred[block] {
                    if idoms[pred].is_none() {
                        continue;
                    }
                    new_idom = Some(match new_idom {
                        None => pred,
                        Some(current) => Self::intersect(&idoms, cfg, current, pred),
                    });
                }
                if let Some(new_idom) = new_idom {
                    if idoms[block] != Some(new_idom) {
                        idoms[block] = Some(new_idom);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let mut children = vec![Vec::new(); n];
        for block in 0..n {
            if let Some(parent) = idoms[block] {
                if parent != block {
                    children[parent].push(block);
                }
            }
        }
        Dominators { idoms, children }
    }

    pub fn frontier(&self, cfg: &Cfg) -> Vec<HashSet<usize>> {
        let mut df = vec![HashSet::new(); self.idoms.len()];
        for block in 0..self.idoms.len() {
            if cfg.pred[block].len() < 2 {
                continue;
            }
            let Some(idom) = self.idoms[block] else { continue; };
            for &pred in &cfg.pred[block] {
                let mut cur = pred;
                while cur != idom {
                    if !df[cur].contains(&block) {
                        df[cur].insert(block);
                    }
                    let Some(next) = self.idoms[cur] else { break; };
                    if next == cur {
                        break;
                    }
                    cur = next;
                }
            }
        }
        df
    }
}
