-- §2.3 Error Handling, §6.1 error, assert, pcall, xpcall
print(pcall(error)) print(pcall(error, nil)) print(pcall(error, "m")) print(pcall(error, "m", 0))  --> false	nil
--> false	nil
--> false	m
--> false	m
print(pcall(function() error("one") end)) print(pcall(function() error("one", 1) end)) print(pcall(function() error("zero", 0) end))
--> false	errors.lua:6: one
--> false	errors.lua:6: one
--> false	zero
local function check(x) if not x then error("bad x", 2) end return x end
print(pcall(function()
  local y = 1
  check(false)
end))  --> false	errors.lua:13: bad x
local t = {code = 5} local ok, e = pcall(error, t) print(ok, e == t, e.code)  --> false	true	5
print(pcall(error, 42)) print(select("#", pcall(error))) print(pcall(error, true))  --> false	42
--> 2
--> false	true
-- assert
print(pcall(assert, false)) print(pcall(assert, nil, "msg")) print(select(2, pcall(assert, false, t)) == t) print(assert(1, "no", 3)) print(pcall(assert))
--> false	assertion failed!
--> false	msg
--> true
--> 1	no	3
--> false	bad argument #1 to 'assert' (value expected)
-- pcall gives all results
print(pcall(function() return 1, nil, 3 end)) print(pcall(function() end)) print(pcall(pcall, error, "x"))  --> true	1	nil	3
--> true
--> true	false	x
print(xpcall(function(a, b) return a + b end, print, 1, 2))  --> true	3
print(xpcall(function() error("E", 0) end, function(m) return m .. "!", 2 end))  --> false	E!
print(xpcall(function() local x = nil; return x.y end, function(m) return "H:" .. m end))
--> false	H:errors.lua:32: attempt to index a nil value (local 'x')
print(pcall(5)) print(pcall({})) print(pcall(nil, 1))  --> false	attempt to call a number value
--> false	attempt to call a table value
--> false	attempt to call a nil value
-- nested, and errors in handlers
print(pcall(function()
  local ok, e = pcall(error, "inner", 0)
  error(e .. " outer", 0)
end))  --> false	inner outer
print(select("#", xpcall(error, function() error("again") end)))  --> 2
-- names in messages
local up = nil
local function msg(f, ...) print((select(2, pcall(f, ...)))) end
msg(function() local a = {} a.b.c = 1 end)      --> errors.lua:46: attempt to index a nil value (field 'b')
msg(function() local a = {b = {}} a.b.c.d = 1 end)  --> errors.lua:47: attempt to index a nil value (field 'c')
msg(function() up.x = 1 end)                    --> errors.lua:48: attempt to index a nil value (upvalue 'up')
msg(function() glob.x = 1 end)                  --> errors.lua:49: attempt to index a nil value (global 'glob')
msg(function() glob() end)                      --> errors.lua:50: attempt to call a nil value (global 'glob')
msg(function() local a = {} a.f() end)          --> errors.lua:51: attempt to call a nil value (field 'f')
msg(function() local a = {} a:f() end)          --> errors.lua:52: attempt to call a nil value (method 'f')
msg(function() local a = 5 a() end)             --> errors.lua:53: attempt to call a number value (local 'a')
msg(function() ("x"):nope() end)                --> errors.lua:54: attempt to call a nil value (method 'nope')
msg(function() local s = "a" return s + 1 end)  --> errors.lua:55: attempt to perform arithmetic on a string value (local 's')
msg(function() return {} .. "x" end)            --> errors.lua:56: attempt to concatenate a table value
msg(function() local a = {} return a.x .. "x" end)  --> errors.lua:57: attempt to concatenate a nil value (field 'x')
msg(function() return 1 < "2" end)              --> errors.lua:58: attempt to compare number with string
msg(function() return {} < {} end)              --> errors.lua:59: attempt to compare two table values
msg(function() return nil > 1 end)              --> errors.lua:60: attempt to compare number with nil
msg(function() return #nil end)                 --> errors.lua:61: attempt to get length of a nil value
msg(function() return -{} end)                  --> errors.lua:62: attempt to perform arithmetic on a table value
msg(function(t) t[nil] = 1 end, {})             --> errors.lua:63: table index is nil
msg(function() return math.floor("x") end)      --> errors.lua:64: bad argument #1 to 'floor' (number expected, got string)
msg(function() return ("x"):rep(1e100) end)     --> errors.lua:65: bad argument #1 to 'rep' (number has no integer representation)
msg(function() return ("x"):rep({}) end)        --> errors.lua:66: bad argument #1 to 'rep' (number expected, got table)
msg(function() string.rep() end)                --> errors.lua:67: bad argument #1 to 'rep' (string expected, got no value)
msg(function() string.rep(nil, 1) end)          --> errors.lua:68: bad argument #1 to 'rep' (string expected, got nil)
msg(function() setmetatable(1, 2) end)          --> errors.lua:69: bad argument #1 to 'setmetatable' (table expected, got number)
msg(function() ipairs() end)                    --> errors.lua:70: bad argument #1 to 'ipairs' (table expected, got no value)
msg(function() table.concat({1, {}, 3}) end)    --> errors.lua:71: invalid value (at index 2) in table for 'concat'
msg(function() table.insert({1, 2}, 6, 1) end)  --> errors.lua:72: bad argument #2 to 'insert' (position out of bounds)
msg(function() table.insert({1, 2}) end)        --> errors.lua:73: wrong number of arguments to 'insert'
msg(function() tostring() end)                  --> errors.lua:74: bad argument #1 to 'tostring' (value expected)
msg(function() tonumber("z", 99) end)           --> errors.lua:75: bad argument #2 to 'tonumber' (base out of range)
msg(function() tonumber(5, 10) end)             --> errors.lua:76: bad argument #1 to 'tonumber' (string expected, got number)
msg(function() return math.tointeger(2^53) | 1.5 end)  --> errors.lua:77: number has no integer representation
msg(function()
  local a = 1
  local b = a +
    up
end)  --> errors.lua:80: attempt to perform arithmetic on a nil value (upvalue 'up')
-- load
print(load("return 1 + 1")()) print(load("x =")) print(load("return ...", "n")(7, 8))  --> 2
--> nil	[string "x ="]:1: unexpected symbol near <eof>
--> 7	8
msg(load("error('in')", "@file.lua")) msg(load("\n\nerror('in')", "=name")) msg(load("local x\nx()", "first line\nmore"))
--> file.lua:1: in
--> name:3: in
--> [string "first line..."]:2: attempt to call a nil value (local 'x')
local parts, n = {"return ", "1", " + 2", nil}, 0
print(load(function() n = n + 1 return parts[n] end)()) print(load(function() return nil end)())  --> 3
--> 
print(pcall(load, "x", "n", "b")) print(load("x = 1", "n", "b"))  --> true	nil	attempt to load a text chunk (mode is 'b')
--> nil	attempt to load a text chunk (mode is 'b')
local env = {} load("a = 1 b = a + 1", "n", "t", env)() print(env.a, env.b, a)  --> 1	2	nil
print(pcall(load("local t <const> = 1 return t")))  --> true	1
print(load("local x = 5 return function() x = x + 1 return x end")()())  --> 6
-- a function that calls `error` under another name, at each level
do
  local fail = error
  local function f(level) return fail("m", level) end
  local function g(level) fail("m", level) end
  local function h(level)
    local ok, m = pcall(function() f(level) return 1 end) return m
  end
  print(h(0), h(1), pcall(g, 1)) print(select(2, pcall(function() g(2) return 1 end)))
end
--> m	errors.lua:102: m	false	errors.lua:103: m
--> errors.lua:107: m
print(xpcall(error, function(m) if m == "a" then error("b", 0) end return m .. "!" end, "a", 0))   --> false	b!
-- A call looks at what it calls after its arguments (§3.4.10), and is at the
-- line where its expression starts.
print(pcall(function() local n n(io.write("argument ")) end))   --> argument false	errors.lua:114: attempt to call a nil value (local 'n')
print(pcall(function() local n = {} n:go(io.write("argument ")) end))   --> argument false	errors.lua:115: attempt to call a nil value (method 'go')
print(pcall(function()
  local t = {}
  t
    .x
    (1)
end))
--> false	errors.lua:118: attempt to call a nil value (field 'x')
