//! 发射前的 MIR 行为验证：解释物理寄存器、内存、CFG 和调用。
use super::{abi, frame, mach::*, phi, regalloc, select};
use crate::ir::{ConstKind, FuncId, Module};
use std::collections::{HashMap, HashSet, VecDeque};

fn lower(src: &str, optimize: bool) -> Module {
    let ast = crate::frontend::parser::parse_crate(src.as_bytes()).unwrap();
    let checked = crate::sema::check(&ast, src.as_bytes()).unwrap();
    let mut module = crate::ir::lower::program(&ast, src.as_bytes(), checked);
    if optimize { crate::passes::optimize(&mut module); }
    module
}

fn compile(module: &Module) -> HashMap<String, MFunction> {
    let mut functions = HashMap::new();
    for (index, f) in module.funcs.iter().enumerate() {
        if f.blocks.is_empty() { continue; }
        let mut func = select::function(module, FuncId(index));
        phi::run(&mut func);
        let (mut uses, mut defs) = (HashSet::new(), HashSet::new());
        for block in &func.blocks {
            for op in &block.insts {
                op.for_each_use_def(|r| { uses.insert(r); }, |r| { defs.insert(r); });
            }
            block.term.for_each_use_def(|r| { uses.insert(r); }, |r| { defs.insert(r); });
        }
        assert!(uses.iter().all(|r| matches!(r, Reg::P(_)) || defs.contains(r)),
            "undefined virtual register in {}", func.name);
        regalloc::run(&mut func);
        frame::finish(&mut func);
        assert_eq!(func.frame.size % 16, 0);
        let alloca_end = func.frame.alloca.values()
            .map(|s| func.frame.outgoing + 52 + s.offset + s.size)
            .max().unwrap_or(func.frame.outgoing + 52);
        for &offset in func.frame.spill.values() {
            assert!(offset >= alloca_end && offset + 4 <= func.frame.size);
            assert_eq!(offset % 4, 0);
        }
        for block in &func.blocks {
            for op in &block.insts {
                op.for_each_use_def(|r| { physical(r); }, |r| { physical(r); });
                match op {
                    MOp::AluRI { op, imm, .. } => match op {
                        AluOp::Sll | AluOp::Srl | AluOp::Sra => assert!((0..=31).contains(imm)),
                        AluOp::Add | AluOp::And | AluOp::Or | AluOp::Xor | AluOp::Slt | AluOp::Sltu =>
                            assert!((-2048..=2047).contains(imm)),
                        _ => panic!("invalid immediate instruction: {op:?}"),
                    },
                    MOp::Load { off, .. } | MOp::Store { off, .. } => assert!((-2048..=2047).contains(off)),
                    _ => {}
                }
            }
            block.term.for_each_use_def(|r| { physical(r); }, |_| {});
        }
        functions.insert(func.name.clone(), func);
    }
    functions
}

fn physical(reg: Reg) -> usize {
    match reg { Reg::P(p) => p.0, Reg::V(v) => panic!("unallocated v{}", v.0) }
}

struct Machine {
    regs: [i32; 32],
    memory: HashMap<u32, u8>,
    globals: HashMap<String, u32>,
    input: VecDeque<i32>,
    output: Vec<i32>,
    heap: u32,
    steps: usize,
}

impl Machine {
    fn new(module: &Module, input: &[i32]) -> Self {
        let mut machine = Self {
            regs: [0; 32], memory: HashMap::new(), globals: HashMap::new(),
            input: input.iter().copied().collect(), output: Vec::new(), heap: 0x20000, steps: 0,
        };
        machine.regs[abi::SP.0] = 0x1000000;
        for (index, global) in module.globals.iter().enumerate() {
            let address = 0x1000 + index as u32 * 256;
            machine.globals.insert(global.name.trim_start_matches('@').to_string(), address);
            let ConstKind::Bytes(bytes) = &module.consts[global.init.0].kind else { panic!("test global") };
            for (i, &byte) in bytes.iter().enumerate() { machine.memory.insert(address + i as u32, byte); }
        }
        machine
    }
    fn get(&self, reg: Reg) -> i32 {
        let index = physical(reg);
        if index == 0 { 0 } else { self.regs[index] }
    }
    fn set(&mut self, reg: Reg, value: i32) {
        let index = physical(reg);
        if index != 0 { self.regs[index] = value; }
    }
    fn read(&self, address: u32, bytes: u32) -> i32 {
        if bytes == 4 { assert_eq!(address % 4, 0, "unaligned word load"); }
        (0..bytes).fold(0, |v, i| v | ((*self.memory.get(&(address + i)).unwrap_or(&0) as u32) << (8 * i))) as i32
    }
    fn write(&mut self, address: u32, value: i32, bytes: u32) {
        if bytes == 4 { assert_eq!(address % 4, 0, "unaligned word store"); }
        for i in 0..bytes { self.memory.insert(address + i, ((value as u32) >> (8 * i)) as u8); }
    }
    fn call(&mut self, functions: &HashMap<String, MFunction>, name: &str) {
        assert_eq!(self.regs[abi::SP.0] % 16, 0, "unaligned call");
        match name {
            "printf" => { self.output.push(self.regs[11]); self.regs[10] = 0; return; }
            "scanf" => {
                let value = self.input.pop_front().expect("test input");
                self.write(self.regs[11] as u32, value, 4);
                self.regs[10] = 1;
                return;
            }
            "memcpy" => {
                let bytes: Vec<_> = (0..self.regs[12] as u32)
                    .map(|i| self.read(self.regs[11] as u32 + i, 1)).collect();
                for (i, byte) in bytes.into_iter().enumerate() { self.write(self.regs[10] as u32 + i as u32, byte, 1); }
                return;
            }
            "malloc" => {
                let address = self.heap;
                self.heap += (self.regs[10] as u32).max(1).next_multiple_of(16);
                self.regs[10] = address as i32;
                return;
            }
            _ => {}
        }
        let f = &functions[name];
        let old_sp = self.regs[abi::SP.0];
        let saved: Vec<_> = f.frame.callee_saved.iter().map(|p| (*p, self.regs[p.0])).collect();
        self.regs[abi::SP.0] -= f.frame.size as i32;
        let mut block = 0;
        loop {
            for op in &f.blocks[block].insts {
                self.steps += 1;
                assert!(self.steps < 2_000_000, "test step limit");
                match op {
                    MOp::Li { dst, imm } => self.set(*dst, *imm),
                    MOp::Copy { dst, src } => self.set(*dst, self.get(*src)),
                    MOp::La { dst, sym } => self.set(*dst, self.globals[sym] as i32),
                    MOp::AddrOfSlot { dst, slot } => self.set(*dst, self.regs[abi::SP.0] +
                        (f.frame.outgoing + 52 + f.frame.alloca[slot].offset) as i32),
                    MOp::AluRI { op, rd, rs1, imm } => self.set(*rd, alu(*op, self.get(*rs1), *imm)),
                    MOp::AluRR { op, rd, rs1, rs2 } => self.set(*rd, alu(*op, self.get(*rs1), self.get(*rs2))),
                    MOp::Load { kind, rd, base, off } => {
                        let value = self.read(self.get(*base).wrapping_add(*off) as u32,
                            if *kind == LoadOp::Word { 4 } else { 1 });
                        self.set(*rd, value);
                    }
                    MOp::Store { kind, rs, base, off } => self.write(self.get(*base).wrapping_add(*off) as u32,
                        self.get(*rs), if *kind == StoreOp::Word { 4 } else { 1 }),
                    MOp::StoreOutgoingArg { src, index } => self.write(self.regs[abi::SP.0] as u32 + 4 * *index as u32, self.get(*src), 4),
                    MOp::LoadIncomingArg { dst, index } => {
                        let value = self.read(self.regs[abi::SP.0] as u32 + f.frame.size + 4 * *index as u32, 4);
                        self.set(*dst, value);
                    }
                    MOp::Call { callee, .. } => {
                        self.call(functions, callee);
                        for p in abi::CALLER_SAVED {
                            if p != abi::ARG_REGS[0] { self.regs[p.0] = 0x12345678; }
                        }
                    }
                    _ => panic!("unexpected op {op:?}"),
                }
            }
            match f.blocks[block].term {
                MTerm::Jump { target } => block = target.0,
                MTerm::CondBr { cond, rs1, rs2, then_bb, else_bb } => {
                    let (a,b) = (self.get(rs1), self.get(rs2));
                    let yes = match cond {
                        BrOp::Eq => a == b, BrOp::Ne => a != b, BrOp::Slt => a < b,
                        BrOp::Sge => a >= b, BrOp::Ult => (a as u32) < b as u32,
                        BrOp::Uge => (a as u32) >= b as u32,
                    };
                    block = if yes { then_bb.0 } else { else_bb.0 };
                }
                MTerm::Ret { .. } => break,
                MTerm::Unreachable => panic!("executed unreachable in {name}"),
            }
        }
        self.regs[abi::SP.0] = old_sp;
        for (p, value) in saved { self.regs[p.0] = value; }
    }
}

fn alu(op: AluOp, a: i32, b: i32) -> i32 {
    match op {
        AluOp::Add => a.wrapping_add(b), AluOp::Sub => a.wrapping_sub(b), AluOp::Mul => a.wrapping_mul(b),
        AluOp::Mulh => ((i64::from(a) * i64::from(b)) >> 32) as i32,
        AluOp::Mulhu => ((u64::from(a as u32) * u64::from(b as u32)) >> 32) as i32,
        AluOp::And => a & b, AluOp::Or => a | b, AluOp::Xor => a ^ b,
        AluOp::Sll => a.wrapping_shl(b as u32), AluOp::Sra => a.wrapping_shr(b as u32),
        AluOp::Srl => (a as u32).wrapping_shr(b as u32) as i32,
        AluOp::Slt => (a < b) as i32, AluOp::Sltu => ((a as u32) < b as u32) as i32,
        AluOp::Div => if b == 0 { -1 } else { a.wrapping_div(b) },
        AluOp::Rem => if b == 0 { a } else { a.wrapping_rem(b) },
        AluOp::Divu => if b == 0 { -1 } else { ((a as u32) / b as u32) as i32 },
        AluOp::Remu => if b == 0 { a } else { ((a as u32) % b as u32) as i32 },
    }
}

fn check(src: &str, input: &[i32], expected: &[i32]) {
    for optimize in [false, true] {
        let module = lower(src, optimize);
        let functions = compile(&module);
        let mut machine = Machine::new(&module, input);
        machine.call(&functions, "main");
        assert_eq!(machine.output, expected, "optimize={optimize}");
        assert_eq!(machine.regs[abi::SP.0], 0x1000000);
    }
}

#[test]
fn constant_division_and_remainder_match_integer_arithmetic() {
    let signed_divisors = [1, 2, 8, 4096, -8, i32::MIN, 3, 5, 7, 1009, -1009, i32::MAX];
    let unsigned_divisors = [1, 2, 8, 4096, 1 << 31, 3, 5, 7, 1000, (1 << 31) + 1, u32::MAX];
    let mut src = String::from("fn main() { let x = get_i32(); let u = x as u32;");
    for d in signed_divisors {
        src.push_str(&format!("println_i32(x / ({d})); println_i32(x % ({d}));"));
    }
    for d in unsigned_divisors {
        src.push_str(&format!("println_i32((u / {d}u32) as i32); println_i32((u % {d}u32) as i32);"));
    }
    src.push_str("if x != -2147483648 { println_i32(x / -1); println_i32(x % -1); }");
    src.push('}');

    let mut inputs = vec![i32::MIN, i32::MIN + 1, -2019, -2018, -1009, -9, -8, -7, -1, 0, 1, 7, 8, 9,
                          999, 1000, 1001, 1008, 1009, 1010, i32::MAX - 1, i32::MAX];
    let mut random = 1u32;
    for _ in 0..64 {
        random = random.wrapping_mul(1664525).wrapping_add(1013904223);
        inputs.push(random as i32);
    }
    for optimize in [false, true] {
        let module = lower(&src, optimize);
        let functions = compile(&module);
        for &x in &inputs {
            let u = x as u32;
            let mut expected = Vec::new();
            for d in signed_divisors { expected.extend([x / d, x % d]); }
            for d in unsigned_divisors { expected.extend([(u / d) as i32, (u % d) as i32]); }
            if x != i32::MIN { expected.extend([-x, 0]); }
            let mut machine = Machine::new(&module, &[x]);
            machine.call(&functions, "main");
            assert_eq!(machine.output, expected, "x={x}, optimize={optimize}");
        }
    }
}

#[test]
fn constant_division_selects_shifts_and_high_products() {
    let module = lower(r#"
        fn power(x: i32) -> i32 { x / 8 }
        fn signed(x: i32) -> i32 { x % 1009 }
        fn unsigned(x: u32) -> u32 { x / 7u32 }
        fn variable(x: i32, y: i32) -> i32 { x / y }
        fn zero(x: u32) -> u32 { x % 0u32 }
        fn minus_one(x: i32) -> i32 { x / -1 }
        fn main() {}
    "#, true);
    let functions = compile(&module);
    let ops = |name| functions[name].blocks.iter().flat_map(|block| &block.insts);
    assert!(ops("__rx.power").any(|op| matches!(op, MOp::AluRI { op: AluOp::Sra, imm: 3, .. })));
    let has_op = |name, expected| ops(name).any(|op| matches!(op, MOp::AluRR { op, .. } if *op == expected));
    assert!(has_op("__rx.signed", AluOp::Mulh));
    assert!(has_op("__rx.unsigned", AluOp::Mulhu));
    assert!(has_op("__rx.variable", AluOp::Div));
    assert!(has_op("__rx.zero", AluOp::Remu));
    assert!(has_op("__rx.minus_one", AluOp::Sub));
    assert!(!has_op("__rx.minus_one", AluOp::Div));
    assert!(!has_op("__rx.power", AluOp::Div));
    assert!(!has_op("__rx.signed", AluOp::Rem));
    assert!(!has_op("__rx.unsigned", AluOp::Divu));
}

#[test]
fn calls_preserve_live_values_and_pass_twelve_arguments() {
    check(r#"
fn sum(a:i32,b:i32,c:i32,d:i32,e:i32,f:i32,g:i32,h:i32,i:i32,j:i32,k:i32,l:i32)->i32 {
    a+b+c+d+e+f+g+h+i+j+k+l
}
fn fact(n:i32)->i32 { if n <= 1 { 1 } else { n*fact(n-1) } }
fn main() {
    let x=get_i32(); let live=x*100;
    println_i32(sum(x,2,3,4,5,6,7,8,9,10,11,12));
    println_i32(fact(5)); println_i32(live);
}
"#, &[1], &[78,120,100]);
}

#[test]
fn padded_fields_and_aggregate_copies_keep_their_addresses() {
    check(r#"
struct S { b:bool, x:i32, tail:bool, a:[i32;2] }
fn change(mut s:S)->S { s.x+=2; s.b=!s.b; s }
fn main() {
    let s=S{b:true,x:40,tail:false,a:[7,11]}; let t=change(s);
    println_i32(t.x); println_i32(s.x); println_i32(t.a[1]);
    println_i32(t.b as i32); println_i32(t.tail as i32);
}
"#, &[], &[42,40,11,0,0]);
}

#[test]
fn nested_array_dynamic_indices_update_the_address() {
    check(r#"
fn read(a:&[[i32;3];2], i:usize, j:usize)->i32 { a[i][j] }
fn main() {
    let mut a=[[1,2,3],[4,5,6]]; a[1][2]=99;
    println_i32(read(&a,1usize,2usize)); println_i32(a[0][1]);
}
"#, &[], &[99,2]);
}

#[test]
fn large_alloca_and_spills_use_legal_offsets() {
    check(r#"
fn main() {
    let mut a=[0i32;1024]; let i=get_i32() as usize;
    a[1023]=19; a[i]=17; println_i32(a[1023]+a[i]);
}
"#, &[123], &[36]);
}

#[test]
fn compact_bool_alloca_does_not_misalign_spills() {
    check(r#"
fn invert(b:bool)->bool { let p=&b; !*p }
fn main() { println_i32(invert(true) as i32); println_i32(invert(false) as i32); }
"#, &[], &[0,1]);
}

#[test]
fn loop_phi_copies_survive_stack_allocation() {
    check(r#"
fn main() {
    let mut x=1; let mut y=2; let mut i=0;
    while i<5 { let t=x; x=y; y=t; i+=1; }
    println_i32(x*10+y);
}
"#, &[], &[21]);
}

#[test]
fn allocator_uses_only_local_vregs_and_preserves_slot_keys() {
    let module = lower("fn f(x:i32)->i32 { let p=&x; *p+1 } fn main() {}", false);
    let functions = compile(&module);
    let f = &functions["__rx.f"];
    assert!(f.frame.spill.len() < module.values.len());
    for op in f.blocks.iter().flat_map(|b| &b.insts) {
        if let MOp::AddrOfSlot { slot, .. } = op { assert!(f.frame.alloca.contains_key(slot)); }
    }
    let mut empty = select::function(&module, FuncId(module.funcs.iter().position(|f| f.name == "@main").unwrap()));
    empty.frame.size = 52;
    empty.has_calls = true;
    frame::finish(&mut empty);
    assert_eq!(empty.frame.size, 64);
}

#[test]
fn official_codegen_sources_satisfy_pre_emit_invariants() {
    fn sources(path: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() { sources(&path, files); }
            else if path.extension().is_some_and(|e| e == "rx") { files.push(path); }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/official/codegen");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert_eq!(files.len(), 60);
    files.sort();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        let module = lower(&source, true);
        compile(&module);
    }
}

#[test]
fn vec_fields_growth_and_dynamic_data_offsets_are_correct() {
    check(r#"
fn main() {
    let mut v=Vec::<i32>::new(); let mut i=0;
    while i<9 { v.push(i+1); i+=1; }
    println_i32(v.len() as i32); println_i32(v.remove(1usize));
    println_i32(v[1]); println_i32(v.len() as i32);
}
"#, &[], &[9,2,3,8]);
}

#[test]
fn frame_rounds_relative_allocas_and_absolute_spills_once() {
    let mut f = MFunction {
        name: "frame_test".to_string(), blocks: Vec::new(), params: Vec::new(),
        next_vreg: 3, has_calls: true,
        frame: Frame {
            outgoing: 8, size: 72, callee_saved: Vec::new(),
            alloca: HashMap::from([(VReg(0), StackSlot { offset: 0, size: 4 })]),
            spill: HashMap::from([(VReg(1), 64), (VReg(2), 68)]),
        },
    };
    frame::finish(&mut f);
    assert_eq!(f.frame.size, 80);
    assert_eq!(f.frame.alloca[&VReg(0)].offset, 0);
    assert_eq!(f.frame.spill[&VReg(1)], 64);
    frame::finish(&mut f);
    assert_eq!(f.frame.size, 80);
    f.has_calls = false;
    frame::finish(&mut f);
    assert_eq!(f.frame.size, 80);
}
