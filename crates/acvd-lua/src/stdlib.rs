//! Minimal Lua 5.0 base library: only what the AI scripts use, plus deterministic table helpers.

use std::rc::Rc;

use crate::vm::{call_value, to_string_value};
use crate::{Function, LuaError, LuaResult, LuaVm, NativeFn, Table, Value};

fn native(f: NativeFn) -> Value {
    Value::Function(Rc::new(Function::Native(f)))
}

pub(crate) fn install(vm: &mut LuaVm) {
    for (name, f) in [
        ("assert", assert as NativeFn),
        ("type", type_ as NativeFn),
        ("tostring", tostring as NativeFn),
        ("tonumber", tonumber as NativeFn),
        ("setmetatable", setmetatable as NativeFn),
        ("getmetatable", getmetatable as NativeFn),
        ("rawget", rawget as NativeFn),
        ("rawset", rawset as NativeFn),
        ("rawequal", rawequal as NativeFn),
        ("next", next as NativeFn),
        ("pairs", pairs as NativeFn),
        ("ipairs", ipairs as NativeFn),
        ("select", select as NativeFn),
        ("unpack", unpack as NativeFn),
        ("error", error as NativeFn),
        ("pcall", pcall as NativeFn),
        ("print", print as NativeFn),
    ] {
        vm.set_global(name, native(f));
    }

    let string = vm.new_table();
    for (name, f) in [
        ("len", string_len as NativeFn),
        ("sub", string_sub as NativeFn),
        ("rep", string_rep as NativeFn),
        ("format", string_format as NativeFn),
    ] {
        vm.set_field(&string, name, native(f));
    }
    vm.set_global("string", string);

    let math = vm.new_table();
    for (name, f) in [
        ("floor", math_floor as NativeFn),
        ("ceil", math_ceil as NativeFn),
        ("abs", math_abs as NativeFn),
        ("sqrt", math_sqrt as NativeFn),
        ("min", math_min as NativeFn),
        ("max", math_max as NativeFn),
    ] {
        vm.set_field(&math, name, native(f));
    }
    vm.set_global("math", math);

    let table = vm.new_table();
    for (name, f) in [
        ("insert", table_insert as NativeFn),
        ("remove", table_remove as NativeFn),
        ("concat", table_concat as NativeFn),
        ("getn", table_getn as NativeFn),
    ] {
        vm.set_field(&table, name, native(f));
    }
    vm.set_global("table", table);
}

fn expect_table(args: &[Value], i: usize) -> LuaResult<Rc<std::cell::RefCell<Table>>> {
    match args.get(i) {
        Some(Value::Table(t)) => Ok(Rc::clone(t)),
        other => Err(LuaError::new(format!(
            "table expected, got {}",
            other.map(Value::type_name).unwrap_or("nil")
        ))),
    }
}

fn assert(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    if args.first().map(Value::truthy).unwrap_or(false) {
        Ok(args.get(0).cloned().into_iter().collect())
    } else {
        let message = args
            .get(1)
            .map(to_string_value)
            .unwrap_or_else(|| "assertion failed!".into());
        Err(LuaError::new(message))
    }
}

fn type_(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::str(
        args.first().map(Value::type_name).unwrap_or("nil"),
    )])
}

fn tostring(vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let v = args.first().cloned().unwrap_or(Value::Nil);
    if let Some(mm) = crate::metatable_of(&v)
        .and_then(|mt| match mt {
            Value::Table(t) => t.borrow().raw_get_str("__tostring"),
            _ => None,
        })
    {
        let mut out = call_value(vm, &mm, &[v])?;
        return Ok(vec![out.drain(..).next().unwrap_or(Value::Nil)]);
    }
    Ok(vec![Value::str(to_string_value(&v))])
}

fn tonumber(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let Some(value) = args.first() else {
        return Ok(vec![Value::Nil]);
    };
    if let Some(base) = args.get(1).and_then(Value::as_number) {
        let base = base as u32;
        if !(2..=36).contains(&base) {
            return Err(LuaError::new("bad argument #2 to 'tonumber' (base out of range)"));
        }
        let s = match value.as_str() {
            Some(s) => s,
            None => return Ok(vec![Value::Nil]),
        };
        return Ok(vec![match i64::from_str_radix(s.trim(), base) {
            Ok(n) => Value::Number(n as f64),
            Err(_) => Value::Nil,
        }]);
    }
    match value {
        Value::Number(n) => Ok(vec![Value::Number(*n)]),
        Value::Str(s) => Ok(vec![match s.trim().parse::<f64>() {
            Ok(n) => Value::Number(n),
            Err(_) => Value::Nil,
        }]),
        _ => Ok(vec![Value::Nil]),
    }
}

fn setmetatable(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let mt = args.get(1).cloned().unwrap_or(Value::Nil);
    match &mt {
        Value::Nil => table.borrow_mut().metatable = None,
        Value::Table(_) => table.borrow_mut().metatable = Some(mt),
        other => {
            return Err(LuaError::new(format!(
                "nil or table expected, got {}",
                other.type_name()
            )))
        }
    }
    Ok(vec![Value::Table(table)])
}

fn getmetatable(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![crate::metatable_of(
        args.first().unwrap_or(&Value::Nil),
    )
    .unwrap_or(Value::Nil)])
}

fn rawget(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let key = args.get(1).cloned().unwrap_or(Value::Nil);
    let value = table.borrow().raw_get(&key).unwrap_or(Value::Nil);
    Ok(vec![value])
}

fn rawset(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let key = args.get(1).cloned().unwrap_or(Value::Nil);
    let value = args.get(2).cloned().unwrap_or(Value::Nil);
    table.borrow_mut().raw_set(key, value);
    Ok(vec![Value::Table(table)])
}

fn rawequal(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Bool(crate::raw_eq(
        args.first().unwrap_or(&Value::Nil),
        args.get(1).unwrap_or(&Value::Nil),
    ))])
}

fn next(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let previous = args.get(1).cloned().unwrap_or(Value::Nil);
    let t = table.borrow();
    let result = if matches!(previous, Value::Nil) {
        match t.entries().next() {
            Some((k, v)) => vec![k.to_value(), v.clone()],
            None => vec![Value::Nil],
        }
    } else {
        let Some(key) = crate::Key::from_value(&previous) else {
            return Ok(vec![Value::Nil]);
        };
        let Some(pos) = t.entries().position(|(k, _)| *k == key) else {
            return Err(LuaError::new("invalid key to 'next'"));
        };
        match t.entries().nth(pos + 1) {
            Some((k, v)) => vec![k.to_value(), v.clone()],
            None => vec![Value::Nil],
        }
    };
    drop(t);
    Ok(result)
}

fn pairs(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = args.first().cloned().unwrap_or(Value::Nil);
    Ok(vec![native(next as NativeFn), table, Value::Nil])
}

fn ipairs(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = args.first().cloned().unwrap_or(Value::Nil);
    Ok(vec![native(ipairs_iter as NativeFn), table, Value::Number(0.0)])
}

fn ipairs_iter(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let i = args.get(1).and_then(Value::as_number).unwrap_or(0.0) as i64 + 1;
    let value = match args.first() {
        Some(Value::Table(t)) => t.borrow().get_int(i),
        _ => Value::Nil,
    };
    if value.is_nil() {
        Ok(vec![Value::Nil])
    } else {
        Ok(vec![Value::Number(i as f64), value])
    }
}

fn select(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let Some(first) = args.first() else {
        return Err(LuaError::new("bad argument #1 to 'select'"));
    };
    if let Value::Str(s) = first {
        if &**s == "#" {
            return Ok(vec![Value::Number((args.len() - 1) as f64)]);
        }
    }
    let n = first
        .as_number()
        .ok_or_else(|| LuaError::new("bad argument #1 to 'select' (number expected)"))?;
    let start = if n < 0.0 {
        (args.len() as f64 + n).max(1.0) as usize
    } else {
        n as usize
    };
    Ok(args.iter().skip(start).cloned().collect())
}

fn unpack(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let t = table.borrow();
    let i = args.get(1).and_then(Value::as_number).unwrap_or(1.0) as i64;
    let j = args
        .get(2)
        .and_then(Value::as_number)
        .unwrap_or_else(|| t.length() as f64) as i64;
    let mut out = Vec::new();
    for k in i..=j {
        out.push(t.get_int(k));
    }
    Ok(out)
}

fn error(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Err(LuaError::new(
        args.first()
            .map(to_string_value)
            .unwrap_or_else(|| "error".into()),
    ))
}

fn pcall(vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let Some(function) = args.first().cloned() else {
        return Ok(vec![
            Value::Bool(false),
            Value::str("bad argument #1 to 'pcall'"),
        ]);
    };
    match call_value(vm, &function, &args[1..]) {
        Ok(mut results) => {
            let mut out = vec![Value::Bool(true)];
            out.append(&mut results);
            Ok(out)
        }
        Err(e) => Ok(vec![Value::Bool(false), Value::str(e.message)]),
    }
}

fn print(_vm: &mut LuaVm, _args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(Vec::new())
}

fn string_arg(args: &[Value], i: usize) -> LuaResult<String> {
    args.get(i)
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .ok_or_else(|| LuaError::new("string expected"))
}

fn string_len(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Number(string_arg(args, 0)?.len() as f64)])
}

fn string_sub(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let s = string_arg(args, 0)?;
    let len = s.len() as i64;
    let mut i = args.get(1).and_then(Value::as_number).unwrap_or(1.0) as i64;
    let mut j = args.get(2).and_then(Value::as_number).unwrap_or(-1.0) as i64;
    if i < 0 {
        i = (len + i + 1).max(1);
    }
    if j < 0 {
        j = len + j + 1;
    }
    if i < 1 {
        i = 1;
    }
    if j > len {
        j = len;
    }
    if i > j {
        return Ok(vec![Value::str("")]);
    }
    Ok(vec![Value::str(&s[(i - 1) as usize..j as usize])])
}

fn string_rep(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let s = string_arg(args, 0)?;
    let n = args.get(1).and_then(Value::as_number).unwrap_or(0.0).max(0.0) as usize;
    Ok(vec![Value::str(s.repeat(n))])
}

fn string_format(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let fmt = string_arg(args, 0)?;
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    let mut arg = 1;
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let spec = chars.next().unwrap_or('%');
        match spec {
            '%' => out.push('%'),
            's' => {
                out.push_str(&to_string_value(args.get(arg).unwrap_or(&Value::Nil)));
                arg += 1;
            }
            'd' | 'i' => {
                let n = args.get(arg).and_then(Value::as_number).unwrap_or(0.0) as i64;
                out.push_str(&n.to_string());
                arg += 1;
            }
            'f' | 'g' => {
                let n = args.get(arg).and_then(Value::as_number).unwrap_or(0.0);
                out.push_str(&format!("{n}"));
                arg += 1;
            }
            'q' => {
                let s = to_string_value(args.get(arg).unwrap_or(&Value::Nil));
                out.push('"');
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        _ => out.push(c),
                    }
                }
                out.push('"');
                arg += 1;
            }
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    Ok(vec![Value::str(out)])
}

fn math_floor(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Number(
        args.first().and_then(Value::as_number).unwrap_or(0.0).floor(),
    )])
}

fn math_ceil(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Number(
        args.first().and_then(Value::as_number).unwrap_or(0.0).ceil(),
    )])
}

fn math_abs(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Number(
        args.first().and_then(Value::as_number).unwrap_or(0.0).abs(),
    )])
}

fn math_sqrt(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Number(
        args.first().and_then(Value::as_number).unwrap_or(0.0).sqrt(),
    )])
}

fn math_min(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Number(
        args.iter()
            .filter_map(Value::as_number)
            .fold(f64::INFINITY, f64::min),
    )])
}

fn math_max(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    Ok(vec![Value::Number(
        args.iter()
            .filter_map(Value::as_number)
            .fold(f64::NEG_INFINITY, f64::max),
    )])
}

fn table_insert(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let (pos, value) = if args.len() >= 3 {
        (
            args[1].as_number().unwrap_or(1.0) as i64,
            args[2].clone(),
        )
    } else {
        (table.borrow().length() + 1, args.get(1).cloned().unwrap_or(Value::Nil))
    };
    let len = table.borrow().length();
    let mut t = table.borrow_mut();
    for i in (pos..=len).rev() {
        let v = t.get_int(i);
        t.set_int(i + 1, v);
    }
    t.set_int(pos, value);
    Ok(Vec::new())
}

fn table_remove(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let len = table.borrow().length();
    let pos = args.get(1).and_then(Value::as_number).unwrap_or(len as f64) as i64;
    let mut t = table.borrow_mut();
    let old = t.get_int(pos);
    for i in pos..=len {
        let v = t.get_int(i + 1);
        t.set_int(i, v);
    }
    Ok(vec![old])
}

fn table_concat(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let sep = args.get(1).and_then(Value::as_str).unwrap_or_else(|| Rc::from(""));
    let t = table.borrow();
    let mut parts = Vec::new();
    for i in 1..=t.length() {
        parts.push(to_string_value(&t.get_int(i)));
    }
    Ok(vec![Value::str(parts.join(&sep))])
}

fn table_getn(_vm: &mut LuaVm, args: &[Value]) -> LuaResult<Vec<Value>> {
    let table = expect_table(args, 0)?;
    let len = table.borrow().length();
    Ok(vec![Value::Number(len as f64)])
}
