//! Lua 5.0 big-endian bytecode reader and VM, dependency-free apart from `std`.
//!
//! The Armored Core V / Verdict Day AI scripts are shipped as Lua 5.0 chunks (`1b 4c 75 61 50`).
//! This crate undumps the big-endian 5.0 format and executes the subset the AI scripts use.
//! It is deliberately sandboxed: no IO, no clock, no `os`/`debug`; host behaviour is supplied
//! through [`Host`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

mod host;
mod stdlib;
pub mod undump;
mod vm;

pub use host::{Host, NoHost};
pub use undump::{LocalVar, Proto};

pub type LuaResult<T> = Result<T, LuaError>;

/// A Lua error with the chunk and source line that raised it.
#[derive(Debug, Clone)]
pub struct LuaError {
    pub message: String,
    pub chunk: String,
    pub line: i32,
    pub opcode: Option<u8>,
}

impl LuaError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            chunk: String::new(),
            line: 0,
            opcode: None,
        }
    }

    pub fn at(mut self, chunk: impl Into<String>, line: i32) -> Self {
        if self.chunk.is_empty() {
            self.chunk = chunk.into();
            self.line = line;
        }
        self
    }

    pub fn with_opcode(mut self, opcode: u8) -> Self {
        self.opcode = Some(opcode);
        self
    }
}

impl fmt::Display for LuaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.chunk.is_empty() {
            write!(f, "{}", self.message)?;
        } else {
            write!(f, "{}:{}: {}", self.chunk, self.line, self.message)?;
        }
        if let Some(op) = self.opcode {
            write!(f, " (opcode {op})")?;
        }
        Ok(())
    }
}

impl std::error::Error for LuaError {}

/// A function value.
#[derive(Clone)]
pub enum Function {
    Lua(LuaClosure),
    /// A host function, dispatched to [`Host::call`] by name.
    Host(Rc<str>),
    /// A built-in function implemented in this crate.
    Native(NativeFn),
}

pub type NativeFn = fn(&mut LuaVm, &[Value]) -> LuaResult<Vec<Value>>;

/// A Lua closure: a prototype plus its captured upvalues.
#[derive(Clone)]
pub struct LuaClosure {
    pub proto: Rc<Proto>,
    pub upvals: Vec<Rc<RefCell<Value>>>,
}

/// A host-defined opaque value, used for `context`/`aicontext`/`OperationIdentifier` tokens.
#[derive(Debug, Clone)]
pub struct UserData {
    pub kind: Rc<str>,
    pub id: u64,
}

/// A Lua value.
#[derive(Clone)]
pub enum Value {
    Nil,
    Bool(bool),
    Number(f64),
    Str(Rc<str>),
    Table(Rc<RefCell<Table>>),
    Function(Rc<Function>),
    UserData(Rc<UserData>),
}

impl Value {
    pub fn str(s: impl AsRef<str>) -> Self {
        Value::Str(Rc::from(s.as_ref()))
    }

    pub fn truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }

    pub fn is_nil(&self) -> bool {
        matches!(self, Value::Nil)
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            Value::Str(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<Rc<str>> {
        match self {
            Value::Str(s) => Some(Rc::clone(s)),
            Value::Number(n) => Some(Rc::from(format_number(*n).as_str())),
            _ => None,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::Str(_) => "string",
            Value::Table(_) => "table",
            Value::Function(_) => "function",
            Value::UserData(_) => "userdata",
        }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Nil => write!(f, "nil"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Number(n) => write!(f, "{n}"),
            Value::Str(s) => write!(f, "{s:?}"),
            Value::Table(_) => write!(f, "<table>"),
            Value::Function(_) => write!(f, "<function>"),
            Value::UserData(u) => write!(f, "<userdata {}:{}>", u.kind, u.id),
        }
    }
}

/// A normalized Lua table key. Integral numbers become `Int`, so `1` and `1.0` are the same key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Bool(bool),
    Int(i64),
    Num(u64),
    Str(Rc<str>),
    Ptr(usize),
}

impl Key {
    pub fn from_value(v: &Value) -> Option<Key> {
        match v {
            Value::Nil => None,
            Value::Bool(b) => Some(Key::Bool(*b)),
            Value::Number(n) => Some(number_key(*n)),
            Value::Str(s) => Some(Key::Str(Rc::clone(s))),
            Value::Table(t) => Some(Key::Ptr(Rc::as_ptr(t) as usize)),
            Value::Function(f) => Some(Key::Ptr(Rc::as_ptr(f) as usize)),
            Value::UserData(u) => Some(Key::Ptr(Rc::as_ptr(u) as usize)),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Key::Bool(b) => Value::Bool(*b),
            Key::Int(i) => Value::Number(*i as f64),
            Key::Num(bits) => Value::Number(f64::from_bits(*bits)),
            Key::Str(s) => Value::Str(Rc::clone(s)),
            Key::Ptr(_) => Value::Nil,
        }
    }
}

pub fn number_key(n: f64) -> Key {
    if n.is_finite() && n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        Key::Int(n as i64)
    } else {
        Key::Num(n.to_bits())
    }
}

/// A Lua table. Entries keep insertion order so iteration is deterministic (and matches Lua's
/// typical array-then-hash traversal for the small tables the AI scripts build).
#[derive(Default, Clone)]
pub struct Table {
    entries: Vec<(Key, Value)>,
    pub metatable: Option<Value>,
}

impl Table {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn raw_get(&self, key: &Value) -> Option<Value> {
        let k = Key::from_value(key)?;
        self.entries
            .iter()
            .find(|(ek, _)| *ek == k)
            .map(|(_, v)| v.clone())
    }

    pub fn raw_get_str(&self, key: &str) -> Option<Value> {
        let k = Key::Str(Rc::from(key));
        self.entries
            .iter()
            .find(|(ek, _)| *ek == k)
            .map(|(_, v)| v.clone())
    }

    pub fn raw_set(&mut self, key: Value, value: Value) {
        let Some(k) = Key::from_value(&key) else {
            return;
        };
        if matches!(value, Value::Nil) {
            self.entries.retain(|(ek, _)| *ek != k);
            return;
        }
        if let Some(slot) = self.entries.iter_mut().find(|(ek, _)| *ek == k) {
            slot.1 = value;
        } else {
            self.entries.push((k, value));
        }
    }

    pub fn raw_set_str(&mut self, key: &str, value: Value) {
        self.raw_set(Value::str(key), value);
    }

    pub fn get_int(&self, i: i64) -> Value {
        self.raw_get(&Value::Number(i as f64)).unwrap_or(Value::Nil)
    }

    pub fn set_int(&mut self, i: i64, value: Value) {
        self.raw_set(Value::Number(i as f64), value);
    }

    /// `#t`: the length of the contiguous integer keys starting at 1.
    pub fn length(&self) -> i64 {
        let mut n = 0i64;
        loop {
            let k = number_key((n + 1) as f64);
            if self.entries.iter().any(|(ek, _)| *ek == k) {
                n += 1;
            } else {
                return n;
            }
        }
    }

    /// Iteration order: insertion order.
    pub fn entries(&self) -> impl Iterator<Item = (&Key, &Value)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn next_key(&self, previous: &Value) -> Option<(Key, Value)> {
        let start = match Key::from_value(previous) {
            None => 0,
            Some(k) => self.entries.iter().position(|(ek, _)| *ek == k)? + 1,
        };
        self.entries
            .get(start)
            .map(|(k, v)| (k.clone(), v.clone()))
    }
}

/// The Lua VM: a global table, a host boundary, and call machinery.
pub struct LuaVm {
    pub globals: Rc<RefCell<Table>>,
    pub host: Rc<dyn Host>,
    depth: usize,
    string_metatable: Option<Value>,
}

impl LuaVm {
    pub fn new(host: Rc<dyn Host>) -> Self {
        let mut vm = Self {
            globals: Rc::new(RefCell::new(Table::new())),
            host,
            depth: 0,
            string_metatable: None,
        };
        stdlib::install(&mut vm);
        vm
    }

    pub fn without_host() -> Self {
        Self::new(Rc::new(NoHost))
    }

    pub fn new_table(&self) -> Value {
        Value::Table(Rc::new(RefCell::new(Table::new())))
    }

    pub fn new_userdata(&self, kind: &str, id: u64) -> Value {
        Value::UserData(Rc::new(UserData {
            kind: Rc::from(kind),
            id,
        }))
    }

    pub fn set_global(&mut self, name: &str, value: Value) {
        self.globals.borrow_mut().raw_set_str(name, value);
    }

    pub fn get_global(&self, name: &str) -> Value {
        self.globals
            .borrow()
            .raw_get_str(name)
            .unwrap_or(Value::Nil)
    }

    /// Installs a global host function that dispatches to [`Host::call`] under `name`.
    pub fn define_host(&mut self, name: &str) {
        let f = Value::Function(Rc::new(Function::Host(Rc::from(name))));
        self.set_global(name, f);
    }

    /// Installs a method field on `table` dispatching to the host under `host_name`.
    pub fn define_host_method(&mut self, table: &Value, field: &str, host_name: &str) {
        if let Value::Table(t) = table {
            t.borrow_mut().raw_set_str(
                field,
                Value::Function(Rc::new(Function::Host(Rc::from(host_name)))),
            );
        }
    }

    pub fn set_field(&self, table: &Value, field: &str, value: Value) {
        if let Value::Table(t) = table {
            t.borrow_mut().raw_set_str(field, value);
        }
    }

    /// Undumps a chunk and returns its top-level closure.
    pub fn load(&self, bytes: &[u8]) -> LuaResult<LuaClosure> {
        let proto = undump::undump(bytes)?;
        Ok(LuaClosure {
            proto: Rc::new(proto),
            upvals: Vec::new(),
        })
    }

    /// Runs a chunk (its top-level function).
    pub fn run(&mut self, bytes: &[u8]) -> LuaResult<Vec<Value>> {
        let closure = self.load(bytes)?;
        vm::install_host_globals(self, &closure.proto);
        self.call_closure(closure, &[])
    }

    pub fn call_closure(&mut self, closure: LuaClosure, args: &[Value]) -> LuaResult<Vec<Value>> {
        vm::call_closure(self, closure, args)
    }

    /// Calls any callable value (Lua function, host function, native function, or `__call`).
    pub fn call_value(&mut self, value: &Value, args: &[Value]) -> LuaResult<Vec<Value>> {
        vm::call_value(self, value, args)
    }
}

impl Default for LuaVm {
    fn default() -> Self {
        Self::without_host()
    }
}

pub(crate) fn format_number(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Human-readable value for traces (`nil`, `42`, `"text"`, `<table>`, ...).
pub fn value_debug(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => format_number(*n),
        Value::Str(s) => format!("{s:?}"),
        Value::Table(_) => "<table>".into(),
        Value::Function(_) => "<function>".into(),
        Value::UserData(u) => format!("<userdata {}:{}>", u.kind, u.id),
    }
}

pub(crate) fn raw_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Table(x), Value::Table(y)) => Rc::ptr_eq(x, y),
        (Value::Function(x), Value::Function(y)) => Rc::ptr_eq(x, y),
        (Value::UserData(x), Value::UserData(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

pub(crate) fn metatable_of(v: &Value) -> Option<Value> {
    match v {
        Value::Table(t) => t.borrow().metatable.clone(),
        _ => None,
    }
}

/// A stable map used by hosts for deterministic bookkeeping.
pub type OrderedMap<K, V> = BTreeMap<K, V>;
