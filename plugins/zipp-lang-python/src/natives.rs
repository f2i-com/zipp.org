//! Host-VM-backed Python 3.13 natives (`__zipp_py_write`, `__zipp_py_compile`,
//! `__zipp_py_vfs_read`) + standard-bytecode lowering pass (`lower_py_fast_ops_to_slow`).
//!
//! If the host lacks Python opcodes, rewrite each optional `Instr::Py*`
//! instruction to jump to its existing standard bytecode fallback.

use std::ffi::c_void;
use std::io::Write;

use zipp_bytecode::bytecode::{FuncProto, Instr, PyFile, PyLazy, PY_VFS_FILE_LIMIT};
use zipp_plugin_api::abi::{
    ZippHostVtable, ZippNativeDecl, ZippOwnedBuf, ZippSlice, ZippStatus, ZippVal, ZIPP_VAL_TRUE,
    ZIPP_VAL_UNDEFINED,
};

const STATE_KEY: u64 = 0x5A49_5050_5059_0001; // "ZIPPPY\0\1"

pub(crate) struct PyPluginState {
    pub lazy: PyLazy,
}

extern "C" fn drop_py_state(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { drop(Box::from_raw(ptr as *mut PyPluginState)) };
    }
}

unsafe fn get_state<'a>(
    host: &ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
) -> Option<&'a mut PyPluginState> {
    let existing = (host.vm_plugin_state_get)(vm, STATE_KEY);
    if !existing.is_null() {
        return Some(&mut *(existing as *mut PyPluginState));
    }
    if user_data.is_null() {
        return None;
    }
    let lazy = (*(user_data as *const PyLazy)).clone();
    let boxed = Box::into_raw(Box::new(PyPluginState { lazy }));
    (host.vm_plugin_state_set)(vm, STATE_KEY, boxed as *mut c_void, Some(drop_py_state));
    Some(&mut *boxed)
}

/// Lower every speculative `Instr::Py*` fast-path opcode in `funcs` to an
/// unconditional jump to its emitted `slow` standard-bytecode fallback.
pub(crate) fn lower_py_fast_ops_to_slow(funcs: &mut [FuncProto]) {
    for f in funcs {
        for ins in &mut f.code {
            let slow_target = match *ins {
                Instr::PyArith { slow, .. }
                | Instr::PyAddImm { slow, .. }
                | Instr::PyCompare { slow, .. }
                | Instr::PyJumpCompare { slow, .. }
                | Instr::PyClassOf { slow, .. }
                | Instr::PyDictGet { slow, .. }
                | Instr::PyDictSet { slow, .. }
                | Instr::PyCallEntry { slow, .. }
                | Instr::PyGlobal { slow, .. }
                | Instr::PyStrItem { slow, .. }
                | Instr::PyStrLen { slow, .. }
                | Instr::PyGetAttr { slow, .. }
                | Instr::PySetAttr { slow, .. }
                | Instr::PyIsInstance { slow, .. }
                | Instr::PyGenNext { slow, .. }
                | Instr::PyMethod { slow, .. }
                | Instr::PyModGet { slow, .. }
                | Instr::PyLen { slow, .. }
                | Instr::PyTruth { slow, .. }
                | Instr::PyAttrFn { slow, .. }
                | Instr::PySeq { slow, .. }
                | Instr::PyRaise { slow, .. }
                | Instr::PyCaught { slow, .. }
                | Instr::PyClassAttr { slow, .. }
                | Instr::PyUnpack { slow, .. }
                | Instr::PyMakeExc { slow, .. }
                | Instr::PyExcPop { slow, .. }
                | Instr::PySetItem { slow, .. }
                | Instr::PyCall { slow, .. } => slow,
                Instr::PyGetItem { slow, .. }
                | Instr::PyDictLookup { slow, .. }
                | Instr::PyNew { slow, .. } => slow as u32,
                _ => continue,
            };
            *ins = Instr::Jump { target: slow_target };
        }
        f.fused = Default::default();
    }
}

#[inline]
unsafe fn arg_at(argc: u32, argv: *const ZippVal, idx: usize) -> ZippVal {
    if idx < argc as usize && !argv.is_null() {
        *argv.add(idx)
    } else {
        ZIPP_VAL_UNDEFINED
    }
}

unsafe fn to_str(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<String, ()> {
    let mut buf = ZippOwnedBuf::empty();
    if (host.vm_to_string)(vm, v, &mut buf) != 0 {
        return Err(());
    }
    Ok(buf.to_string_and_free())
}

unsafe fn to_num(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<f64, ()> {
    let mut out = 0.0f64;
    if (host.vm_to_number)(vm, v, &mut out) != 0 {
        return Err(());
    }
    Ok(out)
}

pub(crate) fn native_decls(lazy_ptr: *mut c_void) -> [ZippNativeDecl; 3] {
    [
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_py_write"),
            arity: 3,
            func: py_write,
            user_data: lazy_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_py_compile"),
            arity: 3,
            func: py_compile,
            user_data: lazy_ptr,
        },
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__zipp_py_vfs_read"),
            arity: 1,
            func: py_vfs_read,
            user_data: lazy_ptr,
        },
    ]
}

extern "C" fn py_write(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    _user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let op = to_num(host, vm, arg_at(argc, argv, 0)).unwrap_or(0.0) as i32;
        let to_err = (host.vm_truthy)(vm, arg_at(argc, argv, 1)) != 0;
        let data_v = arg_at(argc, argv, 2);
        match op {
            0 => {
                // Raw chunk write (no extra newline)
                let Ok(text) = to_str(host, vm, data_v) else {
                    return ZippStatus::RuntimeError as i32;
                };
                if to_err {
                    (host.vm_write_stderr)(vm, text.as_ptr(), text.len());
                } else {
                    (host.vm_write_output)(vm, text.as_ptr(), text.len());
                }
            }
            1 => {
                // Line write (append '\n')
                let Ok(mut line) = to_str(host, vm, data_v) else {
                    return ZippStatus::RuntimeError as i32;
                };
                line.push('\n');
                if to_err {
                    (host.vm_write_stderr)(vm, line.as_ptr(), line.len());
                } else {
                    (host.vm_write_output)(vm, line.as_ptr(), line.len());
                }
            }
            2 => {
                // Raw byte array write
                let len = (host.vm_array_len)(vm, data_v);
                if len > 0 {
                    let mut bytes = Vec::with_capacity(len as usize);
                    for i in 0..len as usize {
                        let mut elem = ZIPP_VAL_UNDEFINED;
                        let _ = (host.vm_array_get)(vm, data_v, i, &mut elem);
                        let n = to_num(host, vm, elem).unwrap_or(0.0) as i64;
                        bytes.push((n & 0xFF) as u8);
                    }
                    if to_err {
                        (host.vm_write_stderr)(vm, bytes.as_ptr(), bytes.len());
                    } else {
                        (host.vm_write_output)(vm, bytes.as_ptr(), bytes.len());
                    }
                }
            }
            3 => {
                if to_err {
                    let _ = std::io::stderr().flush();
                } else {
                    let _ = std::io::stdout().flush();
                }
            }
            _ => {}
        }
        *out_ret = ZIPP_VAL_TRUE;
        ZippStatus::Ok as i32
    }
}

extern "C" fn py_compile(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host_ref = &*host;
        let Some(st) = get_state(host_ref, vm, user_data) else {
            let msg = "ImportError: no library modules to compile";
            (host_ref.vm_throw_error)(vm, msg.as_ptr(), msg.len());
            return ZippStatus::RuntimeError as i32;
        };
        let Ok(name) = to_str(host_ref, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let base = (host_ref.vm_func_count)(vm);

        let src_arg = arg_at(argc, argv, 1);
        let mut funcs: Vec<FuncProto> = if argc >= 2 && src_arg != ZIPP_VAL_UNDEFINED {
            let Ok(source) = to_str(host_ref, vm, src_arg) else {
                return ZippStatus::RuntimeError as i32;
            };
            let file_arg = arg_at(argc, argv, 2);
            let file = if argc >= 3 && file_arg != ZIPP_VAL_UNDEFINED {
                to_str(host_ref, vm, file_arg).unwrap_or_default()
            } else {
                format!("{}.py", name.replace('.', "/"))
            };
            match crate::with_host(host, || {
                crate::lang::python_frontend::compile_dynamic_module(
                    &st.lazy, &name, &file, &source, base,
                )
            }) {
                Ok(f) => f,
                Err(e) => {
                    (host_ref.vm_throw_error)(vm, e.as_ptr(), e.len());
                    return ZippStatus::RuntimeError as i32;
                }
            }
        } else if let Some(k) = st.lazy.modules.iter().position(|m| m.name == name) {
            match crate::with_host(host, || (st.lazy.compile)(&st.lazy, k, base)) {
                Ok(arc) => arc.to_vec(),
                Err(e) => {
                    (host_ref.vm_throw_error)(vm, e.as_ptr(), e.len());
                    return ZippStatus::RuntimeError as i32;
                }
            }
        } else if let Some((file, source)) = crate::lang::python_frontend::bundled_source_of(&name)
        {
            match crate::with_host(host, || {
                crate::lang::python_frontend::compile_dynamic_module(
                    &st.lazy, &name, &file, &source, base,
                )
            }) {
                Ok(f) => f,
                Err(e) => {
                    (host_ref.vm_throw_error)(vm, e.as_ptr(), e.len());
                    return ZippStatus::RuntimeError as i32;
                }
            }
        } else {
            *out_ret = ZIPP_VAL_UNDEFINED;
            return ZippStatus::Ok as i32;
        };

        if funcs.is_empty() {
            *out_ret = ZIPP_VAL_UNDEFINED;
            return ZippStatus::Ok as i32;
        }
        if !crate::python_ops(host) {
            lower_py_fast_ops_to_slow(&mut funcs);
        }
        let zbc = zipp_bytecode::codec::encode_functions(&funcs);
        (host_ref.vm_eval_zbc_funcs)(vm, zbc.as_ptr(), zbc.len(), out_ret)
    }
}

extern "C" fn py_vfs_read(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host;
        let Some(st) = get_state(host, vm, user_data) else {
            *out_ret = ZIPP_VAL_UNDEFINED;
            return ZippStatus::Ok as i32;
        };
        let Ok(idx_f) = to_num(host, vm, arg_at(argc, argv, 0)) else {
            *out_ret = ZIPP_VAL_UNDEFINED;
            return ZippStatus::Ok as i32;
        };
        if idx_f < 0.0 || idx_f.fract() != 0.0 {
            *out_ret = ZIPP_VAL_UNDEFINED;
            return ZippStatus::Ok as i32;
        }
        let read_buf;
        let bytes: &[u8] = match st.lazy.files.get(idx_f as usize) {
            Some(PyFile::Bytes(b)) => b,
            Some(PyFile::Deferred { read, .. }) => match read() {
                Some(b) if b.len() <= PY_VFS_FILE_LIMIT => {
                    read_buf = b;
                    &read_buf
                }
                _ => {
                    *out_ret = ZIPP_VAL_UNDEFINED;
                    return ZippStatus::Ok as i32;
                }
            },
            None => {
                *out_ret = ZIPP_VAL_UNDEFINED;
                return ZippStatus::Ok as i32;
            }
        };
        let latin1 = (host.vm_alloc_latin1)(vm, bytes.as_ptr(), bytes.len());
        let d1 = (host.vm_root_push)(vm, latin1);
        let helper_src = "(function(s){var u=new Uint8Array(s.length);for(var i=0;i<s.length;i++)u[i]=s.charCodeAt(i);return u;})";
        let mut helper_fn = ZIPP_VAL_UNDEFINED;
        let rc = (host.vm_eval_js)(vm, helper_src.as_ptr(), helper_src.len(), &mut helper_fn);
        if rc != ZippStatus::Ok as i32 {
            (host.vm_root_pop)(vm, d1);
            return rc;
        }
        let d2 = (host.vm_root_push)(vm, helper_fn);
        let call_args = [latin1];
        let rc2 = (host.vm_call)(
            vm,
            helper_fn,
            ZIPP_VAL_UNDEFINED,
            call_args.as_ptr(),
            1,
            out_ret,
        );
        (host.vm_root_pop)(vm, d2);
        (host.vm_root_pop)(vm, d1);
        rc2
    }
}

/// Registered only by the CLI, with a fresh change log for this invocation.
pub(crate) fn project_decl(project: &mut super::project::Project) -> ZippNativeDecl {
    ZippNativeDecl {
        name: ZippSlice::from_static_str("__zipp_py_project_change"),
        arity: 2,
        func: project_change,
        user_data: std::ptr::from_mut(project).cast(),
    }
}

extern "C" fn project_change(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    // SAFETY: run_zbc_program is synchronous, and project_decl's log
    // remains exclusively available to this callback until it returns.
    unsafe {
        let project = user_data.cast::<super::project::Project>();
        if arg_at(argc, argv, 0) == ZIPP_VAL_UNDEFINED {
            (*project).complete = true;
            *out_ret = ZIPP_VAL_UNDEFINED;
            return ZippStatus::Ok as i32;
        }
        let host = &*host;
        let Ok(path) = to_str(host, vm, arg_at(argc, argv, 0)) else {
            return ZippStatus::RuntimeError as i32;
        };
        let bytes = match arg_at(argc, argv, 1) {
            ZIPP_VAL_UNDEFINED => None,
            value => {
                let Ok(text) = to_str(host, vm, value) else {
                    return ZippStatus::RuntimeError as i32;
                };
                Some(text)
            }
        };
        (*project).complete = false;
        (*project).changes.push((path, bytes));
        *out_ret = ZIPP_VAL_UNDEFINED;
        ZippStatus::Ok as i32
    }
}
