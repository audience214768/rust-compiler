//! MIR → GNU 风格 RV32IM 汇编文本。

use super::mach::MFunction;
use crate::ir::Module;

/// 整个模块：`.text`、函数体、`.data` 数据段。
pub fn module(_m: &Module, _funcs: &[MFunction]) -> String {
    todo!("M1: 汇编发射")
}
