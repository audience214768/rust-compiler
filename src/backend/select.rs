//! IR → MIR 的指令选择。M1 只覆盖直线代码，规则表在 M2 填。

use std::collections::HashMap;

use super::abi::{ARG_REGS, ZERO};
use super::mach::{AluOp, LoadOp, MBlock, MBlockId, MFunction, MOp, Operand, Reg, StackSlot, VReg};
use crate::ir::{
    BinOp, BlockId, CmpOp, ConstKind, FuncId, Function, GepIndex, InstKind, Module, Terminator,
    ValueId, ValueKind, MemLen
};

use crate::sema::TyKind;

/// 每函数一个实例：预处理表 + 选择状态。各表的建法见 `spec-mapping.md` §8.1。
struct Selector<'a> {
    module: &'a Module,
    func: &'a Function,

    /// IR 块 → MIR 块号（`out.blocks` 的下标）。
    block_index: HashMap<BlockId, MBlockId>,
    /// 按 `ValueId` 下标；指令结果与参数（参数记 entry）。
    def_block: Vec<Option<BlockId>>,
    /// 指令、终结指令、phi incoming 的总使用数。
    use_count: Vec<u32>,
    /// 值出现在某个 phi 的 incoming 里。
    phi_used: Vec<bool>,
    /// 有定义块之外的使用（phi incoming 记在前驱块）。
    outside: Vec<bool>,
    /// 调用者栈实参区字节数：`max(args.len() - 8) * 4`。
    outgoing: u32,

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

pub fn successors(t: &Terminator) -> Vec<BlockId> {
    match t {
        Terminator::Br(b) => vec![*b],
        Terminator::CondBr {
            then_branch,
            else_branch,
            ..
        } => vec![*then_branch, *else_branch],
        Terminator::Ret(_) | Terminator::Unreachable => Vec::new(),
    }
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
        Operand::Imm(0) => Reg::P(ZERO),
        Operand::Imm(imm) => {
            let dst = Reg::V(out.alloc_vreg());
            out.blocks[block.0].emit(MOp::Li { dst, imm });
            dst
        }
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

    let rs1 = match lhs {
        Operand::Reg(reg) => reg,
        Operand::Imm(imm) => operand_reg(out, mblock_id, Operand::Imm(imm)),
    };

    match rhs {
        Operand::Reg(reg) => out.blocks[mblock_id.0].emit(MOp::AluRR {
            op,
            rd: dst,
            rs1,
            rs2: reg,
        }),
        Operand::Imm(imm) => {
            let ri = match op {
                AluOp::Add | AluOp::And | AluOp::Or | AluOp::Xor | AluOp::Slt | AluOp::Sltu
                    if fits_imm12(imm) =>
                {
                    Some((op, imm))
                }
                AluOp::Sub => {
                    let neg = imm.wrapping_neg();
                    if fits_imm12(neg) {
                        Some((AluOp::Add, neg))
                    } else {
                        None
                    }
                }
                AluOp::Sll | AluOp::Srl | AluOp::Sra if (0..=31).contains(&imm) => Some((op, imm)),
                _ => None,
            };
            match ri {
                Some((op, imm)) => out.blocks[mblock_id.0].emit(MOp::AluRI {
                    op,
                    rd: dst,
                    rs1,
                    imm,
                }),
                None => {
                    let rs2 = operand_reg(out, mblock_id, Operand::Imm(imm));
                    out.blocks[mblock_id.0].emit(MOp::AluRR {
                        op,
                        rd: dst,
                        rs1,
                        rs2,
                    });
                }
            }
        }
    }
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
            outgoing: 0,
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
            ValueKind::Inst(_) | ValueKind::Param { .. } => Operand::Reg(Reg::V(VReg(v.0))),
            ValueKind::Global(_) => unreachable!("M2: 入口 La"),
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
            match &module.insts[inst_id.0].kind {
                InstKind::Alloca(ty_id) => {
                    let result = module.insts[inst_id.0].result.expect("alloca 有结果");
                    let size = module.tys.size_of(*ty_id);
                    self.out.frame.alloca.insert(
                        VReg(result.0),
                        StackSlot {
                            offset: self.outgoing + 52,
                            size,
                        },
                    );
                    self.out.blocks[mblock_id.0].emit(MOp::AddrOfSlot {
                        dst: Reg::V(VReg(result.0)),
                        slot: VReg(result.0),
                    });
                    self.outgoing = round_up(self.outgoing + size, module.tys.align_of(*ty_id));
                }
                InstKind::Binary { lhs, rhs, op } => {
                    self.use_value(ir_block, *lhs);
                    self.use_value(ir_block, *rhs);
                    let lhs = self.operand(*lhs);
                    let rhs = self.operand(*rhs);
                    let result = module.insts[inst_id.0].result.expect("binary 有结果");
                    emit_alu(
                        &mut self.out,
                        mblock_id,
                        translate_bin(op),
                        Reg::V(VReg(result.0)),
                        lhs,
                        rhs,
                    );
                }
                InstKind::Cmp { lhs, rhs, op } => {
                    self.use_value(ir_block, *lhs);
                    self.use_value(ir_block, *rhs);
                    let lhs = self.operand(*lhs);
                    let rhs = self.operand(*rhs);
                    let result = Reg::V(VReg(
                        module.insts[inst_id.0].result.expect("binary 有结果").0,
                    ));
                    match op {
                        CmpOp::Eq => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Xor, result, lhs, rhs);
                            emit_alu(
                                &mut self.out,
                                mblock_id,
                                AluOp::Sltu,
                                result,
                                Operand::Reg(result),
                                Operand::Imm(1),
                            );
                        }
                        CmpOp::Ne => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Xor, result, lhs, rhs);
                            emit_alu(
                                &mut self.out,
                                mblock_id,
                                AluOp::Sltu,
                                result,
                                Operand::Reg(Reg::P(ZERO)),
                                Operand::Reg(result),
                            );
                        }
                        CmpOp::Sge => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Slt, result, lhs, rhs);
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: result,
                                rs1: result,
                                imm: 1,
                            });
                        }
                        CmpOp::Sgt => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Slt, result, rhs, lhs);
                        }
                        CmpOp::Sle => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Slt, result, rhs, lhs);
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: result,
                                rs1: result,
                                imm: 1,
                            });
                        }
                        CmpOp::Slt => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Slt, result, lhs, rhs);
                        }
                        CmpOp::Uge => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Sltu, result, lhs, rhs);
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: result,
                                rs1: result,
                                imm: 1,
                            });
                        }
                        CmpOp::Ugt => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Sltu, result, rhs, lhs);
                        }
                        CmpOp::Ule => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Sltu, result, rhs, lhs);
                            self.out.blocks[block_id].emit(MOp::AluRI {
                                op: AluOp::Xor,
                                rd: result,
                                rs1: result,
                                imm: 1,
                            });
                        }
                        CmpOp::Ult => {
                            emit_alu(&mut self.out, mblock_id, AluOp::Sltu, result, lhs, rhs);
                        }
                    }
                }
                InstKind::Call { callee, args } => {
                    for i in 0..args.len() {
                        self.use_value(ir_block, args[i]);
                        if i < 8 {
                            self.out.blocks[block_id].emit(MOp::Copy {
                                dst: Reg::P(ARG_REGS[i]),
                                src: Reg::V(VReg(args[i].0)),
                            });
                        } else {
                            self.out.blocks[block_id].emit(MOp::StoreOutgoingArg {
                                src: Reg::V(VReg(args[i].0)),
                                index: i - 8,
                            });
                        }
                    }
                    let name = &self.module.funcs[callee.0].name;
                    self.out.blocks[mblock_id.0].emit(MOp::Call {
                        callee: name.strip_prefix('@').unwrap_or(name).to_string(),
                    });
                }
                InstKind::Gep {
                    pointee,
                    base,
                    steps,
                } => {
                    self.use_value(ir_block, *base);
                    let mut cur = *pointee;
                    let result = Reg::V(VReg(module.insts[inst_id.0].result.unwrap().0));
                    if let Some(imm) = self.const_i32(*base) {
                        self.out.blocks[block_id].emit(MOp::Li { dst: result, imm });
                    } else {
                        self.out.blocks[block_id].emit(MOp::Copy {
                            dst: result,
                            src: Reg::V(VReg(base.0)),
                        });
                    }
                    for step in steps.iter() {
                        match step {
                            GepIndex::Const(imm) => {
                                self.out.blocks[block_id].emit(MOp::AluRI {
                                    op: AluOp::Add,
                                    rd: result,
                                    rs1: result,
                                    imm: imm * module.tys.size_of(cur) as i32,
                                });
                            }
                            GepIndex::Value(value_id) => {
                                let tmp = self.out.alloc_vreg();
                                self.out.blocks[block_id].emit(MOp::AluRI {
                                    op: AluOp::Mul,
                                    rd: Reg::V(tmp),
                                    rs1: Reg::V(VReg(value_id.0)),
                                    imm: module.tys.size_of(cur) as i32,
                                })
                            }
                        }
                        match module.tys.kind_of(cur) {
                            TyKind::Array { elem, .. } => {
                                cur = elem;
                            }
                            TyKind::Struct(struct_id) => {
                                let struct_def = module.tys.struct_def(struct_id);
                                if let GepIndex::Const(imm) = step {
                                    cur = struct_def.fields[*imm as usize].1;
                                } else {
                                    unreachable!("struct should be index by const")
                                }
                            }
                            TyKind::Vec(inner) => {
                                if let GepIndex::Const(imm) = step {
                                    let usize_ty = module.tys.id_of(TyKind::Usize);
                                    match imm {
                                        0 => {
                                            cur = inner;
                                        }
                                        1 | 2 => {
                                            cur = usize_ty;
                                        }
                                        _ => {
                                            unreachable!("vec only have 3 field")
                                        }
                                    }
                                } else {
                                    unreachable!("vec should index by const")
                                }
                            }
                            _ => {
                                // must be the final step
                            }
                        }
                    }
                }
                InstKind::Load(value_id) => {
                    self.use_value(ir_block, *value_id);
                    self.out.blocks[block_id].emit(MOp::Load {
                        kind: LoadOp::Word,
                        rd: Reg::V(VReg(module.insts[inst_id.0].result.unwrap().0)),
                        base: Reg::V(VReg(value_id.0)),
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
                        let rd = Reg::P(ARG_REGS[i]);
                        match arg {
                            Operand::Reg(src) => {
                                self.out.blocks[mblock_id.0].emit(MOp::Copy { dst: rd, src })
                            }
                            Operand::Imm(imm) => {
                                self.out.blocks[mblock_id.0].emit(MOp::Li { dst: rd, imm })
                            }
                        }
                    }
                    self.out.blocks[mblock_id.0].emit(MOp::Call {
                        callee: "memcpy".to_string(),
                    });
                    self.out.has_calls = true;
                }
                InstKind::Nop => {}
                _ => todo!()
            }
        }
    }

    fn select(mut self) -> MFunction {
        let func = self.func;
        let module = self.module;

        for block_id in &func.blocks {
            self.block_index
                .insert(*block_id, MBlockId(self.out.blocks.len()));
            self.out.blocks.push(MBlock::new());
        }
        for block_id in &func.blocks {
            let from = self.block_index[block_id];
            for target in successors(&module.blocks[block_id.0].terminator) {
                let to = self.block_index[&target];
                self.out.blocks[from.0].succs.push(to);
                self.out.blocks[to.0].preds.push(from);
            }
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
        for i in 0..func.blocks.len() {
            self.select_block(i);
        }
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
}
