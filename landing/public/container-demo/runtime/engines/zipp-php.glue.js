export class Engine{__destroy_into_raw(){const ptr=this.__wbg_ptr;this.__wbg_ptr=0;EngineFinalization.unregister(this);return ptr;}
free(){const ptr=this.__destroy_into_raw();wasm.__wbg_engine_free(ptr,0);}
addAppBridge(namespace,bridge){const ptr0=passStringToWasm0(namespace,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_addAppBridge(this.__wbg_ptr,ptr0,len0,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
callFunction(name,args){const ptr0=passStringToWasm0(name,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_callFunction(this.__wbg_ptr,ptr0,len0,args);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
cancelHostCallback(call_id){const ret=wasm.engine_cancelHostCallback(this.__wbg_ptr,call_id);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return ret[0]!==0;}
dispatchEvent(event_type,event){const ptr0=passStringToWasm0(event_type,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_dispatchEvent(this.__wbg_ptr,ptr0,len0,event);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return ret[0]>>>0;}
dispose(){wasm.engine_dispose(this.__wbg_ptr);}
get disposed(){const ret=wasm.engine_disposed(this.__wbg_ptr);return ret!==0;}
drainPendingHostCalls(){const ret=wasm.engine_drainPendingHostCalls(this.__wbg_ptr);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
drainPendingHostCallsStatus(){const ret=wasm.engine_drainPendingHostCallsStatus(this.__wbg_ptr);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
evalInContext(expr){const ptr0=passStringToWasm0(expr,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_evalInContext(this.__wbg_ptr,ptr0,len0);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
evalInContextRich(expr){const ptr0=passStringToWasm0(expr,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_evalInContextRich(this.__wbg_ptr,ptr0,len0);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
getEventListenerTypes(){const ret=wasm.engine_getEventListenerTypes(this.__wbg_ptr);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
getGlobalByIndex(index){const ret=wasm.engine_getGlobalByIndex(this.__wbg_ptr,index);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
getGlobalsBatch(indices){const ret=wasm.engine_getGlobalsBatch(this.__wbg_ptr,indices);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
getGlobalsFingerprint(indices){const ret=wasm.engine_getGlobalsFingerprint(this.__wbg_ptr,indices);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
initPhpProject(files,entry,options){const ptr0=passStringToWasm0(entry,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_initPhpProject(this.__wbg_ptr,files,ptr0,len0,options);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
initScript(source){const ptr0=passStringToWasm0(source,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_initScript(this.__wbg_ptr,ptr0,len0);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
initSource(source,language){const ptr0=passStringToWasm0(source,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ptr1=passStringToWasm0(language,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len1=WASM_VECTOR_LEN;const ret=wasm.engine_initSource(this.__wbg_ptr,ptr0,len0,ptr1,len1);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
lastErrorKind(){let deferred1_0;let deferred1_1;try{const ret=wasm.engine_lastErrorKind(this.__wbg_ptr);deferred1_0=ret[0];deferred1_1=ret[1];return getStringFromWasm0(ret[0],ret[1]);}finally{wasm.__wbindgen_free(deferred1_0,deferred1_1,1);}}
constructor(){const ret=wasm.engine_new();this.__wbg_ptr=ret;EngineFinalization.register(this,this.__wbg_ptr,this);return this;}
phpDispatchRequest(req_json){const ptr0=passStringToWasm0(req_json,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.engine_phpDispatchRequest(this.__wbg_ptr,ptr0,len0);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
phpTakeResponse(){let deferred2_0;let deferred2_1;try{const ret=wasm.engine_phpTakeResponse(this.__wbg_ptr);var ptr1=ret[0];var len1=ret[1];if(ret[3]){ptr1=0;len1=0;throw takeFromExternrefTable0(ret[2]);}
deferred2_0=ptr1;deferred2_1=len1;return getStringFromWasm0(ptr1,len1);}finally{wasm.__wbindgen_free(deferred2_0,deferred2_1,1);}}
get preambleLines(){const ret=wasm.engine_preambleLines(this.__wbg_ptr);return ret>>>0;}
pump(){const ret=wasm.engine_pump(this.__wbg_ptr);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
renewInstructionBudget(){const ret=wasm.engine_renewInstructionBudget(this.__wbg_ptr);return ret!==0;}
resolveHostCallback(call_id,result){const ret=wasm.engine_resolveHostCallback(this.__wbg_ptr,call_id,result);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return ret[0]!==0;}
resourceUsage(){const ret=wasm.engine_resourceUsage(this.__wbg_ptr);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
setAccelBridge(bridge){const ret=wasm.engine_setAccelBridge(this.__wbg_ptr,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setAppBridge(bridge){const ret=wasm.engine_setAppBridge(this.__wbg_ptr,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setClipboardBridge(bridge){const ret=wasm.engine_setClipboardBridge(this.__wbg_ptr,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setDbBridge(bridge){const ret=wasm.engine_setDbBridge(this.__wbg_ptr,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setFingerprintSeed(lo,hi){wasm.engine_setFingerprintSeed(this.__wbg_ptr,lo,hi);}
setGlobalByIndex(index,value){const ret=wasm.engine_setGlobalByIndex(this.__wbg_ptr,index,value);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setGlobalsBatch(indices,values){const ret=wasm.engine_setGlobalsBatch(this.__wbg_ptr,indices,values);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setInstructionBudget(steps){const ret=wasm.engine_setInstructionBudget(this.__wbg_ptr,steps);return ret!==0;}
setLocalStorageBridge(bridge){const ret=wasm.engine_setLocalStorageBridge(this.__wbg_ptr,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setScriptOrigin(name,line_offset,column_offset){var ptr0=isLikeNone(name)?0:passStringToWasm0(name,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);var len0=WASM_VECTOR_LEN;const ret=wasm.engine_setScriptOrigin(this.__wbg_ptr,ptr0,len0,!isLikeNone(line_offset),isLikeNone(line_offset)?0:line_offset,!isLikeNone(column_offset),isLikeNone(column_offset)?0:column_offset);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setSyncHostCapabilities(operations){const ret=wasm.engine_setSyncHostCapabilities(this.__wbg_ptr,operations);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
takeConsole(){const ret=wasm.engine_takeConsole(this.__wbg_ptr);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
takeFailedConsole(){const ret=wasm.engine_takeFailedConsole(this.__wbg_ptr);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
takeOutput(){const ret=wasm.engine_takeOutput(this.__wbg_ptr);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
takePhpOutput(){let deferred2_0;let deferred2_1;try{const ret=wasm.engine_takePhpOutput(this.__wbg_ptr);var ptr1=ret[0];var len1=ret[1];if(ret[3]){ptr1=0;len1=0;throw takeFromExternrefTable0(ret[2]);}
deferred2_0=ptr1;deferred2_1=len1;return getStringFromWasm0(ptr1,len1);}finally{wasm.__wbindgen_free(deferred2_0,deferred2_1,1);}}
takePhpOutputBase64(){let deferred2_0;let deferred2_1;try{const ret=wasm.engine_takePhpOutputBase64(this.__wbg_ptr);var ptr1=ret[0];var len1=ret[1];if(ret[3]){ptr1=0;len1=0;throw takeFromExternrefTable0(ret[2]);}
deferred2_0=ptr1;deferred2_1=len1;return getStringFromWasm0(ptr1,len1);}finally{wasm.__wbindgen_free(deferred2_0,deferred2_1,1);}}}
if(Symbol.dispose)Engine.prototype[Symbol.dispose]=Engine.prototype.free;export class PhpApp{__destroy_into_raw(){const ptr=this.__wbg_ptr;this.__wbg_ptr=0;PhpAppFinalization.unregister(this);return ptr;}
free(){const ptr=this.__destroy_into_raw();wasm.__wbg_phpapp_free(ptr,0);}
addAppBridge(namespace,bridge){const ptr0=passStringToWasm0(namespace,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.phpapp_addAppBridge(this.__wbg_ptr,ptr0,len0,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
dispose(){wasm.phpapp_dispose(this.__wbg_ptr);}
get disposed(){const ret=wasm.phpapp_disposed(this.__wbg_ptr);return ret!==0;}
exportOverlayJson(){let deferred2_0;let deferred2_1;try{const ret=wasm.phpapp_exportOverlayJson(this.__wbg_ptr);var ptr1=ret[0];var len1=ret[1];if(ret[3]){ptr1=0;len1=0;throw takeFromExternrefTable0(ret[2]);}
deferred2_0=ptr1;deferred2_1=len1;return getStringFromWasm0(ptr1,len1);}finally{wasm.__wbindgen_free(deferred2_0,deferred2_1,1);}}
handleRequest(script_path,req_json){const ptr0=passStringToWasm0(script_path,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ptr1=passStringToWasm0(req_json,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len1=WASM_VECTOR_LEN;const ret=wasm.phpapp_handleRequest(this.__wbg_ptr,ptr0,len0,ptr1,len1);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
importOverlayJson(json){const ptr0=passStringToWasm0(json,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.phpapp_importOverlayJson(this.__wbg_ptr,ptr0,len0);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
mountFile(path,content){const ptr0=passStringToWasm0(path,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ptr1=passStringToWasm0(content,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len1=WASM_VECTOR_LEN;const ret=wasm.phpapp_mountFile(this.__wbg_ptr,ptr0,len0,ptr1,len1);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
mountFileBase64(path,base64){const ptr0=passStringToWasm0(path,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ptr1=passStringToWasm0(base64,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len1=WASM_VECTOR_LEN;const ret=wasm.phpapp_mountFileBase64(this.__wbg_ptr,ptr0,len0,ptr1,len1);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
mountFiles(files){const ret=wasm.phpapp_mountFiles(this.__wbg_ptr,files);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
constructor(){const ret=wasm.phpapp_new();this.__wbg_ptr=ret;PhpAppFinalization.register(this,this.__wbg_ptr,this);return this;}
setAppBridge(bridge){const ret=wasm.phpapp_setAppBridge(this.__wbg_ptr,bridge);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setBaseDir(dir){const ptr0=passStringToWasm0(dir,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ret=wasm.phpapp_setBaseDir(this.__wbg_ptr,ptr0,len0);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setEnv(env_obj){const ret=wasm.phpapp_setEnv(this.__wbg_ptr,env_obj);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
setInstructionBudget(steps){const ret=wasm.phpapp_setInstructionBudget(this.__wbg_ptr,steps);return ret!==0;}
setSyncHostCapabilities(operations){const ret=wasm.phpapp_setSyncHostCapabilities(this.__wbg_ptr,operations);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}}
if(Symbol.dispose)PhpApp.prototype[Symbol.dispose]=PhpApp.prototype.free;export function accelGuestCall(name,args){const ptr0=passStringToWasm0(name,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len0=WASM_VECTOR_LEN;const ptr1=passArrayF64ToWasm0(args,wasm.__wbindgen_malloc);const len1=WASM_VECTOR_LEN;const ret=wasm.accelGuestCall(ptr0,len0,ptr1,len1);if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return ret[0];}
export function hostChargeSteps(steps){const ret=wasm.hostChargeSteps(steps);if(ret[1]){throw takeFromExternrefTable0(ret[0]);}}
export function hostStepsRemaining(){const ret=wasm.hostStepsRemaining();if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return ret[0];}
export function zippInstanceUsage(){const ret=wasm.zippInstanceUsage();if(ret[2]){throw takeFromExternrefTable0(ret[1]);}
return takeFromExternrefTable0(ret[0]);}
export function zippProfile(){let deferred1_0;let deferred1_1;try{const ret=wasm.zippProfile();deferred1_0=ret[0];deferred1_1=ret[1];return getStringFromWasm0(ret[0],ret[1]);}finally{wasm.__wbindgen_free(deferred1_0,deferred1_1,1);}}
export function zipp_install_panic_hook(){wasm.zipp_install_panic_hook();}
export function zipp_start(){wasm.zipp_start();}
function __wbg_get_imports(){const import0={__proto__:null,__wbg___wbindgen_boolean_get_fa956cfa2d1bd751:function(arg0){const v=arg0;const ret=typeof(v)==='boolean'?v:undefined;return isLikeNone(ret)?0xFFFFFF:ret?1:0;},__wbg___wbindgen_is_function_1ff95bcc5517c252:function(arg0){const ret=typeof(arg0)==='function';return ret;},__wbg___wbindgen_is_null_ea9085d691f535d3:function(arg0){const ret=arg0===null;return ret;},__wbg___wbindgen_is_object_a27215656b807791:function(arg0){const val=arg0;const ret=typeof(val)==='object'&&val!==null;return ret;},__wbg___wbindgen_is_string_ea5e6cc2e4141dfe:function(arg0){const ret=typeof(arg0)==='string';return ret;},__wbg___wbindgen_is_undefined_c05833b95a3cf397:function(arg0){const ret=arg0===undefined;return ret;},__wbg___wbindgen_number_get_394265ed1e1b84ee:function(arg0,arg1){const obj=arg1;const ret=typeof(obj)==='number'?obj:undefined;getDataViewMemory0().setFloat64(arg0+8*1,isLikeNone(ret)?0:ret,true);getDataViewMemory0().setInt32(arg0+4*0,!isLikeNone(ret),true);},__wbg___wbindgen_string_get_b0ca35b86a603356:function(arg0,arg1){const obj=arg1;const ret=typeof(obj)==='string'?obj:undefined;var ptr1=isLikeNone(ret)?0:passStringToWasm0(ret,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);var len1=WASM_VECTOR_LEN;getDataViewMemory0().setInt32(arg0+4*1,len1,true);getDataViewMemory0().setInt32(arg0+4*0,ptr1,true);},__wbg___wbindgen_throw_344f42d3211c4765:function(arg0,arg1){throw new Error(getStringFromWasm0(arg0,arg1));},__wbg_add_c12b304936d1b8e3:function(arg0,arg1){const ret=arg0.add(arg1);return ret;},__wbg_call_44b7209e1e252e6a:function(){return handleError(function(arg0,arg1,arg2,arg3,arg4){const ret=arg0.call(arg1,arg2,arg3,arg4);return ret;},arguments);},__wbg_call_8a2dd23819f8a60a:function(){return handleError(function(arg0,arg1){const ret=arg0.call(arg1);return ret;},arguments);},__wbg_call_a6e5c5dce5018821:function(){return handleError(function(arg0,arg1,arg2){const ret=arg0.call(arg1,arg2);return ret;},arguments);},__wbg_call_e3b662382210db98:function(){return handleError(function(arg0,arg1,arg2,arg3){const ret=arg0.call(arg1,arg2,arg3);return ret;},arguments);},__wbg_charCodeAt_2a30bc7c17474cc6:function(arg0,arg1){const ret=arg0.charCodeAt(arg1>>>0);return ret;},__wbg_concat_2aa06260073610e2:function(arg0,arg1){const ret=arg0.concat(arg1);return ret;},__wbg_defineProperty_d680f9c4ff344910:function(){return handleError(function(arg0,arg1,arg2){const ret=Reflect.defineProperty(arg0,arg1,arg2);return ret;},arguments);},__wbg_delete_e226d79ca00f8589:function(arg0,arg1){const ret=arg0.delete(arg1);return ret;},__wbg_error_a6fa202b58aa1cd3:function(arg0,arg1){let deferred0_0;let deferred0_1;try{deferred0_0=arg0;deferred0_1=arg1;console.error(getStringFromWasm0(arg0,arg1));}finally{wasm.__wbindgen_free(deferred0_0,deferred0_1,1);}},__wbg_fromCharCode_ad1e3c557999d1e6:function(arg0,arg1){const ret=String.fromCharCode(...getArrayU16FromWasm0(arg0,arg1));return ret;},__wbg_getRandomValues_3f44b700395062e5:function(){return handleError(function(arg0,arg1){globalThis.crypto.getRandomValues(getArrayU8FromWasm0(arg0,arg1));},arguments);},__wbg_get_78f252d074a84d0b:function(){return handleError(function(arg0,arg1){const ret=Reflect.get(arg0,arg1);return ret;},arguments);},__wbg_get_7df959e12c8cb1e0:function(){return handleError(function(arg0,arg1){const ret=Reflect.get(arg0,arg1>>>0);return ret;},arguments);},__wbg_has_a15cf4f0cfaaac24:function(arg0,arg1){const ret=arg0.has(arg1);return ret;},__wbg_instanceof_Float32Array_0734a24e43081e98:function(arg0){let result;try{result=arg0 instanceof Float32Array;}catch(_){result=false;}
const ret=result;return ret;},__wbg_isArray_77c12d202bf67ca9:function(){return handleError(function(arg0){const ret=Array.isArray(arg0);return ret;},arguments);},__wbg_isView_efae9308a44fc593:function(arg0){const ret=ArrayBuffer.isView(arg0);return ret;},__wbg_keys_e4a5949e51a322de:function(){return handleError(function(arg0){const ret=Object.keys(arg0);return ret;},arguments);},__wbg_length_02c64e687322fa34:function(arg0){const ret=arg0.length;return ret;},__wbg_length_98f10d1e2f4ea968:function(arg0){const ret=arg0.length;return ret;},__wbg_new_227d7c05414eb861:function(){const ret=new Error();return ret;},__wbg_new_32b398fb48b6d94a:function(){const ret=new Array();return ret;},__wbg_new_da52cf8fe3429cb2:function(){const ret=new Object();return ret;},__wbg_new_eed4dcf426b17155:function(){return handleError(function(arg0){const ret=new Float32Array(arg0);return ret;},arguments);},__wbg_new_from_slice_ddf8b82c4d6af38e:function(arg0,arg1){const ret=new Float32Array(getArrayF32FromWasm0(arg0,arg1));return ret;},__wbg_new_typed_a518d1b29b7e8a7b:function(){const ret=new WeakSet();return ret;},__wbg_new_with_length_f8cbc3a5b9ff9368:function(arg0){const ret=new Array(arg0>>>0);return ret;},__wbg_now_86c0d4ba3fa605b8:function(){const ret=Date.now();return ret;},__wbg_parse_1c0d8a8656d7e016:function(){return handleError(function(arg0,arg1){const ret=JSON.parse(getStringFromWasm0(arg0,arg1));return ret;},arguments);},__wbg_prototypesetcall_ba9c9a7197c11933:function(arg0,arg1,arg2){Float32Array.prototype.set.call(getArrayF32FromWasm0(arg0,arg1),arg2);},__wbg_push_d2ae3af0c1217ae6:function(arg0,arg1){const ret=arg0.push(arg1);return ret;},__wbg_set_8535240470bf2500:function(){return handleError(function(arg0,arg1,arg2){const ret=Reflect.set(arg0,arg1,arg2);return ret;},arguments);},__wbg_set_8a16b38e4805b298:function(arg0,arg1,arg2){arg0[arg1>>>0]=arg2;},__wbg_stack_3b0d974bbf31e44f:function(arg0,arg1){const ret=arg1.stack;const ptr1=passStringToWasm0(ret,wasm.__wbindgen_malloc,wasm.__wbindgen_realloc);const len1=WASM_VECTOR_LEN;getDataViewMemory0().setInt32(arg0+4*1,len1,true);getDataViewMemory0().setInt32(arg0+4*0,ptr1,true);},__wbg_static_accessor_GLOBAL_4ef717fb391d88b7:function(){const ret=typeof global==='undefined'?null:global;return isLikeNone(ret)?0:addToExternrefTable0(ret);},__wbg_static_accessor_GLOBAL_THIS_8d1badc68b5a74f4:function(){const ret=typeof globalThis==='undefined'?null:globalThis;return isLikeNone(ret)?0:addToExternrefTable0(ret);},__wbg_static_accessor_SELF_146583524fe1469b:function(){const ret=typeof self==='undefined'?null:self;return isLikeNone(ret)?0:addToExternrefTable0(ret);},__wbg_static_accessor_WINDOW_f2829a2234d7819e:function(){const ret=typeof window==='undefined'?null:window;return isLikeNone(ret)?0:addToExternrefTable0(ret);},__wbg_stringify_b54333f60f1e4dad:function(){return handleError(function(arg0){const ret=JSON.stringify(arg0);return ret;},arguments);},__wbindgen_cast_0000000000000001:function(arg0){const ret=arg0;return ret;},__wbindgen_cast_0000000000000002:function(arg0,arg1){const ret=getStringFromWasm0(arg0,arg1);return ret;},__wbindgen_init_externref_table:function(){const table=wasm.__wbindgen_externrefs;const offset=table.grow(4);table.set(0,undefined);table.set(offset+0,undefined);table.set(offset+1,null);table.set(offset+2,true);table.set(offset+3,false);},};return{__proto__:null,"./zipp_wasm_bg.js":import0,};}
const EngineFinalization=(typeof FinalizationRegistry==='undefined')
?{register:()=>{},unregister:()=>{}}
:new FinalizationRegistry(ptr=>wasm.__wbg_engine_free(ptr,1));const PhpAppFinalization=(typeof FinalizationRegistry==='undefined')
?{register:()=>{},unregister:()=>{}}
:new FinalizationRegistry(ptr=>wasm.__wbg_phpapp_free(ptr,1));function addToExternrefTable0(obj){const idx=wasm.__externref_table_alloc();wasm.__wbindgen_externrefs.set(idx,obj);return idx;}
function getArrayF32FromWasm0(ptr,len){ptr=ptr>>>0;return getFloat32ArrayMemory0().subarray(ptr/4,ptr/4+len);}
function getArrayU16FromWasm0(ptr,len){ptr=ptr>>>0;return getUint16ArrayMemory0().subarray(ptr/2,ptr/2+len);}
function getArrayU8FromWasm0(ptr,len){ptr=ptr>>>0;return getUint8ArrayMemory0().subarray(ptr/1,ptr/1+len);}
let cachedDataViewMemory0=null;function getDataViewMemory0(){if(cachedDataViewMemory0===null||cachedDataViewMemory0.buffer.detached===true||(cachedDataViewMemory0.buffer.detached===undefined&&cachedDataViewMemory0.buffer!==wasm.memory.buffer)){cachedDataViewMemory0=new DataView(wasm.memory.buffer);}
return cachedDataViewMemory0;}
let cachedFloat32ArrayMemory0=null;function getFloat32ArrayMemory0(){if(cachedFloat32ArrayMemory0===null||cachedFloat32ArrayMemory0.byteLength===0){cachedFloat32ArrayMemory0=new Float32Array(wasm.memory.buffer);}
return cachedFloat32ArrayMemory0;}
let cachedFloat64ArrayMemory0=null;function getFloat64ArrayMemory0(){if(cachedFloat64ArrayMemory0===null||cachedFloat64ArrayMemory0.byteLength===0){cachedFloat64ArrayMemory0=new Float64Array(wasm.memory.buffer);}
return cachedFloat64ArrayMemory0;}
function getStringFromWasm0(ptr,len){return decodeText(ptr>>>0,len);}
let cachedUint16ArrayMemory0=null;function getUint16ArrayMemory0(){if(cachedUint16ArrayMemory0===null||cachedUint16ArrayMemory0.byteLength===0){cachedUint16ArrayMemory0=new Uint16Array(wasm.memory.buffer);}
return cachedUint16ArrayMemory0;}
let cachedUint8ArrayMemory0=null;function getUint8ArrayMemory0(){if(cachedUint8ArrayMemory0===null||cachedUint8ArrayMemory0.byteLength===0){cachedUint8ArrayMemory0=new Uint8Array(wasm.memory.buffer);}
return cachedUint8ArrayMemory0;}
function handleError(f,args){try{return f.apply(this,args);}catch(e){const idx=addToExternrefTable0(e);wasm.__wbindgen_exn_store(idx);}}
function isLikeNone(x){return x===undefined||x===null;}
function passArrayF64ToWasm0(arg,malloc){const ptr=malloc(arg.length*8,8)>>>0;getFloat64ArrayMemory0().set(arg,ptr/8);WASM_VECTOR_LEN=arg.length;return ptr;}
function passStringToWasm0(arg,malloc,realloc){if(realloc===undefined){const buf=cachedTextEncoder.encode(arg);const ptr=malloc(buf.length,1)>>>0;getUint8ArrayMemory0().subarray(ptr,ptr+buf.length).set(buf);WASM_VECTOR_LEN=buf.length;return ptr;}
let len=arg.length;let ptr=malloc(len,1)>>>0;const mem=getUint8ArrayMemory0();let offset=0;for(;offset<len;offset++){const code=arg.charCodeAt(offset);if(code>0x7F)break;mem[ptr+offset]=code;}
if(offset!==len){if(offset!==0){arg=arg.slice(offset);}
ptr=realloc(ptr,len,len=offset+arg.length*3,1)>>>0;const view=getUint8ArrayMemory0().subarray(ptr+offset,ptr+len);const ret=cachedTextEncoder.encodeInto(arg,view);offset+=ret.written;ptr=realloc(ptr,len,offset,1)>>>0;}
WASM_VECTOR_LEN=offset;return ptr;}
function takeFromExternrefTable0(idx){const value=wasm.__wbindgen_externrefs.get(idx);wasm.__externref_table_dealloc(idx);return value;}
let cachedTextDecoder=new TextDecoder('utf-8',{ignoreBOM:true,fatal:true});cachedTextDecoder.decode();const MAX_SAFARI_DECODE_BYTES=2146435072;let numBytesDecoded=0;function decodeText(ptr,len){numBytesDecoded+=len;if(numBytesDecoded>=MAX_SAFARI_DECODE_BYTES){cachedTextDecoder=new TextDecoder('utf-8',{ignoreBOM:true,fatal:true});cachedTextDecoder.decode();numBytesDecoded=len;}
return cachedTextDecoder.decode(getUint8ArrayMemory0().subarray(ptr,ptr+len));}
const cachedTextEncoder=new TextEncoder();if(!('encodeInto'in cachedTextEncoder)){cachedTextEncoder.encodeInto=function(arg,view){const buf=cachedTextEncoder.encode(arg);view.set(buf);return{read:arg.length,written:buf.length};};}
let WASM_VECTOR_LEN=0;let wasmModule,wasmInstance,wasm;function __wbg_finalize_init(instance,module){wasmInstance=instance;wasm=instance.exports;wasmModule=module;cachedDataViewMemory0=null;cachedFloat32ArrayMemory0=null;cachedFloat64ArrayMemory0=null;cachedUint16ArrayMemory0=null;cachedUint8ArrayMemory0=null;wasm.__wbindgen_start();return wasm;}
async function __wbg_load(module,imports){if(typeof Response==='function'&&module instanceof Response){if(typeof WebAssembly.instantiateStreaming==='function'){try{return await WebAssembly.instantiateStreaming(module,imports);}catch(e){const validResponse=module.ok&&expectedResponseType(module.type);if(validResponse&&module.headers.get('Content-Type')!=='application/wasm'){console.warn("`WebAssembly.instantiateStreaming` failed because your server does not serve Wasm with `application/wasm` MIME type. Falling back to `WebAssembly.instantiate` which is slower. Original error:\n",e);}else{throw e;}}}
const bytes=await module.arrayBuffer();return await WebAssembly.instantiate(bytes,imports);}else{const instance=await WebAssembly.instantiate(module,imports);if(instance instanceof WebAssembly.Instance){return{instance,module};}else{return instance;}}
function expectedResponseType(type){switch(type){case'basic':case'cors':case'default':return true;}
return false;}}
function initSync(module){if(wasm!==undefined)return wasm;if(module!==undefined){if(Object.getPrototypeOf(module)===Object.prototype){({module}=module)}else{console.warn('using deprecated parameters for `initSync()`; pass a single object instead')}}
const imports=__wbg_get_imports();if(!(module instanceof WebAssembly.Module)){module=new WebAssembly.Module(module);}
const instance=new WebAssembly.Instance(module,imports);return __wbg_finalize_init(instance,module);}
async function __wbg_init(module_or_path){if(wasm!==undefined)return wasm;if(module_or_path!==undefined){if(Object.getPrototypeOf(module_or_path)===Object.prototype){({module_or_path}=module_or_path)}else{console.warn('using deprecated parameters for the initialization function; pass a single object instead')}}
if(module_or_path===undefined){module_or_path=new URL('zipp_wasm_bg.wasm',import.meta.url);}
const imports=__wbg_get_imports();if(typeof module_or_path==='string'||(typeof Request==='function'&&module_or_path instanceof Request)||(typeof URL==='function'&&module_or_path instanceof URL)){module_or_path=fetch(module_or_path);}
const{instance,module}=await __wbg_load(await module_or_path,imports);return __wbg_finalize_init(instance,module);}
export{initSync,__wbg_init as default};
