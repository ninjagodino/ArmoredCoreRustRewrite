//! Lua 5.0 conformance: undump the shipped AI chunks and run them with a recording host.

use std::cell::RefCell;
use std::rc::Rc;

use acvd_formats::vfs::{self, Disc};
use acvd_lua::{value_debug, Host, LuaResult, LuaVm, Value};

fn vd_disc() -> Option<Disc> {
    let path = vfs::repo_root().join(vfs::X360_ISO);
    path.is_file().then(|| Disc::open(&path).unwrap())
}

#[derive(Default)]
struct Recorder {
    calls: RefCell<Vec<(String, Vec<String>)>>,
    registered: RefCell<Vec<String>>,
    aicontext: RefCell<Option<Value>>,
}

impl Host for Recorder {
    fn call(&self, vm: &mut LuaVm, name: &str, args: &[Value]) -> LuaResult<Vec<Value>> {
        self.calls
            .borrow_mut()
            .push((name.to_string(), args.iter().map(value_debug).collect()));
        match name {
            "RegistInitializeFuncitonName" => {
                if let Some(n) = args.first().and_then(Value::as_str) {
                    self.registered.borrow_mut().push(n.to_string());
                }
                Ok(Vec::new())
            }
            "LoadAIStdScriptFile" | "LoadLuaFile" => Ok(Vec::new()),
            "GetAiContext" => Ok(vec![self.aicontext.borrow().clone().unwrap_or(Value::Nil)]),
            "GetSelfID" => Ok(vec![Value::Number(101001.0)]),
            "CallAIMethod" => {
                if let Some(function) = args.get(2).cloned() {
                    let this = args.get(1).cloned().unwrap_or(Value::Nil);
                    vm.call_value(&function, &[this])
                } else {
                    Ok(Vec::new())
                }
            }
            _ => Ok(vec![Value::Nil]),
        }
    }
}

fn load_chunk(path: &str) -> Option<(Rc<Recorder>, LuaVm, Vec<u8>)> {
    let disc = vd_disc()?;
    let bytes = disc.read(path).ok()?;
    let recorder = Rc::new(Recorder::default());
    let vm = LuaVm::new(recorder.clone());
    Some((recorder, vm, bytes))
}

#[test]
fn undumps_shipped_chunks() {
    let Some(disc) = vd_disc() else { return };
    for path in ["script/enemy/e6010.lc", "script/ch0101/ac_0301.lc"] {
        let bytes = disc.read(path).unwrap();
        assert_eq!(&bytes[..5], b"\x1bLuaP", "{path}");
        let proto = acvd_lua::undump::undump(&bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(!proto.code.is_empty(), "{path} has no code");
        assert_eq!(proto.line_info.len(), proto.code.len(), "{path}");
    }
}

#[test]
fn runs_e6010_initial_setup() {
    let Some((recorder, mut vm, bytes)) = load_chunk("script/enemy/e6010.lc") else {
        return;
    };
    vm.run(&bytes).unwrap();
    assert_eq!(
        &*recorder.registered.borrow(),
        &["e6010_boss_InitialSetup".to_string()]
    );
    let init = vm.get_global("e6010_boss_InitialSetup");
    let context = vm.new_table();
    vm.call_value(&init, &[context]).unwrap();

    let names: Vec<String> = recorder
        .calls
        .borrow()
        .iter()
        .map(|(n, _)| n.clone())
        .collect();
    for expected in [
        "LoadAIStdScriptFile",
        "LogAI",
        "DefaultSetup",
        "Targetting_CatchUpWithConeInSide",
        "IniOp_Nothing",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing {expected}: {names:?}"
        );
    }
}

#[test]
fn runs_ac0301_initial_setup() {
    let Some((recorder, mut vm, bytes)) = load_chunk("script/ch0101/ac_0301.lc") else {
        return;
    };

    // Host objects the script expects to exist before its top-level `setmetatable` runs.
    let aicontext = vm.new_table();
    vm.define_host_method(&aicontext, "GetSelfID", "GetSelfID");
    recorder.aicontext.replace(Some(aicontext));

    let context = vm.new_table();
    vm.define_host_method(&context, "GetAiContext", "GetAiContext");
    let all_ai = vm.new_table();
    vm.set_global("g_ALL_AI_TABLE", all_ai);
    let ai_util = vm.new_table();
    vm.define_host_method(&ai_util, "CallAIMethod", "CallAIMethod");
    vm.set_global("AIUtil", ai_util);

    let default_ai = vm.new_table();
    for method in [
        "SetPathFollowMode_HorizontalApproach",
        "AddMoveLayer",
        "AddInitialShootLayer",
        "AddLayer_EveryFrame",
        "AddInitialLayer",
    ] {
        vm.define_host_method(&default_ai, method, method);
    }
    vm.set_global("CLASS_DefaultMemberAI", default_ai);

    for name in [
        "AddGlobalValue",
        "SetBoostState",
        "SetFlyMode",
        "SetAltitudeParam",
        "SetMoveMode",
    ] {
        vm.define_host(name);
    }

    vm.run(&bytes).unwrap();
    assert!(recorder
        .registered
        .borrow()
        .iter()
        .any(|n| n == "mission_0301_InitialSetup"));

    let init = vm.get_global("mission_0301_InitialSetup");
    vm.call_value(&init, &[context]).unwrap();

    let names: Vec<String> = recorder
        .calls
        .borrow()
        .iter()
        .map(|(n, _)| n.clone())
        .collect();
    for expected in [
        "GetAiContext",
        "GetSelfID",
        "CallAIMethod",
        "SetPathFollowMode_HorizontalApproach",
        "AddMoveLayer",
        "AddInitialShootLayer",
        "AddLayer_EveryFrame",
        "AddInitialLayer",
        "AddGlobalValue",
        "SetBoostState",
        "SetFlyMode",
        "SetAltitudeParam",
        "SetMoveMode",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing {expected}: {names:?}"
        );
    }
    assert_eq!(
        names
            .iter()
            .filter(|n| *n == "AddInitialShootLayer")
            .count(),
        3
    );
    assert_eq!(
        names.iter().filter(|n| *n == "AddLayer_EveryFrame").count(),
        3
    );
}
