//! 寄存器分配。M1 先做栈槽基线，M4 换成图着色。

use super::mach::MFunction;

/// 给 `Reg::V` 分配物理寄存器或栈槽，并填 `Frame` 的分配相关字段。
pub fn run(_f: &mut MFunction) {
    todo!("M1: 栈槽基线")
}
