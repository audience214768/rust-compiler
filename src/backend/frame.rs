//! 最终栈帧布局与 callee-saved 集合。

use super::mach::MFunction;

pub fn finish(func: &mut MFunction) {
    func.frame.size = func.frame.size.next_multiple_of(16);
}
