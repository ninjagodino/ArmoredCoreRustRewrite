//! Lua 5.0 instruction dispatch.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::{
    format_number, metatable_of, raw_eq, Function, LuaClosure, LuaError, LuaResult, LuaVm, Proto,
    Table, Value,
};

const OP_MOVE: u8 = 0;
const OP_LOADK: u8 = 1;
const OP_LOADBOOL: u8 = 2;
const OP_LOADNIL: u8 = 3;
const OP_GETUPVAL: u8 = 4;
const OP_GETGLOBAL: u8 = 5;
const OP_GETTABLE: u8 = 6;
const OP_SETGLOBAL: u8 = 7;
const OP_SETUPVAL: u8 = 8;
const OP_SETTABLE: u8 = 9;
const OP_NEWTABLE: u8 = 10;
const OP_SELF: u8 = 11;
const OP_ADD: u8 = 12;
const OP_SUB: u8 = 13;
const OP_MUL: u8 = 14;
const OP_DIV: u8 = 15;
const OP_POW: u8 = 16;
const OP_UNM: u8 = 17;
const OP_NOT: u8 = 18;
const OP_CONCAT: u8 = 19;
const OP_JMP: u8 = 20;
const OP_EQ: u8 = 21;
const OP_LT: u8 = 22;
const OP_LE: u8 = 23;
const OP_TEST: u8 = 24;
const OP_CALL: u8 = 25;
const OP_TAILCALL: u8 = 26;
const OP_RETURN: u8 = 27;
const OP_FORLOOP: u8 = 28;
const OP_TFORLOOP: u8 = 29;
const OP_TFORPREP: u8 = 30;
const OP_SETLIST: u8 = 31;
const OP_SETLISTO: u8 = 32;
const OP_CLOSE: u8 = 33;
const OP_CLOSURE: u8 = 34;
const OP_VARARG: u8 = 35;

// In this Lua 5.0 build the RK split is at `MAXSTACK` (250), not `1 << (SIZE_B-1)`: operand
// values >= 250 index the constant table at `value - 250`. Registers never reach 250.
const BITRK: usize = 250;
const MAX_SBX: i32 = (1 << 17) - 1;

// Lua 5.0 instruction layout: OP low 6 bits, then C (9), B (9), A (8).
#[inline]
fn op(inst: u32) -> u8 {
    (inst & 0x3F) as u8
}
#[inline]
fn a(inst: u32) -> usize {
    ((inst >> 24) & 0xFF) as usize
}
#[inline]
fn c(inst: u32) -> usize {
    ((inst >> 6) & 0x1FF) as usize
}
#[inline]
fn b(inst: u32) -> usize {
    ((inst >> 15) & 0x1FF) as usize
}

/// `b` under a distinct name, for scopes where the local `b` shadows the helper.
#[inline]
fn bfield(inst: u32) -> usize {
    ((inst >> 15) & 0x1FF) as usize
}
#[inline]
fn bx(inst: u32) -> usize {
    ((inst >> 6) & 0x3FFFF) as usize
}
#[inline]
fn sbx(inst: u32) -> i32 {
    bx(inst) as i32 - MAX_SBX
}
#[inline]
fn is_k(x: usize) -> bool {
    x >= BITRK
}
#[inline]
fn index_k(x: usize) -> usize {
    x - BITRK
}

struct Frame {
    closure: LuaClosure,
    regs: Vec<Value>,
    pc: usize,
    top: usize,
    varargs: Vec<Value>,
    open: BTreeMap<usize, Rc<RefCell<Value>>>,
}

impl Frame {
    fn get(&self, i: usize) -> Value {
        if let Some(cell) = self.open.get(&i) {
            return cell.borrow().clone();
        }
        self.regs.get(i).cloned().unwrap_or(Value::Nil)
    }

    fn set(&mut self, i: usize, value: Value) {
        if let Some(cell) = self.open.get(&i) {
            *cell.borrow_mut() = value.clone();
        }
        if i < self.regs.len() {
            self.regs[i] = value;
        }
    }

    fn open_upval(&mut self, i: usize) -> Rc<RefCell<Value>> {
        if let Some(cell) = self.open.get(&i) {
            return Rc::clone(cell);
        }
        let cell = Rc::new(RefCell::new(self.get(i)));
        self.open.insert(i, Rc::clone(&cell));
        cell
    }

    fn close(&mut self, from: usize) {
        self.open.retain(|&i, _| i < from);
    }

    fn rk(&self, x: usize) -> Value {
        if is_k(x) {
            self.closure
                .proto
                .constants
                .get(index_k(x))
                .cloned()
                .unwrap_or(Value::Nil)
        } else {
            self.get(x)
        }
    }

    fn error(&self, message: impl Into<String>, pc: usize, opcode: u8) -> LuaError {
        let line = self
            .closure
            .proto
            .line_info
            .get(pc)
            .copied()
            .unwrap_or(0);
        LuaError::new(message)
            .at(self.closure.proto.source.clone(), line)
            .with_opcode(opcode)
    }
}

/// Installs a host dispatch function for every global the chunk reads but does not define yet.
/// This lets a recording/mission host answer the retail scripts' many engine globals without
/// having to pre-list them; `SETGLOBAL` instructions overwrite installed entries at runtime.
pub(crate) fn install_host_globals(vm: &mut LuaVm, proto: &Proto) {
    fn collect(proto: &Proto, names: &mut BTreeSet<String>) {
        for &inst in &proto.code {
            if op(inst) == OP_GETGLOBAL {
                if let Some(Value::Str(name)) = proto.constants.get(bx(inst)) {
                    names.insert(name.to_string());
                }
            }
        }
        for child in &proto.protos {
            collect(child, names);
        }
    }
    let mut names = BTreeSet::new();
    collect(proto, &mut names);
    for name in names {
        if vm.get_global(&name).is_nil() {
            vm.define_host(&name);
        }
    }
}

pub fn call_closure(vm: &mut LuaVm, closure: LuaClosure, args: &[Value]) -> LuaResult<Vec<Value>> {    if vm.depth >= 200 {
        return Err(LuaError::new("stack overflow"));
    }
    let proto = Rc::clone(&closure.proto);
    let mut regs = vec![Value::Nil; proto.max_stack as usize];
    for (i, arg) in args.iter().take(proto.max_stack as usize).enumerate() {
        regs[i] = arg.clone();
    }
    let varargs = if proto.is_vararg != 0 && args.len() > proto.num_params as usize {
        args[proto.num_params as usize..].to_vec()
    } else {
        Vec::new()
    };
    let top = args.len().min(proto.max_stack as usize);
    let mut frame = Frame {
        closure,
        regs,
        pc: 0,
        top,
        varargs,
        open: BTreeMap::new(),
    };
    vm.depth += 1;
    let result = run(vm, &mut frame);
    vm.depth -= 1;
    result
}

fn run(vm: &mut LuaVm, frame: &mut Frame) -> LuaResult<Vec<Value>> {
    let proto = Rc::clone(&frame.closure.proto);
    let code = &proto.code;
    loop {
        if frame.pc >= code.len() {
            return Err(frame.error("fell off the end of the chunk", frame.pc, 0));
        }
        let pc = frame.pc;
        let inst = code[pc];
        frame.pc += 1;
        let opcode = op(inst);
        let a = a(inst);
        let b = b(inst);
        let c = c(inst);
        match opcode {
            OP_MOVE => frame.set(a, frame.get(b)),
            OP_LOADK => {
                let v = frame
                    .closure
                    .proto
                    .constants
                    .get(bx(inst))
                    .cloned()
                    .unwrap_or(Value::Nil);
                frame.set(a, v);
            }
            OP_LOADBOOL => {
                frame.set(a, Value::Bool(b != 0));
                if c != 0 {
                    frame.pc += 1;
                }
            }
            OP_LOADNIL => {
                for i in a..=a.saturating_add(b) {
                    frame.set(i, Value::Nil);
                }
            }
            OP_GETUPVAL => {
                let v = frame
                    .closure
                    .upvals
                    .get(b)
                    .map(|u| u.borrow().clone())
                    .unwrap_or(Value::Nil);
                frame.set(a, v);
            }
            OP_GETGLOBAL => {
                let key = frame
                    .closure
                    .proto
                    .constants
                    .get(bx(inst))
                    .cloned()
                    .unwrap_or(Value::Nil);
                let globals = Value::Table(Rc::clone(&vm.globals));
                let v = get_table(vm, &globals, &key)
                    .map_err(|e| frame.error(e.message, pc, opcode))?;
                frame.set(a, v);
            }
            OP_GETTABLE => {
                let t = frame.get(b);
                let k = frame.rk(c);
                let v = get_table(vm, &t, &k).map_err(|e| frame.error(e.message, pc, opcode))?;
                frame.set(a, v);
            }
            OP_SETGLOBAL => {
                let key = frame
                    .closure
                    .proto
                    .constants
                    .get(bx(inst))
                    .cloned()
                    .unwrap_or(Value::Nil);
                let globals = Value::Table(Rc::clone(&vm.globals));
                let value = frame.get(a);
                set_table(vm, &globals, &key, value)
                    .map_err(|e| frame.error(e.message, pc, opcode))?;
            }
            OP_SETUPVAL => {
                if let Some(cell) = frame.closure.upvals.get(b) {
                    *cell.borrow_mut() = frame.get(a);
                }
            }
            OP_SETTABLE => {
                let t = frame.get(a);
                let k = frame.rk(b);
                let v = frame.rk(c);
                set_table(vm, &t, &k, v).map_err(|e| frame.error(e.message, pc, opcode))?;
            }
            OP_NEWTABLE => {
                frame.set(a, Value::Table(Rc::new(RefCell::new(Table::new()))));
            }
            OP_SELF => {
                let t = frame.get(b);
                frame.set(a + 1, t.clone());
                let k = frame.rk(c);
                let v = get_table(vm, &t, &k).map_err(|e| frame.error(e.message, pc, opcode))?;
                frame.set(a, v);
            }
            OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_POW => {
                let x = frame.rk(b);
                let y = frame.rk(c);
                let name = match opcode {
                    OP_ADD => "__add",
                    OP_SUB => "__sub",
                    OP_MUL => "__mul",
                    OP_DIV => "__div",
                    _ => "__pow",
                };
                let v = arith(vm, name, &x, &y).map_err(|e| frame.error(e.message, pc, opcode))?;
                frame.set(a, v);
            }
            OP_UNM => {
                let x = frame.get(b);
                let v = match x.as_number() {
                    Some(n) => Value::Number(-n),
                    None => {
                        let mm = metamethod(vm, &x, "__unm").ok_or_else(|| {
                            frame.error(
                                "attempt to perform arithmetic on a non-number",
                                pc,
                                opcode,
                            )
                        })?;
                        call_value(vm, &mm, &[x.clone()])?
                            .into_iter()
                            .next()
                            .unwrap_or(Value::Nil)
                    }
                };
                frame.set(a, v);
            }
            OP_NOT => frame.set(a, Value::Bool(!frame.get(b).truthy())),
            OP_CONCAT => {
                let mut out = frame.rk(b).as_str().map(|s| s.to_string()).ok_or_else(|| {
                    frame.error("attempt to concatenate a non-string", pc, opcode)
                })?;
                for i in b + 1..=c {
                    let part = frame.get(i);
                    match part.as_str() {
                        Some(s) => out.push_str(&s),
                        None => {
                            return Err(frame.error(
                                "attempt to concatenate a non-string",
                                pc,
                                opcode,
                            ))
                        }
                    }
                }
                frame.set(a, Value::str(out));
            }
            OP_JMP => {
                frame.pc = (pc as i32 + 1 + sbx(inst)) as usize;
            }
            OP_EQ => {
                let x = frame.rk(b);
                let y = frame.rk(c);
                let eq = equal(vm, &x, &y);
                if eq != (a != 0) {
                    frame.pc += 1;
                }
            }
            OP_LT => {
                let x = frame.rk(b);
                let y = frame.rk(c);
                let lt = less_than(vm, &x, &y).map_err(|e| frame.error(e.message, pc, opcode))?;
                if lt != (a != 0) {
                    frame.pc += 1;
                }
            }
            OP_LE => {
                let x = frame.rk(b);
                let y = frame.rk(c);
                let le = less_equal(vm, &x, &y).map_err(|e| frame.error(e.message, pc, opcode))?;
                if le != (a != 0) {
                    frame.pc += 1;
                }
            }
            OP_TEST => {
                // Lua 5.0: TEST A B C copies R(B) to R(A) when its truthiness matches C,
                // otherwise skips the next instruction.
                let value = frame.get(b);
                if value.truthy() == (c != 0) {
                    frame.set(a, value);
                } else {
                    frame.pc += 1;
                }
            }
            OP_CALL => {
                let func = frame.get(a);
                let argc = if b == 0 {
                    frame.top.saturating_sub(a + 1)
                } else {
                    b - 1
                };
                let args: Vec<Value> = (0..argc).map(|i| frame.get(a + 1 + i)).collect();
                let results =
                    call_value(vm, &func, &args).map_err(|e| frame.error(e.message, pc, opcode))?;
                let wanted = if c == 0 { results.len() } else { c - 1 };
                for (i, v) in results.iter().take(wanted).enumerate() {
                    frame.set(a + i, v.clone());
                }
                for i in results.len()..wanted {
                    frame.set(a + i, Value::Nil);
                }
                if c == 0 {
                    frame.top = a + wanted;
                } else {
                    frame.top = frame.top.max(a + wanted);
                }
            }
            OP_TAILCALL => {
                let func = frame.get(a);
                let argc = if b == 0 {
                    frame.top.saturating_sub(a + 1)
                } else {
                    b - 1
                };
                let args: Vec<Value> = (0..argc).map(|i| frame.get(a + 1 + i)).collect();
                return call_value(vm, &func, &args);
            }
            OP_RETURN => {
                let n = if b == 0 {
                    frame.top.saturating_sub(a)
                } else {
                    b - 1
                };
                return Ok((0..n).map(|i| frame.get(a + i)).collect());
            }
            OP_FORLOOP => {
                let step = frame.get(a + 2).as_number().unwrap_or(1.0);
                let limit = frame.get(a + 1).as_number().unwrap_or(0.0);
                let index = frame.get(a).as_number().unwrap_or(0.0) + step;
                let keep = if step >= 0.0 {
                    index <= limit
                } else {
                    index >= limit
                };
                if keep {
                    frame.set(a, Value::Number(index));
                    frame.set(a + 3, Value::Number(index));
                    frame.pc = (pc as i32 + 1 + sbx(inst)) as usize;
                }
            }
            OP_TFORPREP => {
                frame.pc = (pc as i32 + 1 + sbx(inst)) as usize;
            }
            OP_TFORLOOP => {
                let f = frame.get(a);
                let s = frame.get(a + 1);
                let ctrl = frame.get(a + 2);
                let results = call_value(vm, &f, &[s, ctrl])
                    .map_err(|e| frame.error(e.message, pc, opcode))?;
                for i in 0..c {
                    frame.set(a + 3 + i, results.get(i).cloned().unwrap_or(Value::Nil));
                }
                if !frame.get(a + 3).is_nil() {
                    frame.set(a + 2, frame.get(a + 3));
                } else {
                    frame.pc += 1;
                }
            }
            OP_SETLIST | OP_SETLISTO => {
                let mut block = c as i64;
                if block == 0 {
                    let next = code.get(frame.pc).copied().ok_or_else(|| {
                        frame.error("SETLIST without a block operand", pc, opcode)
                    })?;
                    frame.pc += 1;
                    block = next as i64;
                }
                let table = frame.get(a);
                let n = if b == 0 {
                    frame.top.saturating_sub(a + 1)
                } else {
                    b
                };
                if let Value::Table(t) = &table {
                    let mut t = t.borrow_mut();
                    for i in 1..=n {
                        t.set_int((block - 1) * 32 + i as i64, frame.get(a + i));
                    }
                }
            }
            OP_CLOSE => frame.close(a),
            OP_CLOSURE => {
                let child = frame
                    .closure
                    .proto
                    .protos
                    .get(bx(inst))
                    .cloned()
                    .ok_or_else(|| frame.error("bad closure prototype index", pc, opcode))?;
                let mut upvals = Vec::with_capacity(child.nups as usize);
                for _ in 0..child.nups {
                    let inst = code.get(frame.pc).copied().ok_or_else(|| {
                        frame.error("truncated closure upvalue binding", pc, opcode)
                    })?;
                    frame.pc += 1;
                    match op(inst) {
                        OP_GETUPVAL => {
                            let idx = bfield(inst);
                            upvals.push(
                                frame
                                    .closure
                                    .upvals
                                    .get(idx)
                                    .cloned()
                                    .ok_or_else(|| {
                                        frame.error("bad upvalue index", pc, opcode)
                                    })?,
                            );
                        }
                        OP_MOVE => {
                            upvals.push(frame.open_upval(bfield(inst)));
                        }
                        other => {
                            return Err(frame.error(
                                format!("bad closure upvalue binding opcode {other}"),
                                pc,
                                opcode,
                            ))
                        }
                    }
                }
                frame.set(
                    a,
                    Value::Function(Rc::new(Function::Lua(LuaClosure {
                        proto: child,
                        upvals,
                    }))),
                );
            }
            OP_VARARG => {
                let n = if b == 0 {
                    frame.varargs.len()
                } else {
                    b - 1
                };
                for i in 0..n {
                    frame.set(a + i, frame.varargs.get(i).cloned().unwrap_or(Value::Nil));
                }
                if b == 0 {
                    frame.top = a + n;
                }
            }
            other => {
                return Err(frame.error(
                    format!("unsupported Lua opcode {other}"),
                    pc,
                    other,
                ))
            }
        }
    }
}

pub fn call_value(vm: &mut LuaVm, value: &Value, args: &[Value]) -> LuaResult<Vec<Value>> {
    let function = match value {
        Value::Function(f) => Rc::clone(f),
        other => {
            if let Some(call) = metamethod(vm, other, "__call") {
                let mut prepended = Vec::with_capacity(args.len() + 1);
                prepended.push(other.clone());
                prepended.extend_from_slice(args);
                return call_value(vm, &call, &prepended);
            }
            return Err(LuaError::new(format!(
                "attempt to call a {} value",
                other.type_name()
            )));
        }
    };
    match &*function {
        Function::Native(native) => native(vm, args),
        Function::Host(name) => {
            let host = Rc::clone(&vm.host);
            host.call(vm, name, args)
        }
        Function::Lua(closure) => call_closure(vm, closure.clone(), args),
    }
}

fn metamethod(vm: &LuaVm, value: &Value, name: &str) -> Option<Value> {
    metamethod_of_table(metatable_of(value), name).or_else(|| {
        if let Value::Str(_) = value {
            vm.string_metatable
                .as_ref()
                .and_then(|mt| metamethod_of_table(Some(mt.clone()), name))
        } else {
            None
        }
    })
}

fn metamethod_of_table(mt: Option<Value>, name: &str) -> Option<Value> {
    match mt? {
        Value::Table(t) => t.borrow().raw_get_str(name),
        _ => None,
    }
}

fn get_table(vm: &mut LuaVm, table: &Value, key: &Value) -> LuaResult<Value> {
    let current = table.clone();
    for _ in 0..100 {
        if let Value::Table(t) = &current {
            if let Some(v) = t.borrow().raw_get(key) {
                return Ok(v);
            }
            if let Some(mt) = t.borrow().metatable.clone() {
                if let Some(index) = metamethod_of_table(Some(mt), "__index") {
                    return index_value(vm, &index, &current, key);
                }
            }
            return Ok(Value::Nil);
        }
        if let Some(index) = metamethod(vm, &current, "__index") {
            return index_value(vm, &index, &current, key);
        }
        if let Value::Str(s) = &current {
            if let Some(v) = string_index(vm, s, key) {
                return Ok(v);
            }
        }
        return Ok(Value::Nil);
    }
    Err(LuaError::new("'__index' chain too long"))
}

fn index_value(vm: &mut LuaVm, index: &Value, object: &Value, key: &Value) -> LuaResult<Value> {
    match index {
        Value::Function(_) => Ok(call_value(vm, index, &[object.clone(), key.clone()])?
            .into_iter()
            .next()
            .unwrap_or(Value::Nil)),
        _ => get_table(vm, index, key),
    }
}

fn set_table(vm: &mut LuaVm, table: &Value, key: &Value, value: Value) -> LuaResult<()> {
    if let Value::Table(t) = table {
        if t.borrow().raw_get(key).is_some() {
            t.borrow_mut().raw_set(key.clone(), value);
            return Ok(());
        }
        if let Some(mt) = t.borrow().metatable.clone() {
            if let Some(newindex) = metamethod_of_table(Some(mt), "__newindex") {
                return newindex_value(vm, &newindex, table, key, value);
            }
        }
        t.borrow_mut().raw_set(key.clone(), value);
        return Ok(());
    }
    if let Some(newindex) = metamethod(vm, table, "__newindex") {
        return newindex_value(vm, &newindex, table, key, value);
    }
    Err(LuaError::new(format!(
        "attempt to index a {} value",
        table.type_name()
    )))
}

fn newindex_value(
    vm: &mut LuaVm,
    newindex: &Value,
    object: &Value,
    key: &Value,
    value: Value,
) -> LuaResult<()> {
    match newindex {
        Value::Function(_) => {
            call_value(vm, newindex, &[object.clone(), key.clone(), value])?;
            Ok(())
        }
        _ => set_table(vm, newindex, key, value),
    }
}

fn string_index(_vm: &LuaVm, _s: &str, _key: &Value) -> Option<Value> {
    None
}

fn arith(vm: &mut LuaVm, name: &str, x: &Value, y: &Value) -> LuaResult<Value> {
    if let (Some(a), Some(b)) = (x.as_number(), y.as_number()) {
        let n = match name {
            "__add" => a + b,
            "__sub" => a - b,
            "__mul" => a * b,
            "__div" => a / b,
            "__pow" => a.powf(b),
            _ => a + b,
        };
        return Ok(Value::Number(n));
    }
    if let Some(mm) = metamethod(vm, x, name).or_else(|| metamethod(vm, y, name)) {
        let mut results = call_value(vm, &mm, &[x.clone(), y.clone()])?;
        return Ok(results.drain(..).next().unwrap_or(Value::Nil));
    }
    Err(LuaError::new(format!(
        "attempt to perform arithmetic on a {} value",
        if x.as_number().is_none() { x } else { y }.type_name()
    )))
}

fn equal(vm: &mut LuaVm, x: &Value, y: &Value) -> bool {
    if raw_eq(x, y) {
        return true;
    }
    matches!((x, y), (Value::Table(_), Value::Table(_)) | (Value::UserData(_), Value::UserData(_)))
        && metamethod(vm, x, "__eq")
            .and_then(|mm| call_value(vm, &mm, &[x.clone(), y.clone()]).ok())
            .and_then(|mut r| r.drain(..).next())
            .map(|v| v.truthy())
            .unwrap_or(false)
}

fn less_than(vm: &mut LuaVm, x: &Value, y: &Value) -> LuaResult<bool> {
    if let (Value::Number(a), Value::Number(b)) = (x, y) {
        return Ok(a < b);
    }
    if let (Value::Str(a), Value::Str(b)) = (x, y) {
        return Ok(a.as_bytes() < b.as_bytes());
    }
    if let Some(mm) = metamethod(vm, x, "__lt").or_else(|| metamethod(vm, y, "__lt")) {
        let mut r = call_value(vm, &mm, &[x.clone(), y.clone()])?;
        return Ok(r.drain(..).next().map(|v| v.truthy()).unwrap_or(false));
    }
    Err(LuaError::new(format!(
        "attempt to compare {} with {}",
        x.type_name(),
        y.type_name()
    )))
}

fn less_equal(vm: &mut LuaVm, x: &Value, y: &Value) -> LuaResult<bool> {
    if let (Value::Number(a), Value::Number(b)) = (x, y) {
        return Ok(a <= b);
    }
    if let (Value::Str(a), Value::Str(b)) = (x, y) {
        return Ok(a.as_bytes() <= b.as_bytes());
    }
    if let Some(mm) = metamethod(vm, x, "__le").or_else(|| metamethod(vm, y, "__le")) {
        let mut r = call_value(vm, &mm, &[x.clone(), y.clone()])?;
        return Ok(r.drain(..).next().map(|v| v.truthy()).unwrap_or(false));
    }
    Err(LuaError::new(format!(
        "attempt to compare {} with {}",
        x.type_name(),
        y.type_name()
    )))
}

/// Converts a value to a Lua string for `tostring`/concatenation.
pub(crate) fn to_string_value(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => format_number(*n),
        Value::Str(s) => s.to_string(),
        Value::Table(t) => format!("table: {:#x}", Rc::as_ptr(t) as usize),
        Value::Function(f) => format!("function: {:#x}", Rc::as_ptr(f) as usize),
        Value::UserData(u) => format!("userdata: {:#x}", Rc::as_ptr(u) as usize),
    }
}
