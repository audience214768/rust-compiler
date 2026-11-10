//! 最终栈帧布局与 callee-saved 集合。

use super::mach::MFunction;

/// 在分配之后定下 `frame.size`、`callee_saved` 与 `save_ra`。
pub fn finish(_f: &mut MFunction) {
    todo!("M1: 栈帧布局")
}
