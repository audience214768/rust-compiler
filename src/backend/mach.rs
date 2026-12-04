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
    /// `reg_args` 在 0..=8 内；隐式 use 是前 reg_args 个参数寄存器，def 是全部 caller-saved。
    Call { callee: String, reg_args: usize },
    /// 伪指令：分配后同色省略，异色落地成 `addi`。立即数一律走 `Li`，`src` 恒为寄存器。
    Copy { dst: Reg, src: Reg },
    /// 伪指令：发射时展开成 `lui` + `addi`。
    Li { dst: Reg, imm: i32 },
    /// 伪指令：发射时展开成 `%hi` / `%lo`。
    La { dst: Reg, sym: String },
    AddrOfSlot { dst: Reg, slot: VReg },
    LoadIncomingArg { dst: Reg, index: usize },
    StoreOutgoingArg { src: Reg, index: usize },
}

/// 块的唯一终结指令；普通指令与 phi 复制保存在 MBlock.insts。
#[derive(Clone, Debug)]
pub enum MTerm {
    CondBr { cond: BrOp, rs1: Reg, rs2: Reg, then_bb: MBlockId, else_bb: MBlockId },
    Jump { target: MBlockId },
    /// `has_value` 为 true 时隐式读取 a0；聚合通过 sret 返回，记为 false。
    Ret { has_value: bool },
    Unreachable,
}

impl MTerm {
    pub fn successors(&self) -> Vec<MBlockId> {
        match self {
            Self::Jump { target } => vec![*target],
            Self::CondBr { then_bb, else_bb, .. } if then_bb != else_bb => {
                vec![*then_bb, *else_bb]
            }
            Self::CondBr { then_bb, .. } => vec![*then_bb],
            Self::Ret { .. } | Self::Unreachable => Vec::new(),
        }
    }

    /// 终结指令无 def；条件分支读取显式寄存器，有值返回隐式读取 a0。
    pub fn for_each_use_def(&self, mut use_: impl FnMut(Reg), _def: impl FnMut(Reg)) {
        match self {
            Self::CondBr { rs1, rs2, .. } => {
                use_(*rs1);
                use_(*rs2);
            }
            Self::Ret { has_value: true } => use_(Reg::P(abi::ARG_REGS[0])),
            _ => {}
        }
    }

    /// 只遍历显式寄存器；Ret 隐式读取的 a0 不参与改写。
    pub fn for_each_reg_mut(&mut self, mut f: impl FnMut(RegRole, &mut Reg)) {
        if let Self::CondBr { rs1, rs2, .. } = self {
            f(RegRole::Use, rs1);
            f(RegRole::Use, rs2);
        }
    }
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
    Mulh, //有符号乘积高 32 位
    Mulhu, //无符号乘积高 32 位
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
    pub term: MTerm,
    pub preds: Vec<MBlockId>,
    pub succs: Vec<MBlockId>,
}

impl MBlock {
    pub fn new() -> MBlock {
        MBlock { 
            phis: Vec::new(), 
            insts: Vec::new(), 
            term: MTerm::Unreachable,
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
    pub fn alloc_vreg(&mut self) -> VReg {
        let v = VReg(self.next_vreg);
        self.next_vreg += 1;
        v
    }
}

#[derive(Copy, Clone, Debug)]
pub struct StackSlot {
    /// 相对 alloca 区起点；实际地址为 sp + frame.outgoing + 52 + offset。
    pub offset: u32,
    pub size: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub alloca: HashMap<VReg, StackSlot>,
    /// 相对调整后 sp 的字节偏移。
    pub spill: HashMap<VReg, u32>,
    pub callee_saved: Vec<PReg>,
    /// select 中先累计 alloca 区大小，结束时加入区域前缀（用于存放调用函数的参数+寄存器保留）；分配后追加 spill，定帧后 16 对齐。
    pub size: u32,
    /// 本函数所有调用中最大的栈实参区字节数。
    pub outgoing: u32,
}

impl MOp {
    pub fn assign(dst: Reg, src: Operand) -> Self {
        match src {
            Operand::Imm(imm) => Self::Li {
                dst,
                imm,
            },
            Operand::Reg(src) => Self::Copy {
                dst,
                src,
            }
        }
    }
    /// 枚举本条指令读写的寄存器（隐式寄存器也算）。use表示会在这条指令中使用， def表示该寄存器在这条指令执行后会被修改（因此不单单是定义，call的caller-saved也属于def)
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
            Call { reg_args, .. } => {
                for &r in &abi::ARG_REGS[..*reg_args] {
                    use_(Reg::P(r));
                }
                for &r in &abi::CALLER_SAVED {
                    def(Reg::P(r));
                }
            }
            Copy { dst, src } => {
                use_(*src);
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

    //可变枚举寄存器，方便寄存器分配时进行指令改写。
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
            Call { .. } => {}
            Copy { dst, src } => {
                f(RegRole::Use, src);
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
    fn copy_reads_source_then_defines_dst() {
        let op = MOp::Copy { dst: Reg::V(VReg(1)), src: Reg::V(VReg(2)) };
        let (uses, defs) = uses_defs(&op);
        assert_eq!(uses, vec![Reg::V(VReg(2))]);
        assert_eq!(defs, vec![Reg::V(VReg(1))]);
    }

    #[test]
    fn call_reads_only_argument_registers_and_defines_every_caller_saved_register() {
        let expected: Vec<Reg> = abi::CALLER_SAVED.iter().map(|&r| Reg::P(r)).collect();
        for reg_args in 0..=abi::ARG_REGS.len() {
            let (uses, defs) = uses_defs(&MOp::Call { callee: "f".into(), reg_args });
            let args: Vec<_> = abi::ARG_REGS[..reg_args].iter().copied().map(Reg::P).collect();
            assert_eq!(uses, args);
            assert_eq!(defs, expected);
        }
    }

    #[test]
    fn returns_read_a0_only_for_value_returns() {
        for has_value in [false, true] {
            let mut term = MTerm::Ret { has_value };
            let (mut uses, mut defs) = (Vec::new(), Vec::new());
            term.for_each_use_def(|reg| uses.push(reg), |reg| defs.push(reg));
            assert_eq!(uses, if has_value { vec![Reg::P(abi::ARG_REGS[0])] } else { vec![] });
            assert!(defs.is_empty());
            assert!(term.successors().is_empty());
            term.for_each_reg_mut(|_, _| panic!("return has no explicit operands"));
        }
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


        let mut copy = MOp::Copy { dst: r(1), src: r(2) };
        assert_eq!(roles(&mut copy), vec![(RegRole::Use, r(2)), (RegRole::Def, r(1))]);
    }

    #[test]
    fn mut_visitor_skips_implicit_operands() {
        let mut call = MOp::Call { callee: "f".into(), reg_args: 3 };
        assert!(roles(&mut call).is_empty());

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
            (MOp::Call { callee: "f".into(), reg_args: 3 }, vec![p(10), p(11), p(12)], caller_saved()),
            (MOp::Copy { dst: r(0), src: r(1) }, vec![], vec![]),
            (MOp::Copy { dst: p(0), src: r(1) }, vec![], vec![]),
            (MOp::Li { dst: r(0), imm: 1 }, vec![], vec![]),
            (MOp::La { dst: r(0), sym: "g".into() }, vec![], vec![]),
            (MOp::AddrOfSlot { dst: r(0), slot: VReg(1) }, vec![p(abi::SP.0)], vec![]),
            (MOp::LoadIncomingArg { dst: r(0), index: 0 }, vec![p(abi::SP.0)], vec![]),
            (MOp::StoreOutgoingArg { src: r(0), index: 0 }, vec![p(abi::SP.0)], vec![]),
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

        let mut copy = MOp::Copy { dst: Reg::V(VReg(0)), src: Reg::V(VReg(1)) };
        copy.for_each_reg_mut(|_, reg| bump(reg));
        match copy {
            MOp::Copy { dst, src } => {
                assert_eq!(dst, Reg::P(PReg(10)));
                assert_eq!(src, Reg::P(PReg(11)));
            }
            _ => unreachable!(),
        }
    }
    #[test]
    fn terminators_report_uses_support_rewriting_and_deduplicate_successors() {
        let r = |index| Reg::V(VReg(index));
        let terms = [
            MTerm::CondBr { cond: BrOp::Eq, rs1: r(0), rs2: r(1),
                then_bb: MBlockId(2), else_bb: MBlockId(3) },
            MTerm::Jump { target: MBlockId(2) }, MTerm::Ret { has_value: false }, MTerm::Unreachable,
        ];
        for mut term in terms {
            let (mut uses, mut defs) = (Vec::new(), Vec::new());
            term.for_each_use_def(|reg| uses.push(reg), |reg| defs.push(reg));
            assert!(defs.is_empty());
            let mut visited = Vec::new();
            term.for_each_reg_mut(|role, reg| {
                assert_eq!(role, RegRole::Use);
                visited.push(*reg);
                if let Reg::V(v) = reg { *reg = Reg::P(PReg(v.0 + 10)); }
            });
            assert_eq!(visited, uses);
            if let MTerm::CondBr { rs1, rs2, .. } = term {
                assert_eq!(uses, vec![r(0), r(1)]);
                assert_eq!((rs1, rs2), (Reg::P(PReg(10)), Reg::P(PReg(11))));
                assert_eq!(term.successors(), vec![MBlockId(2), MBlockId(3)]);
            } else {
                assert!(uses.is_empty());
            }
        }
        let term = MTerm::CondBr { cond: BrOp::Eq, rs1: r(0), rs2: r(1),
            then_bb: MBlockId(2), else_bb: MBlockId(2) };
        assert_eq!(term.successors(), vec![MBlockId(2)]);
        assert!(matches!(MBlock::new().term, MTerm::Unreachable));
    }

}
