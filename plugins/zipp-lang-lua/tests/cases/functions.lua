-- §3.4.10 Function calls, §3.4.11 Function definitions, §3.4.12 Lists of expressions
local function f() return 1, 2, 3 end
local a, b, c = f() print(a, b, c) print(f()) print((f())) print(f(), f()) print(f(), 10)
--> 1	2	3
--> 1	2	3
--> 1
--> 1	1	2	3
--> 1	10
local function none() end
print(none()) print((none())) print(none(), none()) print(select("#", none()), select("#", none(), none()), select("#", (none())))
--> 
--> nil
--> nil
--> 0	1	1
local function id(...) return ... end
print(id()) print(id(nil)) print(id(nil, nil)) print(id(id(1, 2), id(3, 4))) print(#{id(1, 2, 3)}, (id(5, 6)))
--> 
--> nil
--> nil	nil
--> 1	3	4
--> 3	5
local function va(...)
  local a, b = ...
  local t, n = {...}, select("#", ...)
  return n, a, b, #t, (...), select(-1, "x", ...)
end
print(va()) print(va(1)) print(va(1, 2, 3)) print(va(nil, 2))
--> 0	nil	nil	0	nil	x
--> 1	1	nil	1	1	1
--> 3	1	2	3	1	3
--> 2	nil	2	2	nil	2
local function rest(a, ...) return a, ... end
print(rest()) print(rest(1)) print(rest(1, 2, 3)) print((rest(1, 2)))  --> nil
--> 1
--> 1	2	3
--> 1
print(select(2, "a", "b", "c")) print(select(-2, "a", "b", "c")) print(select(5, "a")) print(pcall(select, 0))
--> b	c
--> b	c
--> 
--> false	bad argument #1 to 'select' (index out of range)
print((function(...) local s = 0 for i, v in ipairs({...}) do s = s + v end return s end)(1, 2, 3))  --> 6
print(string.format("%s %s", id("a", "b")), math.max(id(3, 9, 4)), #table.pack(id(1, nil, 3)), table.pack(id(1, nil)).n)  --> a b	9	3	2
-- too few arguments are nil, extra ones are dropped
local function two(a, b) return a, b end
print(two(1)) print(two(1, 2, 3)) print(two()) print(two(id(1, 2, 3)))  --> 1	nil
--> 1	2
--> nil	nil
--> 1	2
-- arguments that are changed
local function change(a, b) a = a or 5 b = b + a return a, b end print(change(nil, 1), change(2, 3))  --> 5	2	5
-- methods
local obj = {n = 0, sub = {name = "s"}}
function obj:add(k) self.n = self.n + (k or 1) return self end
function obj.sub:hello(x) return self.name .. x end
function obj.sub.plain(x) return x end
print(obj:add():add(5).n, obj.sub:hello("!"), obj.sub.plain(7), obj["add"](obj, 1).n)  --> 6	s!	7	7
local o2 = {self = 1, f = function(self) return self.self end} print(o2:f())  --> 1
print(("x"):rep(3), ("%d"):format(5), #("abc"):upper(), ("a"):byte())  --> xxx	5	3	97
-- calls without parentheses
local function name(x) return type(x) == "table" and #x or x end
print(name"str", name[[long]], name{1, 2}, type{}, #"abc")  --> str	long	2	table	3
-- recursion
local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end print(fib(20))  --> 6765
local even, odd
function even(n) if n == 0 then return true end return odd(n - 1) end
function odd(n) if n == 0 then return false end return even(n - 1) end
print(even(100000), odd(7))  --> true	true
local function loop(n, acc) if n == 0 then return acc end return loop(n - 1, acc + n) end print(loop(300000, 0))  --> 45000150000
local function vloop(n, ...) if n == 0 then return ... end return vloop(n - 1, ...) end print(vloop(50000, "a", "b"))  --> a	b
function global_fact(n) return n <= 1 and 1 or n * global_fact(n - 1) end print(global_fact(20), global_fact(21), global_fact(21.0))
--> 2432902008176640000	-4249290049419214848	5.1090942171709e+19
print(pcall(function() local function deep(n) return 1 + deep(n + 1) end return deep(1) end))  --> false	stack overflow
-- functions are values
local ops = {["+"] = function(a, b) return a + b end, ["-"] = function(a, b) return a - b end}
print(ops["+"](5, 3), ops["-"](5, 3), (function(x) return x * 2 end)(21))  --> 8	2	42
print(print == print, f == f, f == id, tostring(f) == tostring(f), tostring(f):match("^function: ") ~= nil)  --> true	true	false	true	true
local compose = function(f, g) return function(...) return f(g(...)) end end
print(compose(function(a, b) return b, a end, id)(1, 2))  --> 2	1
-- evaluation order of what a statement needs
local t, trace = {}, {} local function tr(x, v) trace[#trace + 1] = x return v end
t[tr("k", 1)] = tr("v", 2) print(table.concat(trace, " "), t[1])  --> k v	2
trace = {} local _ = tr("a", 1) + tr("b", 2) * tr("c", 3) print(table.concat(trace, " "))  --> a b c
trace = {} id(tr("1"), tr("2"), tr("3")) print(table.concat(trace, " "))  --> 1 2 3
local x = 1 local function setx() x = 10 return 5 end print(x + setx(), x)  --> 15	10
x = 1 local r = {x, setx(), x} print(r[1], r[2], r[3])  --> 1	5	10
x = 1 print(x, setx(), x)  --> 1	5	10
x = 1 local s = x .. setx() .. x print(s)  --> 1510
-- _ENV
do local _ENV = {print = print} y = 5 print(y, _ENV.y, x) end print(y)  --> 5	5	10
--> nil
local function env(_ENV) return a1 + b1 end print(env{a1 = 1, b1 = 2})  --> 3
local fenv = load("x1 = 1; return x1, print", "c", "t", {}) print(fenv())  --> 1	nil
glob = 5 print(_G.glob, _ENV.glob, _G == _ENV, _G._G == _G, rawget(_G, "glob")) _G.glob2 = 6 print(glob2)  --> 5	5	true	true	5
--> 6
setmetatable(_G, {__index = function(_, k) return "?" .. k end, __newindex = function(t, k, v) rawset(t, k, v * 2) end})
print(nothere, glob) newglobal = 21 print(newglobal) setmetatable(_G, nil) print(nothere)  --> ?nothere	5
--> 42
--> nil
