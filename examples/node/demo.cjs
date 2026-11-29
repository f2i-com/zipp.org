// Modular Node.js runtime plugin demo for ZIPP
const path = require("node:path");
const fs = require("node:fs");
const crypto = require("node:crypto");
const { EventEmitter } = require("node:events");

console.log("platform:", process.platform, "arch:", process.arch);

const buf = Buffer.from("Hello from ZIPP Node plugin!", "utf8");
console.log("buffer:", buf.toString("utf8"), "b64:", buf.toString("base64"));

const u = new URL("https://zipp.dev/plugins?lang=node&fast=true");
console.log("url:", u.hostname, u.pathname, u.searchParams.get("lang"));

const cloned = structuredClone({ nested: [1, 2, 3], map: new Map([["a", 42]]) });
console.log("cloned:", cloned.nested.join(","), cloned.map.get("a"));

const ee = new EventEmitter();
let heard = "";
ee.on("ping", (x) => { heard = x; });
ee.emit("ping", "pong!");
console.log("event:", heard);

const joined = path.posix.join("/zipp", "plugins", "node.dll");
console.log("path:", joined);

const hash = crypto.createHash("sha256").update("zipp").digest("hex");
console.log("sha256:", hash);

// Hot JIT-accelerated loop running inside the core ZIPP VM
let sum = 0;
for (let i = 1; i <= 500000; i++) sum += (i * 3) ^ (i >> 2);
console.log("jit-sum:", sum);
