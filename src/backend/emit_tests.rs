use super::*;
use crate::backend::mach::{MBlock, MBlockId, PReg, StackSlot, VReg};

fn p(index: usize) -> Reg { Reg::P(PReg(index)) }

fn function() -> MFunction {
    let mut block = MBlock::new();
    block.term = MTerm::Ret { has_value: false };
    MFunction {
        name: "test".into(), blocks: vec![block], params: vec![], next_vreg: 0,
        frame: Frame { size: 64, ..Frame::default() }, has_calls: false,
    }
}

#[test]
fn immediate_expansion_reconstructs_signed_boundaries() {
    for imm in [i32::MIN, i32::MIN + 2048, -4097, -2049, -2048, -1, 0, 2047,
                2048, 4095, 4096, i32::MAX - 2047, i32::MAX] {
        let mut out = String::new();
        emit_li("t0", imm, &mut out);
        let mut value = 0i32;
        for line in out.lines() {
            let fields: Vec<_> = line.split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty()).collect();
            let immediate: i32 = fields.last().unwrap().parse().unwrap();
            match fields[0] {
                "lui" => {
                    assert!((0..=0xfffff).contains(&immediate));
                    value = immediate.wrapping_shl(12);
                }
                "addi" => {
                    assert!(fits_imm12(immediate));
                    if fields[2] == "zero" { value = 0; }
                    value = value.wrapping_add(immediate);
                }
                _ => panic!("unexpected instruction"),
            }
        }
        assert_eq!(value, imm, "{out}");
    }
}

#[test]
fn stack_pseudos_distinguish_alloca_incoming_and_outgoing() {
    let mut frame = Frame { size: 80, outgoing: 8, ..Frame::default() };
    frame.alloca.insert(VReg(9), StackSlot { offset: 4, size: 4 });
    let mut out = String::new();
    for op in [MOp::AddrOfSlot { dst: p(7), slot: VReg(9) },
               MOp::LoadIncomingArg { dst: p(7), index: 1 },
               MOp::StoreOutgoingArg { src: p(5), index: 1 }] {
        emit_inst(&op, &frame, &mut out);
    }
    assert_eq!(out, "    addi t2, sp, 64\n    lw t2, 84(sp)\n    sw t0, 4(sp)\n");
    frame.size = 4096;
    frame.outgoing = 2400;
    out.clear();
    for op in [MOp::AddrOfSlot { dst: p(7), slot: VReg(9) },
               MOp::LoadIncomingArg { dst: p(7), index: 0 },
               MOp::StoreOutgoingArg { src: p(5), index: 512 }] {
        emit_inst(&op, &frame, &mut out);
    }
    assert!(out.contains("add t2, sp, t6\n"));
    assert!(out.contains("lw t2, 0(t6)\n"));
    assert!(out.contains("sw t0, 0(t6)\n"));
}

#[test]
fn sparse_saved_registers_use_fixed_slots_and_entry_follows_prologue() {
    let mut func = function();
    func.frame.outgoing = 2400;
    func.frame.size = 4096;
    func.frame.callee_saved = vec![PReg(9), PReg(27)];
    func.has_calls = true;
    let mut out = String::new();
    emit_function(&func, &mut out);
    let entry = out.find(".Ltest_BB0:\n").unwrap();
    assert!(out[..entry].contains("sw ra, 0(t6)"));
    assert!(out[entry..].contains("lw ra, 0(t6)"));
    assert!(out.contains("addi t6, t6, -1692")); // s1: 2400 + 4
    assert!(out.contains("addi t6, t6, -1652")); // s11: 2400 + 44
    assert!(out.contains("addi t6, t6, -1648")); // ra: 2400 + 48
    assert_eq!(out.matches("sw s1,").count(), 1);
    assert_eq!(out.matches("lw s1,").count(), 1);
    assert!(out.contains("add sp, sp, t6\n    jalr zero, 0(ra)"));
}

#[test]
fn conditions_branch_locally_before_jumping_to_cfg_targets() {
    let mut func = function();
    for (cond, inverse) in [(BrOp::Eq, "bne"), (BrOp::Ne, "beq"),
                          (BrOp::Slt, "bge"), (BrOp::Sge, "blt"),
                          (BrOp::Ult, "bgeu"), (BrOp::Uge, "bltu")] {
        func.blocks[0].term = MTerm::CondBr {
            cond, rs1: p(5), rs2: p(6), then_bb: MBlockId(1), else_bb: MBlockId(2),
        };
        let mut out = String::new();
        emit_block(&func, 0, &mut out);
        assert!(out.contains(&format!("{inverse} t0, t1, .Ltest_BB0_else\n")));
        assert!(out.contains("jal zero, .Ltest_BB1\n.Ltest_BB0_else:\n    jal zero, .Ltest_BB2\n"));
    }
}

#[test]
fn calls_and_global_addresses_use_real_instructions() {
    let mut out = String::new();
    let frame = Frame::default();
    for op in [MOp::Call { callee: "@callee".into(), reg_args: 0 },
               MOp::La { dst: p(5), sym: "@object".into() },
               MOp::Copy { dst: p(5), src: p(5) }] {
        emit_inst(&op, &frame, &mut out);
    }
    assert_eq!(out, concat!(
        "    lui ra, %hi(callee)\n    jalr ra, %lo(callee)(ra)\n",
        "    lui t0, %hi(object)\n    addi t0, t0, %lo(object)\n",
    ));
}

#[test]
#[should_panic(expected = "unallocated")]
fn rejects_virtual_registers_at_emission() {
    emit_inst(&MOp::Li { dst: Reg::V(VReg(0)), imm: 0 }, &Frame::default(), &mut String::new());
}

#[test]
#[should_panic(expected = "outgoing argument outside frame")]
fn rejects_outgoing_arguments_outside_reserved_area() {
    emit_inst(&MOp::StoreOutgoingArg { src: p(5), index: 0 }, &Frame::default(), &mut String::new());
}

fn lower(source: &str) -> Module {
    let ast = crate::frontend::parser::parse_crate(source.as_bytes()).unwrap();
    let checked = crate::sema::check(&ast, source.as_bytes()).unwrap();
    crate::ir::lower::program(&ast, source.as_bytes(), checked)
}

fn emitted_bytes(out: &str) -> Vec<u8> {
    out.lines().filter_map(|line| line.trim().strip_prefix(".byte "))
        .flat_map(|line| line.split(',').map(|byte| byte.trim().parse::<u8>().unwrap()))
        .collect()
}

#[test]
fn multiple_runtime_globals_keep_labels_and_terminators_separate() {
    let module = lower("fn main() { print_i32(get_i32()); println_i32(2); }");
    assert_eq!(module.globals.len(), 2);
    let mut out = String::new();
    emit_global(&module, &mut out);
    assert!(out.starts_with(".section .rodata\n"));
    assert!(!out.contains(".globl"));
    let mut expected = Vec::new();
    for global in &module.globals {
        let label = format!("{}:", abi::sym(&global.name));
        assert_eq!(out.lines().filter(|line| *line == label).count(), 1);
        let ConstKind::Bytes(bytes) = &module.consts[global.init.0].kind else { unreachable!() };
        expected.extend(bytes);
    }
    assert_eq!(emitted_bytes(&out), expected);
    assert_eq!(expected.len(), 7); // "%d\0" 与 "%d\n\0"，没有额外补零。
}

#[test]
fn byte_globals_preserve_binary_data_and_external_visibility() {
    let mut module = lower("fn main() { print_i32(0); }");
    let bytes: Vec<u8> = (0..=255).collect();
    let global = &mut module.globals[0];
    global.linkage = Linkage::External;
    global.ty = crate::ir::IrTy::Bytes(bytes.len() as u32);
    module.consts[global.init.0].ty = global.ty;
    module.consts[global.init.0].kind = ConstKind::Bytes(bytes.clone());
    let name = abi::sym(&global.name).to_string();
    let mut out = String::new();
    emit_global(&module, &mut out);
    assert!(out.contains(&format!(".globl {name}\n")));
    assert_eq!(emitted_bytes(&out), bytes);
}

#[test]
fn empty_global_list_emits_no_data_section() {
    let module = lower("fn main() {}");
    assert!(module.globals.is_empty());
    let mut out = String::from("prefix\n");
    emit_global(&module, &mut out);
    assert_eq!(out, "prefix\n");
}
