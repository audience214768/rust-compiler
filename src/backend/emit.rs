//! MIR → GNU 风格 RV32IM 汇编文本。

use super::abi::{self, CALLEE_SAVED};
use super::mach::{AluOp, BrOp, Frame, LoadOp, MFunction, MOp, MTerm, Reg, StoreOp};
use crate::ir::{ConstKind, Linkage, Module};

fn block_label(func_name: &str, block_id: usize) -> String {
    format!(".L{}_BB{}", func_name, block_id)
}

fn reg_name(reg: Reg) -> &'static str {
    match reg {
        Reg::P(reg) => abi::reg_name(reg),
        Reg::V(reg) => panic!("emit: unallocated v{}", reg.0),
    }
}

fn fits_imm12(imm: i32) -> bool {
    (-2048..=2047).contains(&imm)
}

fn emit_li(dst: &str, imm: i32, out: &mut String) {
    if fits_imm12(imm) {
        out.push_str(&format!("    addi {dst}, zero, {imm}\n"));
    } else {
        let hi = (imm as u32).wrapping_add(0x800) >> 12;
        let lo = (imm << 20) >> 20;
        out.push_str(&format!("    lui {dst}, {hi}\n    addi {dst}, {dst}, {lo}\n"));
    }
}

/// 栈地址及 sp 调整共用此入口；t6 是 ABI 表中保留的 scratch。
fn emit_stack_addr(dst: &str, off: i32, out: &mut String) {
    if fits_imm12(off) {
        out.push_str(&format!("    addi {dst}, sp, {off}\n"));
    } else {
        emit_li("t6", off, out);
        out.push_str(&format!("    add {dst}, sp, t6\n"));
    }
}

fn emit_stack_access(op: &str, reg: &str, off: u32, out: &mut String) {
    let off = i32::try_from(off).expect("stack offset exceeds i32");
    if fits_imm12(off) {
        out.push_str(&format!("    {op} {reg}, {off}(sp)\n"));
    } else {
        emit_stack_addr("t6", off, out);
        out.push_str(&format!("    {op} {reg}, 0(t6)\n"));
    }
}

fn emit_saved(func: &MFunction, load: bool, out: &mut String) {
    let op = if load { "lw" } else { "sw" };
    for (index, reg) in CALLEE_SAVED.iter().enumerate() {
        if func.frame.callee_saved.contains(reg) {
            emit_stack_access(op, abi::reg_name(*reg), func.frame.outgoing + 4 * index as u32, out);
        }
    }
    if func.has_calls {
        emit_stack_access(op, "ra", func.frame.outgoing + 48, out);
    }
}

fn emit_global(module: &Module, out: &mut String) {
    if module.globals.is_empty() {
        return;
    }
    out.push_str(".section .rodata\n.p2align 0\n");
    for global in &module.globals {
        let ConstKind::Bytes(bytes) = &module.consts[global.init.0].kind else {
            unreachable!("global data must be a read-only byte string")
        };
        let name = abi::sym(&global.name);
        if matches!(global.linkage, Linkage::External) {
            out.push_str(&format!(".globl {name}\n"));
        }
        out.push_str(&format!("{name}:\n"));
        for chunk in bytes.chunks(16) {
            out.push_str("    .byte ");
            for (index, byte) in chunk.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                out.push_str(&byte.to_string());
            }
            out.push('\n');
        }
    }
}

fn emit_inst(inst: &MOp, frame: &Frame, out: &mut String) {
    match inst {
        MOp::AluRR { op, rd, rs1, rs2 } => {
            let op = match op {
                AluOp::Add => "add", AluOp::Sub => "sub", AluOp::And => "and",
                AluOp::Or => "or", AluOp::Xor => "xor", AluOp::Sll => "sll",
                AluOp::Srl => "srl", AluOp::Sra => "sra", AluOp::Slt => "slt",
                AluOp::Sltu => "sltu", AluOp::Mul => "mul", AluOp::Div => "div",
                AluOp::Mulh => "mulh", AluOp::Mulhu => "mulhu",
                AluOp::Divu => "divu", AluOp::Rem => "rem", AluOp::Remu => "remu",
            };
            out.push_str(&format!("    {op} {}, {}, {}\n", reg_name(*rd), reg_name(*rs1), reg_name(*rs2)));
        }
        MOp::AluRI { op, rd, rs1, imm } => {
            let op = match op {
                AluOp::Add => "addi", AluOp::And => "andi", AluOp::Or => "ori",
                AluOp::Xor => "xori", AluOp::Slt => "slti", AluOp::Sltu => "sltiu",
                AluOp::Sll => "slli", AluOp::Srl => "srli", AluOp::Sra => "srai",
                _ => panic!("invalid immediate ALU operation: {op:?}"),
            };
            if matches!(op, "slli" | "srli" | "srai") {
                assert!((0..=31).contains(imm), "invalid shift amount");
            } else {
                assert!(fits_imm12(*imm), "invalid ALU immediate");
            }
            out.push_str(&format!("    {op} {}, {}, {imm}\n", reg_name(*rd), reg_name(*rs1)));
        }
        MOp::Load { kind, rd, base, off } => {
            let op = match kind { LoadOp::Word => "lw", LoadOp::ByteU => "lbu" };
            assert!(fits_imm12(*off), "unlegalized load offset");
            out.push_str(&format!("    {op} {}, {off}({})\n", reg_name(*rd), reg_name(*base)));
        }
        MOp::Store { kind, rs, base, off } => {
            let op = match kind { StoreOp::Word => "sw", StoreOp::Byte => "sb" };
            assert!(fits_imm12(*off), "unlegalized store offset");
            out.push_str(&format!("    {op} {}, {off}({})\n", reg_name(*rs), reg_name(*base)));
        }
        MOp::Call { callee, .. } => {
            let callee = abi::sym(callee);
            out.push_str(&format!("    lui ra, %hi({callee})\n    jalr ra, %lo({callee})(ra)\n"));
        }
        MOp::Copy { dst, src } => {
            let (dst, src) = (reg_name(*dst), reg_name(*src));
            if dst != src {
                out.push_str(&format!("    addi {dst}, {src}, 0\n"));
            }
        }
        MOp::Li { dst, imm } => emit_li(reg_name(*dst), *imm, out),
        MOp::La { dst, sym } => {
            let (dst, sym) = (reg_name(*dst), abi::sym(sym));
            out.push_str(&format!("    lui {dst}, %hi({sym})\n    addi {dst}, {dst}, %lo({sym})\n"));
        }
        MOp::AddrOfSlot { dst, slot } => {
            let off = frame.outgoing + 52 + frame.alloca[slot].offset;
            emit_stack_addr(reg_name(*dst), off as i32, out);
        }
        MOp::LoadIncomingArg { dst, index } => {
            let off = frame.size + *index as u32 * 4;
            emit_stack_access("lw", reg_name(*dst), off, out);
        }
        MOp::StoreOutgoingArg { src, index } => {
            let off = *index as u32 * 4;
            assert!(off + 4 <= frame.outgoing, "outgoing argument outside frame");
            emit_stack_access("sw", reg_name(*src), off, out);
        }
    }
}

fn emit_block(func: &MFunction, block_id: usize, out: &mut String) {
    let label = block_label(&func.name, block_id);
    out.push_str(&format!("{label}:\n"));
    for inst in func.blocks[block_id].insts.iter() {
        emit_inst(inst, &func.frame, out);
    }

    match func.blocks[block_id].term {
        MTerm::CondBr { cond, rs1, rs2, then_bb, else_bb } => {
            // 条件分支只跨过一条 jal；两个 CFG 目标均由 jal 到达。
            let inv = match cond {
                BrOp::Eq => "bne", BrOp::Ne => "beq", BrOp::Slt => "bge",
                BrOp::Sge => "blt", BrOp::Ult => "bgeu", BrOp::Uge => "bltu",
            };
            let then_label = block_label(&func.name, then_bb.0);
            let else_label = block_label(&func.name, else_bb.0);
            out.push_str(&format!("    {inv} {}, {}, {label}_else\n    jal zero, {then_label}\n{label}_else:\n    jal zero, {else_label}\n", reg_name(rs1), reg_name(rs2)));
        }
        MTerm::Jump { target } => {
            out.push_str(&format!("    jal zero, {}\n", block_label(&func.name, target.0)));
        }
        MTerm::Ret { .. } => {
            emit_saved(func, true, out);
            emit_stack_addr("sp", func.frame.size as i32, out);
            out.push_str("    jalr zero, 0(ra)\n");
        }
        MTerm::Unreachable => {
            out.push_str(&format!("{label}_trap:\n    jal zero, {label}_trap\n"));
        }
    }
}

fn emit_function(func: &MFunction, out: &mut String) {
    let name = &func.name;

    out.push_str(&format!(".globl {name}\n"));

    out.push_str(&format!(".type {name}, @function\n"));
    out.push_str(&format!(".p2align 2\n{name}:\n"));
    emit_stack_addr("sp", -(func.frame.size as i32), out);
    emit_saved(func, false, out);

    for block_id in 0..func.blocks.len() {
        emit_block(func, block_id, out);
    }

    out.push_str(&format!(".size {name}, .-{name}\n"));
}


pub fn module(module: &Module, funcs: &[MFunction]) -> String {
    let mut out = String::with_capacity(4096);
    emit_global(module, &mut out);
    out.push_str("\n.text\n");
    for func in funcs {
        emit_function(func, &mut out);
    }
    out
}

#[cfg(test)]
#[path = "emit_tests.rs"]
mod tests;
