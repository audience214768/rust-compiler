//! RV32IM / ILP32 的物理寄存器表与调用约定常量。

use super::mach::PReg;

pub const ZERO: PReg = PReg(0);
pub const RA: PReg = PReg(1);
pub const SP: PReg = PReg(2);
pub const T6: PReg = PReg(31);

/// 实参寄存器 `a0..a7`。
pub const ARG_REGS: [PReg; 8] = [
    PReg(10), PReg(11), PReg(12), PReg(13), PReg(14), PReg(15), PReg(16), PReg(17),
];

/// 调用者保存：`ra`、`t0-t6`、`a0-a7`。
pub const CALLER_SAVED: [PReg; 16] = [
    RA,
    PReg(5), PReg(6), PReg(7),
    PReg(10), PReg(11), PReg(12), PReg(13), PReg(14), PReg(15), PReg(16), PReg(17),
    PReg(28), PReg(29), PReg(30), T6,
];

/// 被调用者保存：`s0-s11`。
pub const CALLEE_SAVED: [PReg; 12] = [
    PReg(8), PReg(9),
    PReg(18), PReg(19), PReg(20), PReg(21), PReg(22), PReg(23),
    PReg(24), PReg(25), PReg(26), PReg(27),
];

/// 图着色可用的颜色：除 `zero/ra/sp/gp/tp` 与保留 scratch `t6` 外的 26 个。
pub const ALLOCATABLE: [PReg; 26] = [
    PReg(5), PReg(6), PReg(7),
    PReg(8), PReg(9),
    PReg(10), PReg(11), PReg(12), PReg(13), PReg(14), PReg(15), PReg(16), PReg(17),
    PReg(18), PReg(19), PReg(20), PReg(21), PReg(22), PReg(23),
    PReg(24), PReg(25), PReg(26), PReg(27),
    PReg(28), PReg(29), PReg(30),
];

const NAMES: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2",
    "s0", "s1", "a0", "a1", "a2", "a3", "a4", "a5",
    "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7",
    "s8", "s9", "s10", "s11", "t3", "t4", "t5", "t6",
];

/// 汇编文本里的寄存器名。
pub fn reg_name(r: PReg) -> &'static str {
    NAMES[r.0]
}

/// 汇编符号：IR 的 `@foo` 去掉前导 `@`。
pub fn sym(name: &str) -> &str {
    name.strip_prefix('@').unwrap_or(name)
}
