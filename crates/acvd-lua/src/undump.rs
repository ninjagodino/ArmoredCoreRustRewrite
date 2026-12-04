//! Lua 5.0 chunk reader for the Armored Core V / Verdict Day variant.
//!
//! Header (22 bytes):
//!
//! ```text
//! 1b 4c 75 61 50   signature "\x1bLua" + version 0x50
//! 01               endianness (1 = little, 0 = big)
//! 04 04 04         sizeof(int), sizeof(size_t), sizeof(Instruction)
//! 06 08 09 09      instruction field widths OP/A/B/C
//! 08               sizeof(lua_Number)
//! ?? x8            test lua_Number (ignored)
//! ```
//!
//! Each function then stores source, place info, debug arrays, upvalue names, constants,
//! nested prototypes and finally code (the Lua 5.0 `LoadFunction` order).

use std::rc::Rc;

use crate::{LuaError, LuaResult, Value};

#[derive(Debug, Clone)]
pub struct LocalVar {
    pub name: String,
    pub start_pc: i32,
    pub end_pc: i32,
}

#[derive(Debug, Clone)]
pub struct Proto {
    pub source: String,
    pub line_defined: i32,
    pub nups: u8,
    pub num_params: u8,
    pub is_vararg: u8,
    pub max_stack: u8,
    pub line_info: Vec<i32>,
    pub locals: Vec<LocalVar>,
    pub upvalue_names: Vec<String>,
    pub constants: Vec<Value>,
    pub protos: Vec<Rc<Proto>>,
    pub code: Vec<u32>,
}

const SIGNATURE: &[u8] = b"\x1bLua";
const VERSION: u8 = 0x50;

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    little: bool,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], little: bool) -> Self {
        Self { data, at: 0, little }
    }

    fn bytes(&mut self, n: usize) -> LuaResult<&'a [u8]> {
        let end = self.at.checked_add(n).ok_or_else(|| err("offset overflow"))?;
        if end > self.data.len() {
            return Err(err(format!(
                "unexpected end of chunk at {:#x} (need {n} bytes)",
                self.at
            )));
        }
        let out = &self.data[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn u8(&mut self) -> LuaResult<u8> {
        Ok(self.bytes(1)?[0])
    }

    fn i32(&mut self) -> LuaResult<i32> {
        let b: [u8; 4] = self.bytes(4)?.try_into().unwrap();
        Ok(if self.little {
            i32::from_le_bytes(b)
        } else {
            i32::from_be_bytes(b)
        })
    }

    fn u32(&mut self) -> LuaResult<u32> {
        let b: [u8; 4] = self.bytes(4)?.try_into().unwrap();
        Ok(if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }

    fn f64(&mut self) -> LuaResult<f64> {
        let b: [u8; 8] = self.bytes(8)?.try_into().unwrap();
        Ok(if self.little {
            f64::from_le_bytes(b)
        } else {
            f64::from_be_bytes(b)
        })
    }

    /// Lua 5.0 strings are length-prefixed and include the trailing NUL.
    fn string(&mut self) -> LuaResult<String> {
        let len = self.u32()? as usize;
        if len == 0 {
            return Ok(String::new());
        }
        let mut bytes = self.bytes(len)?.to_vec();
        if bytes.last() == Some(&0) {
            bytes.pop();
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn err(msg: impl Into<String>) -> LuaError {
    LuaError::new(msg)
}

/// Reads one chunk.
pub fn undump(data: &[u8]) -> LuaResult<Proto> {
    if data.len() < 5 || &data[..4] != SIGNATURE {
        return Err(err("not a Lua chunk (missing \\x1bLua signature)"));
    }
    if data[4] != VERSION {
        return Err(err(format!(
            "unsupported Lua version {:#x} (need 5.0)",
            data[4]
        )));
    }
    let mut r = Reader::new(data, false);
    r.at = 5;
    let endian = r.u8()?;
    let little = match endian {
        1 => true,
        0 => false,
        other => return Err(err(format!("unsupported Lua endianness {other}"))),
    };
    r.little = little;
    let int_size = r.u8()?;
    let size_t = r.u8()?;
    let instruction = r.u8()?;
    let op_bits = r.u8()?;
    let a_bits = r.u8()?;
    let b_bits = r.u8()?;
    let c_bits = r.u8()?;
    let number = r.u8()?;
    if (int_size, size_t, instruction, number) != (4, 4, 4, 8) {
        return Err(err(format!(
            "unsupported Lua sizes int={int_size} size_t={size_t} instruction={instruction} number={number}"
        )));
    }
    if (op_bits, a_bits, b_bits, c_bits) != (6, 8, 9, 9) {
        return Err(err(format!(
            "unsupported Lua field widths OP={op_bits} A={a_bits} B={b_bits} C={c_bits}"
        )));
    }
    // Test lua_Number (8 bytes) proves the host number format; we do not need its value.
    let _test_number = r.f64()?;
    let proto = read_proto(&mut r)?;
    Ok(proto)
}

fn read_proto(r: &mut Reader<'_>) -> LuaResult<Proto> {
    let source = r.string()?;
    let line_defined = r.i32()?;
    let nups = r.u8()?;
    let num_params = r.u8()?;
    let is_vararg = r.u8()?;
    let max_stack = r.u8()?;

    let nline = r.u32()? as usize;
    let mut line_info = Vec::with_capacity(nline);
    for _ in 0..nline {
        line_info.push(r.i32()?);
    }

    let nloc = r.u32()? as usize;
    let mut locals = Vec::with_capacity(nloc);
    for _ in 0..nloc {
        let name = r.string()?;
        let start_pc = r.i32()?;
        let end_pc = r.i32()?;
        locals.push(LocalVar {
            name,
            start_pc,
            end_pc,
        });
    }

    let nup = r.u32()? as usize;
    let mut upvalue_names = Vec::with_capacity(nup);
    for _ in 0..nup {
        upvalue_names.push(r.string()?);
    }

    let nconst = r.u32()? as usize;
    let mut constants = Vec::with_capacity(nconst);
    for _ in 0..nconst {
        constants.push(read_constant(r)?);
    }

    let nproto = r.u32()? as usize;
    let mut protos = Vec::with_capacity(nproto);
    for _ in 0..nproto {
        protos.push(Rc::new(read_proto(r)?));
    }

    let ncode = r.u32()? as usize;
    let mut code = Vec::with_capacity(ncode);
    for _ in 0..ncode {
        code.push(r.u32()?);
    }

    if line_info.len() != code.len() {
        return Err(err(format!(
            "line info count {} does not match code count {}",
            line_info.len(),
            code.len()
        )));
    }
    if upvalue_names.len() != nups as usize {
        return Err(err(format!(
            "upvalue name count {} does not match nups {nups}",
            upvalue_names.len()
        )));
    }

    Ok(Proto {
        source,
        line_defined,
        nups,
        num_params,
        is_vararg,
        max_stack,
        line_info,
        locals,
        upvalue_names,
        constants,
        protos,
        code,
    })
}

fn read_constant(r: &mut Reader<'_>) -> LuaResult<Value> {
    let tag = r.u8()?;
    match tag {
        0 => Ok(Value::Nil),
        1 => Ok(Value::Bool(r.u8()? != 0)),
        3 => Ok(Value::Number(r.f64()?)),
        4 => Ok(Value::str(r.string()?)),
        other => Err(err(format!("unsupported Lua constant tag {other}"))),
    }
}
