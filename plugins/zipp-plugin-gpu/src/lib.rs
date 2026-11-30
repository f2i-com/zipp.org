//! Dynamic C-ABI v2 native WebGPU accelerator plugin (`zipp_plugin_gpu.dll` / `.so` / `.dylib`).
//!
//! Keeps core `zipp.exe` completely free of `wgpu` and Windows/OS graphics DLLs
//! (`dxgi.dll`, `user32.dll`, `setupapi.dll`, `oleaut32.dll`), loading GPU
//! acceleration dynamically on demand for `zipp py` (`torch.compile` / `zipp_gpu`)
//! and `zipp gpu [info|probe]`.

use std::ffi::c_void;

use zipp_gpu::{GpuHost, GpuOptions, SyncBridge};
use zipp_plugin_api::abi::{
    zipp_val_f64, ZippHostVtable, ZippOwnedBuf, ZippPluginKind, ZippPluginV1, ZippSlice,
    ZippStatus, ZippVal, ZIPP_PLUGIN_ABI_VERSION, ZIPP_VAL_UNDEFINED,
};
use zipp_vm::embed::HostCtx;

const GPU_STATE_KEY: u64 = 0x5A49_5050_4750_5501; // "ZIPPGPU\1"

struct PerVmGpuState {
    bridge: SyncBridge,
}

extern "C" fn drop_gpu_state(ptr: *mut c_void) {
    if !ptr.is_null() {
        unsafe { drop(Box::from_raw(ptr as *mut PerVmGpuState)) };
    }
}

/// Bridges `zipp_gpu::SyncBridge`'s [`HostCtx`] calls across the C-ABI v2
/// [`ZippHostVtable`] without holding any direct `&mut Vm` across DLL boundaries.
struct VtableHostCtx {
    host: *const ZippHostVtable,
    vm: *mut c_void,
}

impl HostCtx for VtableHostCtx {
    fn typed_array_region(&mut self, name: &str) -> Result<(usize, usize, u8), String> {
        let host = unsafe { &*self.host };
        let mut ptr: usize = 0;
        let mut count: usize = 0;
        let mut kind: u8 = 0;
        let mut err = ZippOwnedBuf::empty();
        let rc = (host.vm_typed_array_region)(
            self.vm,
            name.as_ptr(),
            name.len(),
            &mut ptr,
            &mut count,
            &mut kind,
            &mut err,
        );
        if rc == ZippStatus::Ok as i32 {
            Ok((ptr, count, kind))
        } else {
            let msg = err.to_string_and_free();
            Err(if msg.is_empty() {
                format!("TypeError: cannot resolve TypedArray '{name}'")
            } else {
                msg
            })
        }
    }

    fn call_global_numbers(&mut self, name: &str, args: &[f64]) -> Result<f64, String> {
        let host = unsafe { &*self.host };
        let mut callee: ZippVal = ZIPP_VAL_UNDEFINED;
        if (host.vm_get_global)(self.vm, name.as_ptr(), name.len(), &mut callee)
            != ZippStatus::Ok as i32
        {
            return Err(format!("ReferenceError: global '{name}' not found"));
        }
        let boxed: Vec<ZippVal> = args.iter().map(|&n| zipp_val_f64(n)).collect();
        let mut out_val: ZippVal = ZIPP_VAL_UNDEFINED;
        let rc = (host.vm_call)(
            self.vm,
            callee,
            ZIPP_VAL_UNDEFINED,
            boxed.as_ptr(),
            boxed.len() as u32,
            &mut out_val,
        );
        if rc != ZippStatus::Ok as i32 {
            return Err(format!("Error: calling global '{name}' failed"));
        }
        let mut out_num = 0.0f64;
        if (host.vm_to_number)(self.vm, out_val, &mut out_num) != ZippStatus::Ok as i32 {
            return Err(format!("TypeError: global '{name}' result is not numeric"));
        }
        Ok(out_num)
    }
}

unsafe fn arg_to_str(host: &ZippHostVtable, vm: *mut c_void, v: ZippVal) -> Result<String, ()> {
    let mut buf = ZippOwnedBuf::empty();
    if (host.vm_to_string)(vm, v, &mut buf) != ZippStatus::Ok as i32 {
        return Err(());
    }
    Ok(buf.to_string_and_free())
}

extern "C" fn gpu_host_call(
    host_ptr: *const ZippHostVtable,
    vm: *mut c_void,
    _user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    unsafe {
        let host = &*host_ptr;
        if argc == 0 || argv.is_null() {
            let msg = "TypeError: __zippHostCall requires a kind string";
            (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
            return ZippStatus::RuntimeError as i32;
        }
        let Ok(kind) = arg_to_str(host, vm, *argv) else {
            return ZippStatus::RuntimeError as i32;
        };
        let mut args = Vec::with_capacity(argc.saturating_sub(1) as usize);
        for i in 1..argc as usize {
            match arg_to_str(host, vm, *argv.add(i)) {
                Ok(s) => args.push(s),
                Err(()) => return ZippStatus::RuntimeError as i32,
            }
        }
        let state_ptr = (host.vm_plugin_state_get)(vm, GPU_STATE_KEY);
        if state_ptr.is_null() {
            let msg = "RuntimeError: native GPU host not attached";
            (host.vm_throw_error)(vm, msg.as_ptr(), msg.len());
            return ZippStatus::RuntimeError as i32;
        }
        let state = &mut *(state_ptr as *mut PerVmGpuState);
        let mut ctx = VtableHostCtx {
            host: host_ptr,
            vm,
        };
        match state.bridge.call(&mut ctx, &kind, &args) {
            Ok(reply) => {
                *out_ret = (host.vm_alloc_str)(vm, reply.as_ptr(), reply.len());
                ZippStatus::Ok as i32
            }
            Err(err) => {
                (host.vm_throw_error)(vm, err.as_ptr(), err.len());
                ZippStatus::RuntimeError as i32
            }
        }
    }
}

extern "C" fn gpu_attach_vm(host_ptr: *const ZippHostVtable, vm: *mut c_void) -> i32 {
    if host_ptr.is_null() || vm.is_null() {
        return ZippStatus::InvalidArg as i32;
    }
    let host = unsafe { &*host_ptr };
    if !host.is_compatible() {
        return ZippStatus::InternalError as i32;
    }
    if zipp_gpu::disabled_by_env() {
        return ZippStatus::Ok as i32;
    }
    let log = std::env::var_os("ZIPP_GPU_LOG").is_some();
    let boxed = Box::into_raw(Box::new(PerVmGpuState {
        bridge: SyncBridge::new(GpuOptions::from_env(), log),
    }));
    (host.vm_plugin_state_set)(vm, GPU_STATE_KEY, boxed as *mut c_void, Some(drop_gpu_state));
    let name = b"__zippHostCall";
    (host.vm_register_native)(
        vm,
        name.as_ptr(),
        name.len(),
        4,
        gpu_host_call,
        std::ptr::null_mut(),
    )
}

extern "C" fn gpu_run_cli(
    host_ptr: *const ZippHostVtable,
    argc: u32,
    argv: *const ZippSlice,
) -> i32 {
    if host_ptr.is_null() || !unsafe { (&*host_ptr).is_compatible() } {
        eprintln!("zipp gpu: plugin host ABI mismatch");
        return 1;
    }
    let mut args = Vec::new();
    if !argv.is_null() && argc > 0 {
        let slice = unsafe { std::slice::from_raw_parts(argv, argc as usize) };
        for s in slice {
            args.push(unsafe { s.as_str() }.to_owned());
        }
    }
    let sub = args.first().map(String::as_str).unwrap_or("info");
    match sub {
        "info" | "probe" | "status" => {
            if zipp_gpu::disabled_by_env() {
                println!("GPU disabled by environment (ZIPP_GPU)");
                return 0;
            }
            let opts = GpuOptions::from_env();
            match GpuHost::open(&opts) {
                Ok(Some(host)) => {
                    let a = host.adapter();
                    println!("adapter: {}", a.describe());
                    println!("backend: {}", a.backend);
                    println!("name:    {}", a.name);
                    println!("device:  {}", a.device_type);
                    0
                }
                Ok(None) => {
                    println!("No hardware WebGPU adapter available; graphs fall back to CPU kernels.");
                    0
                }
                Err(e) => {
                    eprintln!("zipp gpu: {e}");
                    1
                }
            }
        }
        "-h" | "--help" | "help" => {
            println!("usage: zipp gpu [info|probe]\n\nProbe native WebGPU hardware adapter availability (wgpu: Vulkan / D3D12 / Metal).\nSet ZIPP_GPU=0 or pass --no-gpu to `zipp py` to disable GPU acceleration.");
            0
        }
        other => {
            eprintln!("zipp gpu: unknown subcommand `{other}` (expected `info` or `probe`)");
            1
        }
    }
}

static DESCRIPTOR: ZippPluginV1 = ZippPluginV1 {
    abi_version: ZIPP_PLUGIN_ABI_VERSION,
    struct_size: ZippPluginV1::STRUCT_SIZE,
    kind: ZippPluginKind::Accelerator,
    id: ZippSlice::from_static_str("gpu"),
    display_name: ZippSlice::from_static_str("Native WebGPU Accelerator"),
    version: ZippSlice::from_static_str(env!("CARGO_PKG_VERSION")),
    description: ZippSlice::from_static_str(
        "Dynamic wgpu WebGPU accelerator (Vulkan/D3D12/Metal) for Python torch.compile & zipp_gpu",
    ),
    names_csv: ZippSlice::from_static_str("gpu,webgpu,zipp-gpu"),
    extensions_csv: ZippSlice::EMPTY,
    shebang_match: None,
    compile_to_zbc: None,
    compile_to_js: None,
    attach_vm: Some(gpu_attach_vm),
    run_source: None,
    run_cli: Some(gpu_run_cli),
};

#[no_mangle]
pub extern "C" fn zipp_plugin_entry(abi_version: u32) -> *const ZippPluginV1 {
    if abi_version != ZIPP_PLUGIN_ABI_VERSION {
        return std::ptr::null();
    }
    &DESCRIPTOR
}
