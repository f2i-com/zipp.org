-- §2.4 Metatables and Metamethods
local V = {}
V.__index = V
local function vec(x, y) return setmetatable({x = x, y = y}, V) end
V.__add = function(a, b) return vec(a.x + b.x, a.y + b.y) end
V.__sub = function(a, b) return vec(a.x - b.x, a.y - b.y) end
V.__mul = function(a, b)
  if type(a) == "number" then return vec(a * b.x, a * b.y) elseif type(b) == "number" then return vec(a.x * b, a.y * b) end
  return a.x * b.x + a.y * b.y
end
V.__unm = function(a) return vec(-a.x, -a.y) end
V.__eq = function(a, b) return a.x == b.x and a.y == b.y end
V.__lt = function(a, b) return a.x < b.x end
V.__le = function(a, b) return a.x <= b.x end
V.__len = function(a) return 2 end
V.__tostring = function(a) return "(" .. a.x .. "," .. a.y .. ")" end
V.__concat = function(a, b) return tostring(a) .. "|" .. tostring(b) end
V.__call = function(self, k, ...) return k, self.x, ... end
function V:len2() return self * self end
local a, b = vec(1, 2), vec(3, 4)
print(tostring(a + b), tostring(b - a), a * b, tostring(a * 2), tostring(2 * a), tostring(-a), b:len2())  --> (4,6)	(2,2)	11	(2,4)	(2,4)	(-1,-2)	25
print(a == vec(1, 2), a ~= vec(1, 2), a == b, a < b, a > b, a <= b, a >= b, #a)  --> true	false	false	true	false	true	false	2
print(a .. b, a .. "s", "s" .. a, 1 .. a, a .. 1.5) print(a("k", 7, 8))  --> (1,2)|(3,4)	(1,2)|s	s|(1,2)	1|(1,2)	(1,2)|1.5
--> k	1	7	8
print(a, rawequal(a, vec(1, 2)), rawlen(a), a == 1, a ~= nil)  --> (1,2)	false	0	false	true
local all = {}
for _, n in ipairs { "div", "mod", "pow", "idiv", "band", "bor", "bxor", "shl", "shr", "bnot" } do all["__" .. n] = function(x, y) return n, "dropped" end end
local m = setmetatable({}, all)
print(m / 1, 1 % m, m ^ 2, m // 1, m & 1, 1 | m, m ~ m, m << 1, "a" >> m, ~m)  --> div	mod	pow	idiv	band	bor	bxor	shl	shr	bnot
print(pcall(function() return m + 1 end)) print(pcall(function() return m < 1 end)) print(pcall(function() return m < m end)) print(pcall(function() return m .. "x" end))
--> false	metatables.lua:30: attempt to perform arithmetic on a table value (upvalue 'm')
--> false	metatables.lua:30: attempt to compare table with number
--> false	metatables.lua:30: attempt to compare two table values
--> false	metatables.lua:30: attempt to concatenate a table value (upvalue 'm')
-- __index and __newindex
local log = {}
local base = {greet = function(self) return "hi " .. self.name end, shared = 1}
local mid = setmetatable({mid = 2}, {__index = base})
local top = setmetatable({name = "top"}, {__index = mid})
print(top:greet(), top.shared, top.mid, top.none, rawget(top, "mid"))  --> hi top	1	2	nil	nil
base.shared = 9 mid.shared = nil print(top.shared) mid.shared = 3 print(top.shared) top.shared = 4 print(top.shared, mid.shared)  --> 9
--> 3
--> 4	3
local p = setmetatable({}, {__index = function(t, k) log[#log + 1] = tostring(k) return k end, __newindex = function(t, k, v) rawset(t, k, v .. "!") end})
print(p[1], p.x, p[1.5], p[true]) p.x = "set" p[1] = "one" print(p.x, p[1], p[2], table.concat(log, ","))  --> 1	x	1.5	true
--> set!	one!	2	1,x,1.5,true,2
p.x = "again" print(p.x) p.x = nil print(p.x)  --> again
--> x
local store = {} local q = setmetatable({}, {__newindex = store, __index = store}) q.a = 1 q[1] = 2 print(rawget(q, "a"), store.a, q.a, #q, #store)  --> nil	1	1	0	1
local ro = setmetatable({}, {__newindex = function() error("read only", 2) end}) print(pcall(function() ro.x = 1 end))  --> false	metatables.lua:50: read only
-- a metatable can be changed after it is set
local mt = {} local o = setmetatable({}, mt) print(o.x, pcall(function() return o + 1 end))  --> nil	false	metatables.lua:52: attempt to perform arithmetic on a table value (upvalue 'o')
mt.__index = {x = 5} mt.__add = function() return "added" end print(o.x, o + 1) mt.__index = nil print(o.x)  --> 5	added
--> nil
mt.__index = function() return "f" end print(o.y, o[1]) rawset(mt, "__index", {y = "r"}) print(o.y) setmetatable(o, nil) print(o.y)  --> f	f
--> r
--> nil
-- getmetatable, __metatable, __name
print(getmetatable(o), getmetatable(a) == V, getmetatable("").__index == string, getmetatable(1))  --> nil	true	true	nil
local locked = setmetatable({}, {__metatable = "locked"}) print(getmetatable(locked), pcall(setmetatable, locked, {}))  --> locked	false	cannot change a protected metatable
print(pcall(setmetatable, 1, {})) print(pcall(setmetatable, {})) print(pcall(setmetatable, {}, 1))
--> false	bad argument #1 to 'setmetatable' (table expected, got number)
--> false	bad argument #2 to 'setmetatable' (nil or table expected, got no value)
--> false	bad argument #2 to 'setmetatable' (nil or table expected, got number)
local named = setmetatable({}, {__name = "My.Type"}) print(tostring(named):match("^My.Type: ") ~= nil, pcall(function() return named + 1 end))
--> true	false	metatables.lua:65: attempt to perform arithmetic on a My.Type value (upvalue 'named')
print(pcall(tostring, setmetatable({}, {__tostring = function() return {} end})))  --> false	'__tostring' must return a string
-- __eq only for two tables, __lt result becomes a boolean
print(setmetatable({}, {__eq = function() return true end}) == 1, setmetatable({}, {__lt = function() return 1 end}) < 1, setmetatable({}, {__le = function() return nil end}) <= 1)
--> false	true	false
-- __pairs, __close, __call chain
local pr = setmetatable({}, {__pairs = function(t) return function(_, k) if not k then return 1, "one" end end, t, nil end})
for k, v in pairs(pr) do print(k, v) end  --> 1	one
local c1 = setmetatable({}, {__call = function(self, x) return "c1", x end}) local c2 = setmetatable({}, {__call = c1}) print(c2(5) , pcall(c1, 7))
--> c1	true	c1	7
do
  local function res(n) return setmetatable({}, {__close = function(_, e) print("close " .. n, e) end}) end
  do local x <close> = res("x") local y <close> = res("y") print("body") end  --> body
--> close y	nil
--> close x	nil
  for i = 1, 2 do local z <close> = res(i) if i == 1 then goto next end print("last") ::next:: end  --> close 1	nil
--> last
--> close 2	nil
  local function early() local r <close> = res("r") return "value", 2 end print(early())  --> close r	nil
--> value	2
  print(pcall(function() local e <close> = res("e") error("oops", 0) end))  --> close e	oops
--> false	oops
  print(pcall(function() local bad <close> = 5 end))  --> false	metatables.lua:88: variable 'bad' got a non-closable value
  local n <close> = nil local f <close> = false print("nil and false are fine")
end --> nil and false are fine
print(pcall(function() return setmetatable({}, { __add = 34 }) + 1 end))   --> false	metatables.lua:91: attempt to call a number value (metamethod 'add')
print(pcall(function() local t = setmetatable({}, { __lt = {} }) return t < t end))   --> false	metatables.lua:92: attempt to call a table value (metamethod 'lt')
print(pcall(function() local _ENV = {} return none + 1 end))   --> false	metatables.lua:93: attempt to perform arithmetic on a nil value (global 'none')
