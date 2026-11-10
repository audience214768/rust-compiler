//! 临界边拆分与并行复制。M1 的直线程序没有 phi。

use super::mach::MFunction;

/// 清空 `MPhi`，为每条入边生成 `Copy`，插在前驱终结指令之前。
pub fn run(f: &mut MFunction) {
    if f.blocks.iter().any(|b| !b.phis.is_empty()) {
        todo!("M3: phi 消除")
    }
}
