//! IR → MIR 的急切指令选择；地址与比较折叠规则留到 M2。

use std::cmp::max;
use std::collections::{BTreeSet, HashMap};

use super::abi::{ARG_REGS, ZERO};
use super::mach::{
    AluOp, LoadOp, MBlock, MBlockId, MFunction, MOp, Operand, Reg, StackSlot, VReg,
    MPhi, MTerm, BrOp, StoreOp
};
use crate::ir::{
    BinOp, BlockId, CmpOp, ConstKind, FuncId, Function, GepIndex, InstKind, IrTy, MemLen, Module, Terminator, UnOp, ValueId, ValueKind
};

use crate::sema::TyKind;

/// 每函数一个实例：预处理表 + 选择状态。各表的建法见 `spec-mapping.md` §8.1。
struct Selector<'a> {
    module: &'a Module,
    func: &'a Function,

    /// IR 块 → MIR 块号（`out.blocks` 的下标）。
    block_index: HashMap<BlockId, MBlockId>,
    phi_used: Vec<bool>,
    outside: Vec<bool>,
    def_block: Vec<Option<BlockId>>,
    use_count: Vec<u32>,
    /// 正在构建的 MIR。
    out: MFunction,
    /// 定义已经发出的 IR 值。
    materialized: Vec<bool>,
}

pub fn function(module: &Module, func_id: FuncId) -> MFunction {
    Selector::new(module, func_id).select()
}

fn round_up(x: u32, a: u32) -> u32 {
    (x + a - 1) / a * a
}

fn translate_bin(op: &BinOp) -> AluOp {
    match op {
        BinOp::Add => AluOp::Add,
        BinOp::And => AluOp::And,
        BinOp::Ashr => AluOp::Sra,
        BinOp::LShr => AluOp::Srl,
        BinOp::Mul => AluOp::Mul,
        BinOp::Or => AluOp::Or,
        BinOp::SDiv => AluOp::Div,
        BinOp::UDiv => AluOp::Divu,
        BinOp::SRem => AluOp::Rem,
        BinOp::URem => AluOp::Remu,
        BinOp::Shl => AluOp::Sll,
        BinOp::Sub => AluOp::Sub,
        BinOp::Xor => AluOp::Xor,
    }
}

fn fits_imm12(imm: i32) -> bool {
    (-2048..=2047).contains(&imm)
}

fn operand_reg(out: &mut MFunction, block: MBlockId, operand: Operand) -> Reg {
    match operand {
        Operand::Reg(reg) => reg,
        Operand::Imm(imm) => imm_reg(out, block, imm),
    }
}

fn imm_reg(out: &mut MFunction, block: MBlockId, imm: i32) -> Reg {
    if imm == 0 {
        return Reg::P(ZERO);
    }
    let dst = Reg::V(out.alloc_vreg());
    out.blocks[block.0].emit(MOp::Li { dst, imm });
    dst
}

fn emit_alu_rr(out: &mut MFunction, block: MBlockId, op: AluOp, dst: Reg, rs1: Reg, rs2: Reg) {
    out.blocks[block.0].emit(MOp::AluRR { op, rd: dst, rs1, rs2 });
}

fn emit_alu_imm(out: &mut MFunction, block: MBlockId, op: AluOp, dst: Reg, rs1: Reg, imm: i32) {
    let ri = match op {
        AluOp::Add | AluOp::And | AluOp::Or | AluOp::Xor | AluOp::Slt | AluOp::Sltu
            if fits_imm12(imm) => Some((op, imm)),
        AluOp::Sub => {
            let imm = imm.wrapping_neg();
            fits_imm12(imm).then_some((AluOp::Add, imm))
        }
        AluOp::Sll | AluOp::Srl | AluOp::Sra if (0..=31).contains(&imm) => Some((op, imm)),
        _ => None,
    };
    if let Some((op, imm)) = ri {
        out.blocks[block.0].emit(MOp::AluRI { op, rd: dst, rs1, imm });
    } else {
        let rs2 = imm_reg(out, block, imm);
        emit_alu_rr(out, block, op, dst, rs1, rs2);
    }
}

fn emit_alu(
    out: &mut MFunction,
    mblock_id: MBlockId,
    op: AluOp,
    dst: Reg,
    lhs: Operand,
    rhs: Operand,
) {
    let commutative = matches!(
        op,
        AluOp::Add | AluOp::And | AluOp::Or | AluOp::Xor | AluOp::Mul
    );
    let (lhs, rhs) = if commutative {
        match (lhs, rhs) {
            (Operand::Imm(imm), Operand::Reg(reg)) => (Operand::Reg(reg), Operand::Imm(imm)),
            pair => pair,
        }
    } else {
        (lhs, rhs)
    };

    let rs1 = operand_reg(out, mblock_id, lhs);

    match rhs {
        Operand::Reg(rs2) => emit_alu_rr(out, mblock_id, op, dst, rs1, rs2),
        Operand::Imm(imm) => {
            if !emit_const_division(out, mblock_id, op, dst, rs1, imm) {
                emit_alu_imm(out, mblock_id, op, dst, rs1, imm);
            }
        }
    }
}

/// 搜索向上取整的倒数乘数。signed 的精度按 31 位幅值计算。
/// Granlund–Montgomery, PLDI 1994, 定理 4.2 和 5.1。
fn division_multiplier(divisor: u32, signed: bool) -> (u64, i32) {
    let divisor = u128::from(divisor);
    let bits = 32 - u32::from(signed);
    for shift in u32::from(signed)..=bits {
        let scale = 1u128 << (bits + shift);
        let multiplier = scale / divisor + 1;
        if multiplier * divisor - scale <= 1u128 << shift {
            return (multiplier as u64, (bits + shift - 32) as i32);
        }
    }
    unreachable!("nonzero divisor must admit a multiplier")
}

fn emit_const_division(
    out: &mut MFunction,
    block: MBlockId,
    op: AluOp,
    dst: Reg,
    lhs: Reg,
    divisor: i32,
) -> bool {
    let (signed, remainder) = match op {
        AluOp::Div => (true, false),
        AluOp::Divu => (false, false),
        AluOp::Rem => (true, true),
        AluOp::Remu => (false, true),
        _ => return false,
    };
    if divisor == 0 {
        return false;
    }

    let magnitude = if signed { divisor.unsigned_abs() } else { divisor as u32 };
    let negate = signed && divisor < 0;
    if magnitude == 1 {
        let zero = Reg::P(ZERO);
        match (remainder, negate) {
            (true, _) => out.blocks[block.0].emit(MOp::Copy { dst, src: zero }),
            (false, true) => emit_alu_rr(out, block, AluOp::Sub, dst, zero, lhs),
            (false, false) => out.blocks[block.0].emit(MOp::Copy { dst, src: lhs }),
        }
        return true;
    }

    let power_of_two = magnitude.is_power_of_two();
    let shift = magnitude.trailing_zeros() as i32;
    if power_of_two && !signed && remainder {
        emit_alu_imm(out, block, AluOp::And, dst, lhs, (magnitude - 1) as i32);
        return true;
    }

    let quotient = if remainder { Reg::V(out.alloc_vreg()) } else { dst };
    let shift_op = if signed { AluOp::Sra } else { AluOp::Srl };
    if power_of_two {
        let dividend = if signed {
            emit_alu_imm(out, block, AluOp::Sra, quotient, lhs, 31);
            emit_alu_imm(out, block, AluOp::Srl, quotient, quotient, 32 - shift);
            emit_alu_rr(out, block, AluOp::Add, quotient, lhs, quotient);
            quotient
        } else {
            lhs
        };
        emit_alu_imm(out, block, shift_op, quotient, dividend, shift);
    } else {
        let (multiplier, mut shift) = division_multiplier(magnitude, signed);
        let magic = multiplier as i32;
        let mul_op = if signed { AluOp::Mulh } else { AluOp::Mulhu };
        emit_alu_imm(out, block, mul_op, quotient, lhs, magic);

        if signed && magic < 0 {
            emit_alu_rr(out, block, AluOp::Add, quotient, quotient, lhs);
        } else if multiplier > u64::from(u32::MAX) {
            let delta = Reg::V(out.alloc_vreg());
            emit_alu_rr(out, block, AluOp::Sub, delta, lhs, quotient);
            emit_alu_imm(out, block, AluOp::Srl, delta, delta, 1);
            emit_alu_rr(out, block, AluOp::Add, quotient, quotient, delta);
            shift -= 1;
        }
        if shift != 0 {
            emit_alu_imm(out, block, shift_op, quotient, quotient, shift);
        }
        if signed {
            let negative = Reg::V(out.alloc_vreg());
            emit_alu_imm(out, block, AluOp::Srl, negative, lhs, 31);
            emit_alu_rr(out, block, AluOp::Add, quotient, quotient, negative);
        }
    }

    if remainder {
        let (op, imm) = if power_of_two {
            (AluOp::Sll, shift)
        } else {
            (AluOp::Mul, magnitude as i32)
        };
        emit_alu_imm(out, block, op, quotient, quotient, imm);
        emit_alu_rr(out, block, AluOp::Sub, dst, lhs, quotient);
    } else if negate {
        emit_alu_rr(out, block, AluOp::Sub, dst, Reg::P(ZERO), quotient);
    }
    true
}

impl<'a> Selector<'a> {
    /// 初始化选择状态与 `out` 外壳（预处理扫描待补）。
    fn new(module: &'a Module, func_id: FuncId) -> Self {
        let func = &module.funcs[func_id.0];
        let n = module.values.len();
        Selector {
            module,
            func,
            block_index: HashMap::new(),
            def_block: vec![None; n],
            use_count: vec![0; n],
            phi_used: vec![false; n],
            outside: vec![false; n],
            out: MFunction {
                name: func
                    .name
                    .strip_prefix('@')
                    .unwrap_or(&func.name)
                    .to_string(),
                blocks: Vec::new(),
                params: Vec::new(),
                next_vreg: n,
                frame: Default::default(),
                has_calls: false,
            },
            materialized: vec![false; n],
        }
    }

    fn const_i32(&self, value_id: ValueId) -> Option<i32> {
        let ValueKind::Const(const_id) = &self.module.values[value_id.0].kind else {
            return None;
        };
        match &self.module.consts[const_id.0].kind {
            ConstKind::Int(i) => Some(*i),
            ConstKind::Zero | ConstKind::Null => Some(0),
            ConstKind::Aggregate(_) | ConstKind::Bytes(_) => None,
        }
    }

    fn operand(&self, v: ValueId) -> Operand {
        match &self.module.values[v.0].kind {
            ValueKind::Const(_) => Operand::Imm(self.const_i32(v).expect("标量常量")),
            ValueKind::Inst(_) | ValueKind::Param { .. } | ValueKind::Global(_) =>
                Operand::Reg(Reg::V(VReg(v.0))),
        }
    }

    fn reg_of(&mut self, block: MBlockId, v: ValueId) -> Reg {
        let operand = self.operand(v);
        operand_reg(&mut self.out, block, operand)
    }

    fn use_value(&mut self, block: BlockId, value_id: ValueId) {
        if let Some(def_block) = self.def_block[value_id.0] {
            if block != def_block {
                self.outside[value_id.0] = true;
            }
        }
    }

    fn select_block(&mut self, block_id: usize) {
        let module = self.module;
        let func = self.func;
        let ir_block = func.blocks[block_id];
        let mblock_id = self.block_index[&ir_block];
        for inst_id in &module.blocks[ir_block.0].insts {
            let result = module.insts[inst_id.0].result;
            match &module.insts[inst_id.0].kind {
                InstKind::Alloca(ty_id) => {
                    let size = module.tys.size_of(*ty_id);
                    self.out.frame.size = round_up(self.out.frame.size, module.tys.align_of(*ty_id));
                    self.out.frame.alloca.insert(
                        VReg(result.unwrap().0),
                        StackSlot {
                            offset: self.out.frame.size,
                            size,
                        },
                    );
                    self.out.blocks[mblock_id.0].emit(MOp::AddrOfSlot {
                        dst: Reg::V(VReg(result.unwrap().0)),
                        slot: VReg(result.unwrap().0),
                    });
                    self.out.frame.size = self.out.frame.size + size;
                }
                InstKind::Binary { lhs, rhs, op } => {
                    self.use_value(ir_block, *lhs);
                    self.use_value(ir_block, *rhs);
                    let lhs = self.operand(*lhs);
                    let rhs = self.operand(*rhs);
                    emit_alu(
                        &mut self.out,
                        mblock_id,
                        translate_bin(op),
                        Reg::V(VReg(result.unwrap().0)),
                        lhs,
                        rhs,
                    );
                }
                InstKind::Cmp { lhs, rhs, op } => {
                    self.use_value(ir_block, *lhs);
                    self.use_value(ir_block, *rhs);
                    let lhs = self.operand(*lhs);
                    let rhs = self.operand(*rhs);
                    match op {
                        CmpOp::Eq => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Xor, 
                                Reg::V(VReg(result.unwrap().0)), 
                                lhs, 
                                rhs);
                            emit_alu(
                                &mut self.out,
                                mblock_id,
                                AluOp::Sltu,
                                Reg::V(VReg(result.unwrap().0)),
                                Operand::Reg(Reg::V(VReg(result.unwrap().0))),
                                Operand::Imm(1),
                            );
                        }
                        CmpOp::Ne => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Xor, 
                                Reg::V(VReg(result.unwrap().0)), 
                                lhs, 
                                rhs
                            );
                            emit_alu(
                                &mut self.out,
                                mblock_id,
                                AluOp::Sltu,
                                Reg::V(VReg(result.unwrap().0)),
                                Operand::Reg(Reg::P(ZERO)),
                                Operand::Reg(Reg::V(VReg(result.unwrap().0))),
                            );
                        }
                        CmpOp::Sge => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Slt, 
                                Reg::V(VReg(result.unwrap().0)), 
                                lhs, 
                                rhs
                            );
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: Reg::V(VReg(result.unwrap().0)),
                                rs1: Reg::V(VReg(result.unwrap().0)),
                                imm: 1,
                            });
                        }
                        CmpOp::Sgt => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Slt, 
                                Reg::V(VReg(result.unwrap().0)), 
                                rhs, 
                                lhs
                            );
                        }
                        CmpOp::Sle => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Slt, 
                                Reg::V(VReg(result.unwrap().0)), 
                                rhs, 
                                lhs
                            );
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: Reg::V(VReg(result.unwrap().0)),
                                rs1: Reg::V(VReg(result.unwrap().0)),
                                imm: 1,
                            });
                        }
                        CmpOp::Slt => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Slt, 
                                 Reg::V(VReg(result.unwrap().0)), 
                                lhs, 
                                rhs);
                        }
                        CmpOp::Uge => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Sltu, 
                                Reg::V(VReg(result.unwrap().0)), 
                                lhs, 
                                rhs
                            );
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: Reg::V(VReg(result.unwrap().0)),
                                rs1: Reg::V(VReg(result.unwrap().0)),
                                imm: 1,
                            });
                        }
                        CmpOp::Ugt => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Sltu, 
                                Reg::V(VReg(result.unwrap().0)), 
                                rhs, 
                                lhs
                            );
                        }
                        CmpOp::Ule => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Sltu, 
                                Reg::V(VReg(result.unwrap().0)), 
                                rhs, 
                                lhs
                            );
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: Reg::V(VReg(result.unwrap().0)),
                                rs1: Reg::V(VReg(result.unwrap().0)),
                                imm: 1,
                            });
                        }
                        CmpOp::Ult => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Sltu, 
                                Reg::V(VReg(result.unwrap().0)), 
                                lhs, 
                                rhs
                            );
                        }
                    }
                }
                InstKind::Call { callee, args } => {
                    for i in 0..args.len() {
                        self.use_value(ir_block, args[i]);
                        if i < 8 {
                            let src = self.operand(args[i]);
                            self.out.blocks[block_id].emit(MOp::assign(Reg::P(ARG_REGS[i]), src));
                        } else {
                            let src = self.reg_of(mblock_id, args[i]);
                            self.out.blocks[block_id].emit(MOp::StoreOutgoingArg {
                                src,
                                index: i - 8,
                            });
                        }
                    }
                    self.out.frame.outgoing = max(self.out.frame.outgoing, args.len().saturating_sub(8) as u32 * 4);
                    self.out.has_calls = true;
                    let name = &self.module.funcs[callee.0].name;
                    self.out.blocks[mblock_id.0].emit(MOp::Call {
                        callee: name.strip_prefix('@').unwrap_or(name).to_string(),
                        reg_args: args.len().min(ARG_REGS.len()),
                    });
                    if let Some(result) = result {
                        self.out.blocks[mblock_id.0].emit(MOp::Copy {
                            dst: Reg::V(VReg(result.0)),
                            src: Reg::P(ARG_REGS[0]),
                        });
                    }
                }
                InstKind::Gep {
                    pointee,
                    base,
                    steps,
                } => {
                    self.use_value(ir_block, *base);
                    let mut cur = *pointee;
                    let dst = Reg::V(VReg(result.unwrap().0));
                    let base = self.operand(*base);
                    self.out.blocks[mblock_id.0].emit(MOp::assign(dst, base));
                    for (index, step) in steps.iter().enumerate() {
                        let stride = if index == 0 {
                            module.tys.size_of(cur)
                        } else {
                            match module.tys.kind_of(cur) {
                                TyKind::Array { elem, .. } => {
                                    cur = elem;
                                    module.tys.size_of(cur)
                                }
                                TyKind::Struct(struct_id) => {
                                    let GepIndex::Const(field) = step else { unreachable!("struct field index") };
                                    let def = module.tys.struct_def(struct_id);
                                    let offset = def.offsets[*field as usize] as i32;
                                    cur = def.fields[*field as usize].1;
                                    emit_alu(&mut self.out, mblock_id, AluOp::Add, dst,
                                        Operand::Reg(dst), Operand::Imm(offset));
                                    continue;
                                }
                                TyKind::Vec(inner) => {
                                    let GepIndex::Const(field) = step else { unreachable!("vec field index") };
                                    assert!((0..=2).contains(field));
                                    cur = if *field == 0 { inner } else { module.tys.id_of(TyKind::Usize) };
                                    emit_alu(&mut self.out, mblock_id, AluOp::Add, dst,
                                        Operand::Reg(dst), Operand::Imm(*field * 4));
                                    continue;
                                }
                                _ => unreachable!("GEP step requires an aggregate"),
                            }
                        };
                        let offset = match step {
                            GepIndex::Const(value) => Operand::Imm(value.wrapping_mul(stride as i32)),
                            GepIndex::Value(value) => {
                                let offset = Reg::V(self.out.alloc_vreg());
                                let value = self.operand(*value);
                                emit_alu(&mut self.out, mblock_id, AluOp::Mul, offset,
                                    value, Operand::Imm(stride as i32));
                                Operand::Reg(offset)
                            }
                        };
                        emit_alu(&mut self.out, mblock_id, AluOp::Add, dst, Operand::Reg(dst), offset);
                    }
                }
                InstKind::Load(value_id) => {
                    self.use_value(ir_block, *value_id);
                    let op = if IrTy::I1 == module.values[result.unwrap().0].ty {
                        LoadOp::ByteU
                    } else {
                        LoadOp::Word
                    };
                    let base = self.reg_of(mblock_id, *value_id);
                    self.out.blocks[block_id].emit(MOp::Load {
                        kind: op,
                        rd: Reg::V(VReg(result.unwrap().0)),
                        base,
                        off: 0,
                    });
                }
                InstKind::Memcpy { dst, src, len } => {
                    self.use_value(ir_block, *dst);
                    self.use_value(ir_block, *src);
                    let len = match len {
                        MemLen::Const(n) => Operand::Imm(*n as i32),
                        MemLen::Value(v) => {
                            self.use_value(ir_block, *v);
                            self.operand(*v)
                        }
                    };
                    let args = [self.operand(*dst), self.operand(*src), len];
                    for (i, arg) in args.into_iter().enumerate() {
                        self.out.blocks[block_id].emit(MOp::assign(Reg::P(ARG_REGS[i]), arg));
                    }
                    self.out.blocks[mblock_id.0].emit(MOp::Call {
                        callee: "memcpy".to_string(),
                        reg_args: args.len(),
                    });
                    self.out.has_calls = true;
                }
                InstKind::Phi { incomings } => {
                    let mut m_incoming = Vec::new();
                    for incoming in incomings.iter() {
                        m_incoming.push((self.block_index[&incoming.1], self.operand(incoming.0)));
                    }
                    self.out.blocks[block_id].phis.push(MPhi { 
                        dst: VReg(result.unwrap().0), 
                        incoming: m_incoming
                    });
                }
                InstKind::Store { ptr, value } => {
                    self.use_value(ir_block, *value);
                    let op = if IrTy::I1 == module.values[value.0].ty {
                        StoreOp::Byte
                    } else {
                        StoreOp::Word
                    };
                    let rs = self.reg_of(mblock_id, *value);
                    let base = self.reg_of(mblock_id, *ptr);
                    self.out.blocks[block_id].emit(MOp::Store { 
                        kind: op, 
                        rs,
                        base,
                        off: 0 
                    });
                }
                InstKind::Unary { op, value } => {
                    self.use_value(ir_block, *value);
                    let operand = self.operand(*value);
                    match op {
                        UnOp::Neg => {
                            emit_alu(
                                &mut self.out, 
                                mblock_id, 
                                AluOp::Sub, 
                                Reg::V(VReg(result.unwrap().0)), 
                                Operand::Reg(Reg::P(ZERO)), 
                                operand
                            );
                        }
                        UnOp::Not => {
                            let mask = if module.values[result.unwrap().0].ty == IrTy::I1 {
                                1
                            } else {
                                -1
                            };
                            emit_alu(
                                &mut self.out,
                                mblock_id,
                                AluOp::Xor,
                                Reg::V(VReg(result.unwrap().0)),
                                operand,
                                Operand::Imm(mask),
                            );
                        }
                    }
                }
                InstKind::Zext { value } => {
                    let operand = self.operand(*value);
                    self.out.blocks[block_id].emit(MOp::assign(
                        Reg::V(VReg(result.unwrap().0)), 
                        operand
                    ));
                }
                InstKind::Nop => {
                    //nothing need to do
                }
            }
        }
    }

    fn select_terminator(&mut self, block: BlockId) -> MTerm {
        let from = self.block_index[&block];
        match &self.module.blocks[block.0].terminator {
            Terminator::Br(target) => MTerm::Jump { target: self.block_index[target] },
            Terminator::CondBr { cond, then_branch, else_branch } => {
                let then_bb = self.block_index[then_branch];
                let else_bb = self.block_index[else_branch];
                if then_bb == else_bb {
                    MTerm::Jump { target: then_bb }
                } else {
                    self.use_value(block, *cond);
                    let rs1 = self.reg_of(from, *cond);
                    MTerm::CondBr {
                        cond: BrOp::Ne, rs1, rs2: Reg::P(ZERO), then_bb, else_bb,
                    }
                }
            }
            Terminator::Ret(value) => {
                if let Some(value) = value {
                    self.use_value(block, *value);
                    let src = self.operand(*value);
                    self.out.blocks[from.0].emit(MOp::assign(Reg::P(ARG_REGS[0]), src));
                }
                MTerm::Ret { has_value: value.is_some() }
            }
            Terminator::Unreachable => MTerm::Unreachable,
        }
    }

    fn select(mut self) -> MFunction {
        let func = self.func;

        for block_id in &func.blocks {
            for inst_id in &self.module.blocks[block_id.0].insts {
                if let Some(result) = self.module.insts[inst_id.0].result {
                    self.def_block[result.0] = Some(*block_id);
                }
            }
            self.block_index
                .insert(*block_id, MBlockId(self.out.blocks.len()));
            self.out.blocks.push(MBlock::new());
        }
        let entry = self.block_index[&func.blocks[0]];
        for i in 0..func.params.len() {
            self.out.params.push(VReg(func.params[i].0));
            let dst = Reg::V(self.out.params[i]);
            if i < 8 {
                self.out.blocks[entry.0].emit(MOp::Copy {
                    dst,
                    src: Reg::P(ARG_REGS[i]),
                });
            } else {
                self.out.blocks[entry.0].emit(MOp::LoadIncomingArg { dst, index: i - 8 });
            }
        }
        let mut globals = BTreeSet::new();
        for block in &func.blocks {
            let block = &self.module.blocks[block.0];
            for value in block.insts.iter().flat_map(|i| self.module.insts[i.0].kind.operands())
                .chain(block.terminator.operands()) {
                if matches!(self.module.values[value.0].kind, ValueKind::Global(_)) {
                    globals.insert(value.0);
                }
            }
        }
        for value in globals {
            let ValueKind::Global(global) = self.module.values[value].kind else { unreachable!() };
            self.out.blocks[entry.0].emit(MOp::La {
                dst: Reg::V(VReg(value)),
                sym: self.module.globals[global.0].name.trim_start_matches('@').to_string(),
            });
        }
        for i in 0..func.blocks.len() {
            self.select_block(i);
            let block = func.blocks[i];
            let from = self.block_index[&block];
            let term = self.select_terminator(block);
            let succs = term.successors();
            for &to in &succs {
                self.out.blocks[to.0].preds.push(from);
            }
            self.out.blocks[from.0].succs = succs;
            self.out.blocks[from.0].term = term;
        }
        self.out.frame.size += self.out.frame.outgoing + 52;
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::abi;

    fn mfunc(next_vreg: usize) -> MFunction {
        MFunction {
            name: "t".to_string(),
            blocks: vec![MBlock::new()],
            params: Vec::new(),
            next_vreg,
            frame: Default::default(),
            has_calls: false,
        }
    }

    fn alu(f: &mut MFunction, op: AluOp, lhs: Operand, rhs: Operand) {
        emit_alu(f, MBlockId(0), op, Reg::V(VReg(0)), lhs, rhs);
    }

    fn reg() -> Operand {
        Operand::Reg(Reg::V(VReg(1)))
    }

    fn only_ri(f: &MFunction) -> (&AluOp, &i32, &Reg) {
        match f.blocks[0].insts.as_slice() {
            [MOp::AluRI { op, imm, rs1, .. }] => (op, imm, rs1),
            other => panic!("expected one AluRI, got {other:?}"),
        }
    }

    fn li_then_rr(f: &MFunction) -> (i32, &AluOp) {
        match f.blocks[0].insts.as_slice() {
            [MOp::Li { imm, .. }, MOp::AluRR { op, .. }] => (*imm, op),
            other => panic!("expected Li + AluRR, got {other:?}"),
        }
    }

    #[test]
    fn reg_reg_uses_alu_rr() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Add, reg(), Operand::Reg(Reg::V(VReg(2))));
        assert!(matches!(
            f.blocks[0].insts.as_slice(),
            [MOp::AluRR { op: AluOp::Add, .. }]
        ));
        assert_eq!(f.next_vreg, 10);
    }

    #[test]
    fn imm12_uses_alu_ri() {
        for imm in [7, -2048] {
            let mut f = mfunc(10);
            alu(&mut f, AluOp::Add, reg(), Operand::Imm(imm));
            let (op, got, _) = only_ri(&f);
            assert_eq!(*op, AluOp::Add);
            assert_eq!(*got, imm);
            assert_eq!(f.next_vreg, 10);
        }
    }

    #[test]
    fn imm13_materializes_rhs() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Add, reg(), Operand::Imm(2048));
        let (imm, op) = li_then_rr(&f);
        assert_eq!(imm, 2048);
        assert_eq!(*op, AluOp::Add);
        assert_eq!(f.next_vreg, 11);
    }

    #[test]
    fn lhs_imm_commutes() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Add, Operand::Imm(5), reg());
        let (op, imm, rs1) = only_ri(&f);
        assert_eq!(*op, AluOp::Add);
        assert_eq!(*imm, 5);
        assert_eq!(*rs1, Reg::V(VReg(1)));
    }

    #[test]
    fn both_imm_materializes_lhs() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Add, Operand::Imm(5), Operand::Imm(10));
        match f.blocks[0].insts.as_slice() {
            [
                MOp::Li { imm: li, .. },
                MOp::AluRI {
                    op: AluOp::Add,
                    imm: 10,
                    ..
                },
            ] => {
                assert_eq!(*li, 5);
            }
            other => panic!("expected Li + AluRI, got {other:?}"),
        }
    }

    #[test]
    fn sub_imm_is_negated() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Sub, reg(), Operand::Imm(3));
        let (op, imm, _) = only_ri(&f);
        assert_eq!(*op, AluOp::Add);
        assert_eq!(*imm, -3);
    }

    #[test]
    fn sub_imm_min_falls_back_to_rr() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Sub, reg(), Operand::Imm(i32::MIN));
        let (imm, op) = li_then_rr(&f);
        assert_eq!(imm, i32::MIN);
        assert_eq!(*op, AluOp::Sub);
    }

    #[test]
    fn sub_lhs_imm_materializes() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Sub, Operand::Imm(3), reg());
        let (imm, op) = li_then_rr(&f);
        assert_eq!(imm, 3);
        assert_eq!(*op, AluOp::Sub);
    }

    #[test]
    fn shift_range_is_five_bits() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Sll, reg(), Operand::Imm(31));
        assert_eq!(*only_ri(&f).1, 31);

        let mut f = mfunc(10);
        alu(&mut f, AluOp::Sll, reg(), Operand::Imm(32));
        assert_eq!(li_then_rr(&f).0, 32);

        let mut f = mfunc(10);
        alu(&mut f, AluOp::Sll, Operand::Imm(1), reg());
        assert_eq!(li_then_rr(&f).0, 1);
    }

    #[test]
    fn mul_has_no_imm_form() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Mul, reg(), Operand::Imm(5));
        let (imm, op) = li_then_rr(&f);
        assert_eq!(imm, 5);
        assert_eq!(*op, AluOp::Mul);
    }

    #[test]
    fn mul_zero_uses_zero_register() {
        let mut f = mfunc(10);
        alu(&mut f, AluOp::Mul, reg(), Operand::Imm(0));
        match f.blocks[0].insts.as_slice() {
            [
                MOp::AluRR {
                    op: AluOp::Mul,
                    rs2: Reg::P(abi::ZERO),
                    ..
                },
            ] => {}
            other => panic!("expected AluRR with zero, got {other:?}"),
        }
        assert_eq!(f.next_vreg, 10);
    }

    #[test]
    fn operand_reg_zero_needs_no_instruction() {
        let mut f = mfunc(10);
        let r = operand_reg(&mut f, MBlockId(0), Operand::Imm(0));
        assert_eq!(r, Reg::P(abi::ZERO));
        assert!(f.blocks[0].insts.is_empty());
        assert_eq!(f.next_vreg, 10);
    }

    #[test]
    fn operand_reg_large_imm_allocates_temp() {
        let mut f = mfunc(10);
        let r = operand_reg(&mut f, MBlockId(0), Operand::Imm(9));
        assert_eq!(r, Reg::V(VReg(10)));
        assert!(matches!(
            f.blocks[0].insts.as_slice(),
            [MOp::Li { imm: 9, .. }]
        ));
        assert_eq!(f.next_vreg, 11);
    }

    fn lower(src: &str) -> Module {
        let ast = crate::frontend::parser::parse_crate(src.as_bytes()).unwrap();
        let checked = crate::sema::check(&ast, src.as_bytes()).unwrap();
        let mut module = crate::ir::lower::program(&ast, src.as_bytes(), checked);
        crate::passes::optimize(&mut module);
        module
    }

    fn function_id(module: &Module, name: &str) -> FuncId {
        FuncId(module.funcs.iter().position(|f| f.name == name).unwrap())
    }

    #[test]
    fn calls_record_only_register_arguments() {
        for count in [0, 1, 8, 12] {
            let params = (0..count).map(|i| format!("x{i}: i32")).collect::<Vec<_>>().join(", ");
            let args = (0..count).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
            let module = lower(&format!("fn f({params}) {{ println_i32(0); }} fn main() {{ f({args}); }}"));
            let func = function(&module, function_id(&module, "@__rx.main"));
            let calls: Vec<_> = func.blocks.iter().flat_map(|b| &b.insts).filter_map(|op| {
                if let MOp::Call { callee, reg_args } = op {
                    Some((callee.as_str(), *reg_args))
                } else { None }
            }).collect();
            assert_eq!(calls, vec![("__rx.f", count.min(ARG_REGS.len()))]);
        }
    }

    #[test]
    fn aggregate_calls_count_sret_and_memcpy_arguments_but_return_void() {
        let module = lower("struct S { x: i32 } fn make() -> S { S { x: 1 } }
            fn sink(s: S) {} fn main() { let s = make(); sink(s); }");
        let main = function(&module, function_id(&module, "@__rx.main"));
        let make = function(&module, function_id(&module, "@__rx.make"));
        let sink = function(&module, function_id(&module, "@__rx.sink"));
        let calls: Vec<_> = main.blocks.iter().flat_map(|b| &b.insts).filter_map(|op| {
            if let MOp::Call { callee, reg_args } = op {
                Some((callee.as_str(), *reg_args))
            } else { None }
        }).collect();
        assert!(calls.contains(&("__rx.make", 1)));
        assert!(calls.contains(&("__rx.sink", 1)));
        assert!(sink.blocks.iter().flat_map(|b| &b.insts).any(|op|
            matches!(op, MOp::Call { callee, reg_args: 3 } if callee == "memcpy")));
        for func in [&main, &make, &sink] {
            assert!(func.blocks.iter().any(|b| matches!(b.term, MTerm::Ret { has_value: false })));
            assert!(!func.blocks.iter().any(|b| matches!(b.term, MTerm::Ret { has_value: true })));
        }
    }

    #[test]
    fn load_width_follows_result_type() {
        for (src, expected) in [
            ("fn f(x: &bool) -> bool { *x } fn main() {}", LoadOp::ByteU),
            ("fn f(x: &i32) -> i32 { *x } fn main() {}", LoadOp::Word),
            ("fn f(x: &&i32) -> &i32 { *x } fn main() {}", LoadOp::Word),
        ] {
            let module = lower(src);
            let func = function(&module, function_id(&module, "@__rx.f"));
            let loads: Vec<_> = func.blocks.iter().flat_map(|b| &b.insts)
                .filter_map(|op| match op {
                    MOp::Load { kind, .. } => Some(*kind),
                    _ => None,
                }).collect();
            assert_eq!(loads, vec![expected], "{src}");
        }
    }

    // 仅解释这些单块取反用例的 MIR，核对实际返回的位模式。
    fn run_not_function(func: &MFunction, input: i32) -> i32 {
        assert_eq!(func.blocks.len(), 1);
        assert!(matches!(func.blocks[0].term, MTerm::Ret { has_value: true }));
        let mut regs = HashMap::from([
            (Reg::P(ZERO), 0),
            (Reg::P(ARG_REGS[0]), input),
        ]);
        for op in &func.blocks[0].insts {
            let (dst, value) = match op {
                MOp::Copy { dst, src } => (*dst, regs[src]),
                MOp::Li { dst, imm } => (*dst, *imm),
                MOp::AluRI { op: AluOp::Xor, rd, rs1, imm } => (*rd, regs[rs1] ^ imm),
                _ => panic!("unexpected instruction: {op:?}"),
            };
            regs.insert(dst, value);
        }
        regs[&Reg::P(ARG_REGS[0])]
    }

    #[test]
    fn boolean_not_flips_zero_and_one() {
        let module = lower("fn f(x: bool) -> bool { !x } fn main() {}");
        let func = function(&module, function_id(&module, "@__rx.f"));
        assert_eq!(run_not_function(&func, 0), 1);
        assert_eq!(run_not_function(&func, 1), 0);
    }

    #[test]
    fn integer_not_flips_all_bits() {
        for ty in ["i32", "u32"] {
            let module = lower(&format!("fn f(x: {ty}) -> {ty} {{ !x }} fn main() {{}}"));
            let func = function(&module, function_id(&module, "@__rx.f"));
            for input in [0, 1, -1, i32::MIN, i32::MAX] {
                assert_eq!(run_not_function(&func, input), !input, "{ty}: {input}");
            }
        }
    }

    #[test]
    fn constant_not_materializes_operand() {
        for (src, expected) in [
            ("fn f() -> bool { !true } fn main() {}", 0),
            ("fn f() -> bool { !false } fn main() {}", 1),
            ("fn f() -> i32 { !42 } fn main() {}", -43),
            ("fn f() -> u32 { !42u32 } fn main() {}", -43),
        ] {
            let module = lower(src);
            let func = function(&module, function_id(&module, "@__rx.f"));
            assert_eq!(run_not_function(&func, 0), expected, "{src}");
        }
    }

    fn assert_cfg(func: &MFunction) {
        for (index, block) in func.blocks.iter().enumerate() {
            assert_eq!(block.succs, block.term.successors());
            let mut expected: Vec<_> = func.blocks.iter().enumerate()
                .filter(|(_, pred)| pred.succs.contains(&MBlockId(index)))
                .map(|(pred, _)| MBlockId(pred)).collect();
            let mut actual = block.preds.clone();
            expected.sort_by_key(|block| block.0);
            actual.sort_by_key(|block| block.0);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn returns_select_value_moves_and_separate_terms() {
        let module = lower("fn constant() -> i32 { 42 } fn identity(x: i32) -> i32 { x } fn main() {}");
        let constant = function(&module, function_id(&module, "@__rx.constant"));
        assert!(matches!(constant.blocks[0].insts.as_slice(),
            [MOp::Li { dst: Reg::P(dst), imm: 42 }] if *dst == ARG_REGS[0]));
        let identity = function(&module, function_id(&module, "@__rx.identity"));
        assert!(matches!(identity.blocks[0].insts.last(),
            Some(MOp::Copy { dst: Reg::P(dst), src: Reg::V(src) })
                if *dst == ARG_REGS[0] && *src == identity.params[0]));
        let main = function(&module, function_id(&module, "@main"));
        for func in [&constant, &identity, &main] {
            assert!(matches!(func.blocks[0].term, MTerm::Ret { has_value: true }));
            assert_cfg(func);
        }
    }

    #[test]
    fn selected_branches_and_phis_work_together() {
        let module = lower("fn choose(c: bool) -> i32 { let mut x: i32 = 10; if c { x = 20; } x } fn main() {}");
        let mut func = function(&module, function_id(&module, "@__rx.choose"));
        assert!(func.blocks.iter().any(|block| !block.phis.is_empty()));
        assert!(func.blocks.iter().any(|block| matches!(block.term,
            MTerm::CondBr { cond: BrOp::Ne, rs2: Reg::P(ZERO), .. })));
        assert_cfg(&func);
        let original_blocks = func.blocks.len();
        crate::backend::phi::run(&mut func);
        assert!(func.blocks.iter().all(|block| block.phis.is_empty()));
        assert!(func.blocks.len() > original_blocks);
        assert_cfg(&func);
        assert!(func.blocks[original_blocks..].iter().all(|block|
            !block.insts.is_empty() && matches!(block.term, MTerm::Jump { .. })));
    }

    #[test]
    fn identical_branch_targets_have_one_cfg_edge() {
        let mut module = lower("fn choose(c: bool) { if c {} } fn main() {}");
        let id = function_id(&module, "@__rx.choose");
        let branch = module.funcs[id.0].blocks.iter().copied().find(|block|
            matches!(module.blocks[block.0].terminator, Terminator::CondBr { .. })).unwrap();
        if let Terminator::CondBr { then_branch, else_branch, .. } =
            &mut module.blocks[branch.0].terminator {
            *else_branch = *then_branch;
        }
        let func = function(&module, id);
        let index = module.funcs[id.0].blocks.iter().position(|block| *block == branch).unwrap();
        assert!(matches!(func.blocks[index].term, MTerm::Jump { .. }));
        assert_eq!(func.blocks[index].succs.len(), 1);
        assert_cfg(&func);
    }

    #[test]
    fn constant_condition_is_materialized_and_unreachable_is_preserved() {
        // 单测直接向指令选择传入常量条件，避免中端先把条件分支折成跳转。
        let src = b"fn choose() { if true {} } fn main() {}";
        let ast = crate::frontend::parser::parse_crate(src).unwrap();
        let checked = crate::sema::check(&ast, src).unwrap();
        let mut module = crate::ir::lower::program(&ast, src, checked);
        let id = function_id(&module, "@__rx.choose");
        let func = function(&module, id);
        let branch = func.blocks.iter().find(|block|
            matches!(block.term, MTerm::CondBr { .. })).unwrap();
        assert!(matches!(branch.insts.last(), Some(MOp::Li { imm: 1, .. })));
        let entry = module.funcs[id.0].blocks[0];
        module.blocks[entry.0].terminator = Terminator::Unreachable;
        let func = function(&module, id);
        assert!(matches!(func.blocks[0].term, MTerm::Unreachable));
        assert!(func.blocks[0].succs.is_empty());
        assert_cfg(&func);
    }

}
