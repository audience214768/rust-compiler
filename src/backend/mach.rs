//! 机器 IR：指令选择之后的表示。块号是函数内下标，寄存器分配尚未来临。

use std::collections::HashMap;

use super::abi;

/// MIR 的块号：`func.blocks` 里的位置，不是 IR 的 `BlockId`。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct MBlockId(pub usize);

/// 虚拟寄存器：`VReg(v.0)` 的名字就是 IR 的 `ValueId`，临时值从 `module.values.len()` 起。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct VReg(pub usize);

/// 物理寄存器 `x0..x31`。
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct PReg(pub usize);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Reg {
    V(VReg),
    P(PReg),
}

/// 选择阶段解析后的操作数：寄存器，或可交给伪指令 `Li` 的 32 位立即数。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Operand {
    Reg(Reg),
    Imm(i32),
}

/// 寄存器在指令里的位置。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RegRole {
    Use,
    Def,
}

#[derive(Clone, Debug)]
pub struct MPhi {
    pub dst: VReg,
    pub incoming: Vec<(MBlockId, Operand)>,
}

#[derive(Clone, Debug)]
pub enum MOp {
    AluRR { op: AluOp, rd: Reg, rs1: Reg, rs2: Reg },
    /// `imm` 是有符号 12 位；`Sub` 常量由选择器归一成 `Add` + `-rhs`，`Sub` 不进入 `AluRI`。
    AluRI { op: AluOp, rd: Reg, rs1: Reg, imm: i32 },
    Load { kind: LoadOp, rd: Reg, base: Reg, off: i32 },
    Store { kind: StoreOp, rs: Reg, base: Reg, off: i32 },
    CondBr { cond: BrOp, rs1: Reg, rs2: Reg, then_bb: MBlockId, else_bb: MBlockId },
    Jump { target: MBlockId },
    Jalr { rd: Option<Reg>, base: Reg, off: i32 },
    /// 隐式 def 是全部 caller-saved；实参由紧邻的 `Copy` 写进 `a0..a7`。
    Call { callee: String },
    Ret,
    /// 伪指令：分配后同色省略，异色落地成 `addi`。
    Copy { dst: Reg, src: Operand },
    /// 伪指令：发射时展开成 `lui` + `addi`。
    Li { dst: Reg, imm: i32 },
    /// 伪指令：发射时展开成 `%hi` / `%lo`。
    La { dst: Reg, sym: String },
    AddrOfSlot { dst: Reg, slot: VReg },
    LoadIncomingArg { dst: Reg, index: usize },
    StoreOutgoingArg { src: Reg, index: usize },
    Unreachable,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AluOp {
    Add,  //+
    Sub,  //-
    And,  //&
    Or,   //|
    Xor,  //^
    Sll,  //<<
    Srl,  //>>
    Sra,  //>>
    Slt,  //<
    Sltu, //无符号<
    Mul,  //'*' 
    Div,  //'/'
    Divu, //无符号'/'
    Rem,  //'%'
    Remu, //无符号'%'
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LoadOp {
    Word,
    ByteU,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StoreOp {
    Word,
    Byte,
}

/// 选择阶段已把 `Sgt/Sle/Ugt/Ule` 归一成这六种。
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BrOp {
    Eq,
    Ne,
    Slt,
    Sge,
    Ult,
    Uge,
}

#[derive(Clone, Debug)]
pub struct MBlock {
    pub phis: Vec<MPhi>,
    pub insts: Vec<MOp>,
    pub preds: Vec<MBlockId>,
    pub succs: Vec<MBlockId>,
}

impl MBlock {
    pub fn new() -> MBlock {
        MBlock { 
            phis: Vec::new(), 
            insts: Vec::new(), 
            preds: Vec::new(), 
            succs: Vec::new(), 
        }
    }
    pub fn emit(&mut self, op: MOp) {
        self.insts.push(op);
    }
}

#[derive(Clone, Debug)]
pub struct MFunction {
    /// 已剥离前导 `@`。
    pub name: String,
    pub blocks: Vec<MBlock>,
    pub params: Vec<VReg>,
    /// 初始值 = `module.values.len()`。
    pub next_vreg: usize,
    pub frame: Frame,
    pub has_calls: bool,
}

impl MFunction {
    /// 临时 vreg 从 `next_vreg` 起，与 IR 的 `ValueId` 区间隔开。
    pub fn alloc_vreg(&mut self) -> VReg {
        let v = VReg(self.next_vreg);
        self.next_vreg += 1;
        v
    }
}

#[derive(Copy, Clone, Debug)]
pub struct StackSlot {
    pub offset: u32,
    pub size: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub alloca: HashMap<VReg, StackSlot>,
    pub spill: HashMap<VReg, i32>,
    pub callee_saved: Vec<PReg>,
    pub save_ra: bool,
    pub size: u32,
}

impl MOp {
    /// 枚举本条指令读写的寄存器（隐式寄存器也算）。活跃性、干涉图与 spill 重写都走这里。
    pub fn for_each_use_def(&self, mut use_: impl FnMut(Reg), mut def: impl FnMut(Reg)) {
        use MOp::*;
        match self {
            AluRR { rd, rs1, rs2, .. } => {
                use_(*rs1);
                use_(*rs2);
                def(*rd);
            }
            AluRI { rd, rs1, .. } => {
                use_(*rs1);
                def(*rd);
            }
            Load { rd, base, .. } => {
                use_(*base);
                def(*rd);
            }
            Store { rs, base, .. } => {
                use_(*rs);
                use_(*base);
            }
            CondBr { rs1, rs2, .. } => {
                use_(*rs1);
                use_(*rs2);
            }
            Jump { .. } | Ret | Unreachable => {}
            Jalr { rd, base, .. } => {
                use_(*base);
                match rd {
                    Some(Reg::P(reg)) if *reg == abi::RA => {
                        for &r in &abi::CALLER_SAVED {
                            def(Reg::P(r));
                        }
                    }
                    Some(reg) => def(*reg),
                    None => {}
                }
            }
            Call { .. } => {
                for &r in &abi::CALLER_SAVED {
                    def(Reg::P(r));
                }
            }
            Copy { dst, src } => {
                if let Operand::Reg(reg) = src {
                    use_(*reg);
                }
                def(*dst);
            }
            Li { dst, .. } | La { dst, .. } => def(*dst),
            AddrOfSlot { dst, .. } => {
                use_(Reg::P(abi::SP));
                def(*dst);
            }
            LoadIncomingArg { dst, .. } => {
                use_(Reg::P(abi::SP));
                def(*dst);
            }
            StoreOutgoingArg { src, .. } => {
                use_(Reg::P(abi::SP));
                use_(*src);
            }
        }
    }

    /// 可变地枚举显式寄存器操作数；隐式物理寄存器不出现，只读请用 `for_each_use_def`。
    pub fn for_each_reg_mut(&mut self, mut f: impl FnMut(RegRole, &mut Reg)) {
        use MOp::*;
        match self {
            AluRR { op: _, rd, rs1, rs2 } => {
                f(RegRole::Use, rs1);
                f(RegRole::Use, rs2);
                f(RegRole::Def, rd);
            }
            AluRI { op: _, rd, rs1, imm: _ } => {
                f(RegRole::Use, rs1);
                f(RegRole::Def, rd);
            }
            Load { kind: _, rd, base, off: _ } => {
                f(RegRole::Use, base);
                f(RegRole::Def, rd);
            }
            Store { kind: _, rs, base, off: _ } => {
                f(RegRole::Use, rs);
                f(RegRole::Use, base);
            }
            CondBr { cond: _, rs1, rs2, then_bb: _, else_bb: _ } => {
                f(RegRole::Use, rs1);
                f(RegRole::Use, rs2);
            }
            Jump { target: _ } | Ret | Unreachable => {}
            Jalr { rd, base, off: _ } => {
                f(RegRole::Use, base);
                if let Some(reg) = rd {
                    f(RegRole::Def, reg);
                }
            }
            Call { callee: _ } => {}
            Copy { dst, src } => {
                if let Operand::Reg(reg) = src {
                    f(RegRole::Use, reg);
                }
                f(RegRole::Def, dst);
            }
            Li { dst, imm: _ } => f(RegRole::Def, dst),
            La { dst, sym: _ } => f(RegRole::Def, dst),
            AddrOfSlot { dst, slot: _ } => f(RegRole::Def, dst),
            LoadIncomingArg { dst, index: _ } => f(RegRole::Def, dst),
            StoreOutgoingArg { src, index: _ } => f(RegRole::Use, src),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uses_defs(op: &MOp) -> (Vec<Reg>, Vec<Reg>) {
        let (mut uses, mut defs) = (Vec::new(), Vec::new());
        op.for_each_use_def(|r| uses.push(r), |r| defs.push(r));
        (uses, defs)
    }

    fn roles(op: &mut MOp) -> Vec<(RegRole, Reg)> {
        let mut out = Vec::new();
        op.for_each_reg_mut(|role, reg| out.push((role, *reg)));
        out
    }

    fn multiset(regs: Vec<Reg>) -> std::collections::HashMap<Reg, usize> {
        let mut m = std::collections::HashMap::new();
        for r in regs {
            *m.entry(r).or_insert(0) += 1;
        }
        m
    }

    #[test]
    fn copy_reads_operand_then_defines_dst() {
        let op = MOp::Copy { dst: Reg::V(VReg(1)), src: Operand::Reg(Reg::V(VReg(2))) };
        let (uses, defs) = uses_defs(&op);
        assert_eq!(uses, vec![Reg::V(VReg(2))]);
        assert_eq!(defs, vec![Reg::V(VReg(1))]);
    }

    #[test]
    fn call_defines_every_caller_saved_register() {
        let (uses, defs) = uses_defs(&MOp::Call { callee: "f".into() });
        assert!(uses.is_empty());
        let expected: Vec<Reg> = abi::CALLER_SAVED.iter().map(|&r| Reg::P(r)).collect();
        assert_eq!(defs, expected);
    }

    #[test]
    fn indirect_call_through_ra_clobbers_like_a_call() {
        let op = MOp::Jalr { rd: Some(Reg::P(abi::RA)), base: Reg::V(VReg(3)), off: 0 };
        let (uses, defs) = uses_defs(&op);
        assert_eq!(uses, vec![Reg::V(VReg(3))]);
        assert_eq!(defs.len(), abi::CALLER_SAVED.len());
    }

    #[test]
    fn stack_arg_store_reads_sp_and_source() {
        let op = MOp::StoreOutgoingArg { src: Reg::V(VReg(4)), index: 2 };
        let (uses, defs) = uses_defs(&op);
        assert_eq!(uses, vec![Reg::P(abi::SP), Reg::V(VReg(4))]);
        assert!(defs.is_empty());
    }

    #[test]
    fn roles_follow_use_def_order() {
        let r = |i| Reg::V(VReg(i));

        let mut alu = MOp::AluRR { op: AluOp::Add, rd: r(0), rs1: r(0), rs2: r(1) };
        assert_eq!(
            roles(&mut alu),
            vec![(RegRole::Use, r(0)), (RegRole::Use, r(1)), (RegRole::Def, r(0))]
        );

        let mut ri = MOp::AluRI { op: AluOp::Add, rd: r(1), rs1: r(2), imm: 7 };
        assert_eq!(roles(&mut ri), vec![(RegRole::Use, r(2)), (RegRole::Def, r(1))]);

        let mut load = MOp::Load { kind: LoadOp::Word, rd: r(1), base: r(2), off: 0 };
        assert_eq!(roles(&mut load), vec![(RegRole::Use, r(2)), (RegRole::Def, r(1))]);

        let mut store = MOp::Store { kind: StoreOp::Word, rs: r(1), base: r(2), off: 0 };
        assert_eq!(roles(&mut store), vec![(RegRole::Use, r(1)), (RegRole::Use, r(2))]);

        let mut br = MOp::CondBr {
            cond: BrOp::Eq,
            rs1: r(1),
            rs2: r(2),
            then_bb: MBlockId(3),
            else_bb: MBlockId(4),
        };
        assert_eq!(roles(&mut br), vec![(RegRole::Use, r(1)), (RegRole::Use, r(2))]);

        let mut copy_reg = MOp::Copy { dst: r(1), src: Operand::Reg(r(2)) };
        assert_eq!(roles(&mut copy_reg), vec![(RegRole::Use, r(2)), (RegRole::Def, r(1))]);

        let mut copy_imm = MOp::Copy { dst: r(1), src: Operand::Imm(5) };
        assert_eq!(roles(&mut copy_imm), vec![(RegRole::Def, r(1))]);

        let mut jalr = MOp::Jalr { rd: Some(r(1)), base: r(2), off: 0 };
        assert_eq!(roles(&mut jalr), vec![(RegRole::Use, r(2)), (RegRole::Def, r(1))]);

        let mut jalr_none = MOp::Jalr { rd: None, base: r(2), off: 0 };
        assert_eq!(roles(&mut jalr_none), vec![(RegRole::Use, r(2))]);
    }

    #[test]
    fn mut_visitor_skips_implicit_operands() {
        let mut call = MOp::Call { callee: "f".into() };
        assert!(roles(&mut call).is_empty());

        let mut jalr = MOp::Jalr { rd: Some(Reg::P(abi::RA)), base: Reg::V(VReg(3)), off: 0 };
        assert_eq!(
            roles(&mut jalr),
            vec![(RegRole::Use, Reg::V(VReg(3))), (RegRole::Def, Reg::P(abi::RA))]
        );

        let mut addr = MOp::AddrOfSlot { dst: Reg::V(VReg(1)), slot: VReg(9) };
        assert_eq!(roles(&mut addr), vec![(RegRole::Def, Reg::V(VReg(1)))]);

        let mut incoming = MOp::LoadIncomingArg { dst: Reg::V(VReg(1)), index: 3 };
        assert_eq!(roles(&mut incoming), vec![(RegRole::Def, Reg::V(VReg(1)))]);

        let mut outgoing = MOp::StoreOutgoingArg { src: Reg::V(VReg(1)), index: 3 };
        assert_eq!(roles(&mut outgoing), vec![(RegRole::Use, Reg::V(VReg(1)))]);
    }

    #[test]
    fn mut_and_use_def_do_not_drift() {
        let r = |i| Reg::V(VReg(i));
        let p = |i| Reg::P(PReg(i));
        let caller_saved = || abi::CALLER_SAVED.iter().copied().map(Reg::P).collect::<Vec<_>>();

        let cases: Vec<(MOp, Vec<Reg>, Vec<Reg>)> = vec![
            (MOp::AluRR { op: AluOp::Add, rd: r(0), rs1: r(1), rs2: r(2) }, vec![], vec![]),
            (MOp::AluRI { op: AluOp::Add, rd: r(0), rs1: r(1), imm: 1 }, vec![], vec![]),
            (MOp::Load { kind: LoadOp::Word, rd: r(0), base: r(1), off: 0 }, vec![], vec![]),
            (MOp::Store { kind: StoreOp::Word, rs: r(0), base: r(1), off: 0 }, vec![], vec![]),
            (
                MOp::CondBr {
                    cond: BrOp::Eq,
                    rs1: r(0),
                    rs2: r(1),
                    then_bb: MBlockId(0),
                    else_bb: MBlockId(1),
                },
                vec![],
                vec![],
            ),
            (MOp::Jump { target: MBlockId(0) }, vec![], vec![]),
            (MOp::Jalr { rd: None, base: r(0), off: 0 }, vec![], vec![]),
            (MOp::Jalr { rd: Some(r(0)), base: r(1), off: 0 }, vec![], vec![]),
            (
                MOp::Jalr { rd: Some(p(abi::RA.0)), base: r(0), off: 0 },
                vec![],
                abi::CALLER_SAVED
                    .iter()
                    .copied()
                    .filter(|&x| x != abi::RA)
                    .map(Reg::P)
                    .collect(),
            ),
            (MOp::Call { callee: "f".into() }, vec![], caller_saved()),
            (MOp::Ret, vec![], vec![]),
            (MOp::Copy { dst: r(0), src: Operand::Reg(r(1)) }, vec![], vec![]),
            (MOp::Copy { dst: p(0), src: Operand::Reg(r(1)) }, vec![], vec![]),
            (MOp::Copy { dst: r(0), src: Operand::Imm(1) }, vec![], vec![]),
            (MOp::Li { dst: r(0), imm: 1 }, vec![], vec![]),
            (MOp::La { dst: r(0), sym: "g".into() }, vec![], vec![]),
            (MOp::AddrOfSlot { dst: r(0), slot: VReg(1) }, vec![p(abi::SP.0)], vec![]),
            (MOp::LoadIncomingArg { dst: r(0), index: 0 }, vec![p(abi::SP.0)], vec![]),
            (MOp::StoreOutgoingArg { src: r(0), index: 0 }, vec![p(abi::SP.0)], vec![]),
            (MOp::Unreachable, vec![], vec![]),
        ];

        for (mut op, mut implicit_uses, mut implicit_defs) in cases {
            let (mut read_uses, mut read_defs) = (Vec::new(), Vec::new());
            op.for_each_use_def(|reg| read_uses.push(reg), |reg| read_defs.push(reg));

            let (mut written_uses, mut written_defs) = (Vec::new(), Vec::new());
            op.for_each_reg_mut(|role, reg| match role {
                RegRole::Use => written_uses.push(*reg),
                RegRole::Def => written_defs.push(*reg),
            });

            written_uses.append(&mut implicit_uses);
            written_defs.append(&mut implicit_defs);
            assert_eq!(multiset(written_uses), multiset(read_uses), "op = {op:?}");
            assert_eq!(multiset(written_defs), multiset(read_defs), "op = {op:?}");
        }
    }

    #[test]
    fn mutation_writes_through_to_every_explicit_reg() {
        let bump = |reg: &mut Reg| {
            if let Reg::V(v) = reg {
                *reg = Reg::P(PReg(v.0 + 10));
            }
        };

        let mut alu = MOp::AluRR {
            op: AluOp::Add,
            rd: Reg::V(VReg(0)),
            rs1: Reg::P(PReg(7)),
            rs2: Reg::V(VReg(2)),
        };
        alu.for_each_reg_mut(|_, reg| bump(reg));
        match alu {
            MOp::AluRR { rd, rs1, rs2, .. } => {
                assert_eq!(rd, Reg::P(PReg(10)));
                assert_eq!(rs1, Reg::P(PReg(7)));
                assert_eq!(rs2, Reg::P(PReg(12)));
            }
            _ => unreachable!(),
        }

        let mut copy = MOp::Copy { dst: Reg::V(VReg(0)), src: Operand::Reg(Reg::V(VReg(1))) };
        copy.for_each_reg_mut(|_, reg| bump(reg));
        match copy {
            MOp::Copy { dst, src } => {
                assert_eq!(dst, Reg::P(PReg(10)));
                assert_eq!(src, Operand::Reg(Reg::P(PReg(11))));
            }
            _ => unreachable!(),
        }
    }
}
