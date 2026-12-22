-- §2.1 Tables, §3.4.7 The length operator, §3.4.9 Constructors, §6.1 next
local a, b, f = {}, {}, function() end
local t = {[a] = 1, [b] = 2, [f] = 3, [true] = 4, [false] = 5, [1.5] = 6, [2^53] = 7, [-1] = 8, [0] = 9}
print(t[a], t[b], t[f], t[true], t[false], t[1.5], t[2^53], t[-1], t[0], t[{}])  --> 1	2	3	4	5	6	7	8	9	nil
t[1.0] = "one" t[2^53] = "big" t["1"] = "string"
print(t[1], t[2^53 | 0], t["1"], t[-1.0], t[-0.0])  --> one	big	string	8	9
print(pcall(function() t[nil] = 1 end))    --> false	tables.lua:7: table index is nil
print(pcall(function() t[0/0] = 1 end))    --> false	tables.lua:8: table index is NaN
print(t[nil], t[0/0], rawget(t, nil))      --> nil	nil	nil
print(pcall(function() return {[nil] = 1} end))  --> false	tables.lua:10: table index is nil
-- no field is there that was not put there
local names = {"constructor", "toString", "valueOf", "hasOwnProperty", "__proto__", "length", "name", "push", "isPrototypeOf"}
local e, n = {}, 0
for _, k in ipairs(names) do if e[k] ~= nil then n = n + 1 end end
print(n, e.constructor, e.toString, e.__proto__, e.length)  --> 0	nil	nil	nil	nil
for i, k in ipairs(names) do e[k] = i end
print(e.constructor, e.toString, e.__proto__, e.length, e["name"], e[names[3]])  --> 1	2	5	6	7	3
e.constructor = "c" e.__proto__ = "p" e.toString = nil
local seen = {}
for k, v in pairs(e) do seen[#seen + 1] = k .. "=" .. tostring(v) end
table.sort(seen) print(table.concat(seen, " "))
--> __proto__=p constructor=c hasOwnProperty=4 isPrototypeOf=9 length=6 name=7 push=8 valueOf=3
print(("x").length, ("x").constructor, pcall(function() return (5).x end))
--> nil	nil	false	tables.lua:23: attempt to index a number value
-- length
print(#{}, #{1}, #{1, 2, nil}, #{1, nil, 3}, #{n = 1}, #{nil}, #{nil, nil, 3})  --> 0	1	2	3	0	0	3
local q = {} for i = 1, 10 do q[i] = i end
q[#q] = nil print(#q, q[10]) q[#q + 1] = "x" print(#q, q[10])  --> 9	nil
--> 10	x
for i = 10, 1, -1 do q[i] = nil end print(#q, next(q))  --> 0	nil
local r = {} for i = 100, 1, -1 do r[i] = i end print(#r, r[50])  --> 100	50
local s = {} for i = 2, 50 do s[i] = i end s[1] = 1 print(#s, s[49])  --> 50	49
local u = {} u[1] = 1 u[2] = 2 u[4] = 4 print(#u) u[3] = 3 print(#u)  --> 4
--> 4
local w = {1, 2, 3} w[5] = 5 w[4] = 4 print(#w, w[5])  --> 5	5
-- constructors
local function three() return 1, 2, 3 end
print(#{three()}, #{three(), three()}, #{(three())}, #{three(), nil}, #{three(), x = 1}, select("#", table.unpack({three(), three()})))
--> 3	4	1	1	1	4
local c = {[1] = "a", "b", [2] = "c", x = 1, ["y z"] = 2, [3 + 1] = 4; "d"}
print(c[1], c[2], c.x, c["y z"], c[4])  --> b	d	1	2	4
print(#{(function(...) return ... end)(1, nil, 3)})  --> 3
-- traversal
local keys = {}
for k, v in pairs({10, 20, x = 1, [100] = 2, [2.5] = 3}) do keys[#keys + 1] = tostring(k) .. ":" .. tostring(v) end
table.sort(keys) print(table.concat(keys, " "))  --> 100:2 1:10 2.5:3 2:20 x:1
local d = {} for i = 1, 20 do d["k" .. i] = i d[i] = i end
local sum, count = 0, 0
for k, v in pairs(d) do sum = sum + v count = count + 1 d[k] = nil end
print(sum, count, next(d))  --> 420	40	nil
local k, v = next({5}) print(k, v, next({5}, 1), next({}, nil))  --> 1	5	nil	nil
print(pcall(next, {}, "nokey"))  --> false	invalid key to 'next'
local h, order = {a = 1, b = 2, c = 3}, 0
local key = next(h) while key do local nk = next(h, key) h[key] = nil order = order + 1 key = nk end
print(order, next(h))  --> 3	nil
while true do local k = next(d) if not k then break end d[k] = nil end
h.z = 1 h.y = 2 local first = next(h) h.x = 3 count = 0
repeat count = count + 1 first = next(h, first) until not first print(count)  --> 3
-- raw access
local m = setmetatable({}, {__index = function() return "i" end, __newindex = function() end, __len = function() return 42 end, __eq = function() return true end})
m.x = 1 rawset(m, "y", 2) print(m.x, rawget(m, "x"), rawget(m, "y"), #m, rawlen(m), rawequal(m, {}), m == {})
--> i	nil	2	42	0	false	true
print(rawequal(1, 1.0), rawlen("abc"), rawequal("a", "a"))  --> true	3	true
-- large integer keys
local big = {} big[math.maxinteger] = "max" big[math.mininteger] = "min" big[2^62] = "f"
print(big[math.maxinteger], big[math.mininteger], big[1 << 62], big[-2^63])  --> max	min	f	min
-- nil keeps a field away for good
local z = {p = 1} z.p = nil z["q"] = nil print(next(z), z.p, rawget(z, "p"))  --> nil	nil	nil
local o = {1, 2, 3} o[2] = nil local c2 = 0 for _ in pairs(o) do c2 = c2 + 1 end print(c2, #o)  --> 2	3
print(#"abc", -#"abc", #{1, 2} + 1, #t == #t)  --> 3	-3	3	true
print(pcall(function() local x return #x end))  --> false	tables.lua:71: attempt to get length of a nil value (local 'x')
print(pcall(function() return #5 end))  --> false	tables.lua:72: attempt to get length of a number value
-- §6.1 next: a float key among the indices of the array part
do
  local t, n = {10, 20, 30, 40}, 0 t[2.5] = "x" t[3.0] = 31 t[-1] = "y"
  local k, v = next(t) while k ~= nil do n = n + 1 k, v = next(t, k) end
  print(n, t[3], next(t, 4), pcall(next, t, 1.5))  --> 6	31	2.5	false	invalid key to 'next'
end
-- Holes do not make the array part grow (§3.4.7): these stay few elements.
local powers = {} for i = 0, 62 do powers[1 << i] = i end
local n = 0 for k, v in pairs(powers) do n = n + 1 assert(k == 1 << v) end print(n, powers[1 << 40], powers[#powers] ~= nil, powers[#powers + 1])   --> 63	40	true	nil
