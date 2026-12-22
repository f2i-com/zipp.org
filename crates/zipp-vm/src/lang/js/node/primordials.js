// The built-ins that the parts of Node's layer use (Node's primordials):
// Array.prototype.fill is host.primordials.ArrayPrototypeFill. A list, and not
// an object literal: the engine makes the object of it at every start, in far
// less time than reading a literal takes (Vm::node_primordials). It reads what
// is between the two backquotes, which are to be the only ones here.
`
AggregateError Array ArrayBuffer BigInt BigInt64Array BigUint64Array Boolean
DataView Date Error EvalError FinalizationRegistry Float16Array Float32Array
Float64Array Function Int16Array Int32Array Int8Array Map Number Object
Promise Proxy RangeError ReferenceError RegExp Set SharedArrayBuffer String
Symbol SyntaxError TextDecoder TextEncoder TypeError URIError Uint16Array
Uint32Array Uint8Array Uint8ClampedArray WeakMap WeakRef WeakSet console
decodeURIComponent encodeURI encodeURIComponent parseFloat Array.from
Array.isArray ArrayBuffer.isView ArrayBuffer.prototype.transfer
DataView.prototype.getBigInt64 DataView.prototype.getBigUint64
DataView.prototype.getFloat32 DataView.prototype.getFloat64
DataView.prototype.setBigInt64 DataView.prototype.setBigUint64
DataView.prototype.setFloat32 DataView.prototype.setFloat64 Date.now
Date.prototype.getTime Function.prototype.apply Function.prototype.call
Function.prototype.toString JSON.parse JSON.stringify Map.prototype.delete
Map.prototype.forEach Map.prototype.get Map.prototype.has Map.prototype.set
Math.abs Math.ceil Math.floor Math.max Math.min Math.pow Math.random Math.sin
Math.trunc Number.isFinite Number.isInteger Number.isNaN Number.parseInt
Object.assign Object.create Object.defineProperties Object.defineProperty
Object.entries Object.freeze Object.getOwnPropertyDescriptor
Object.getOwnPropertyDescriptors Object.getOwnPropertySymbols
Object.getPrototypeOf Object.is Object.keys Object.prototype.hasOwnProperty
Object.prototype.isPrototypeOf Object.prototype.propertyIsEnumerable
Object.prototype.toString Object.setPrototypeOf Promise.prototype.then
Reflect.apply Reflect.construct Reflect.ownKeys Set.prototype.add
Set.prototype.forEach String.fromCharCode String.fromCodePoint String.raw
Symbol.for Uint8Array.prototype.fill Uint8Array.prototype.indexOf
Uint8Array.prototype.lastIndexOf Uint8Array.prototype.set
`
