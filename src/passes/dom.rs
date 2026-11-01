use crate::ir::{BlockId, FuncId, Function, Module};

use super::cfg::Cfg;

pub struct Dominators {
    pub idoms: Vec<Option<BlockId>>,
}

impl Dominators {

    fn intersect(idom: &Vec<Option<BlockId>>, cfg: &Cfg, mut block1: BlockId, mut block2: BlockId) -> BlockId {
        while block1 != block2 {
            while cfg.rpo_index[block1.0] > cfg.rpo_index[block2.0] {
                block1 = idom[block1.0].unwrap();
            }
            while cfg.rpo_index[block2.0] < cfg.rpo_index[block2.0] {
                block2 = idom[block2.0].unwrap();
            }
        }
        block1
    }

    pub fn compute(module: &Module, func_id: FuncId, cfg: &Cfg) -> Dominators {
        let mut idoms = vec![None; module.funcs[func_id.0].blocks.len()];
        idoms[0] = Some(Function::ENTRY);
        loop {
            let mut change = false;
            for block_id in module.funcs[func_id.0].blocks.iter() {
                let mut new_idom = None;
                for pre in cfg.pred[block_id.0].iter() {
                    if idoms[pre.0].is_none() {
                        continue;
                    }
                    new_idom = Some(match new_idom {
                        None => *pre,
                        Some(idom) => Self::intersect(&idoms, cfg, idom, *pre)
                    });
                    if idoms[block_id.0] != new_idom {
                        change = true;
                        idoms[block_id.0] = new_idom;
                    }
                }
            }
            if !change {
                break;
            }
        }
        Dominators { idoms }
    }

    /// 支配边界：`frontier[a.0]` = DF(a)；只对可达块有意义。
    pub fn frontier(&self, cfg: &Cfg) -> Vec<Vec<BlockId>> {
        // for i in 0..self.idoms.len() {
        //     if cfg.pred[i].len() < 2 {
        //         continue;
        //     }
        //     for block_id in cfg.pred[i].iter() {
        //         let mut cur = block_id;
        //     }
        // }
        todo!()
    }
}
