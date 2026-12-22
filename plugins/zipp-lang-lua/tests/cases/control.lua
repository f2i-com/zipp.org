-- §3.3 Statements, §3.5 Visibility rules
for i = 1, 3 do io.write(i, " ") end for i = 3, 1, -1 do io.write(i, " ") end for i = 1, 0 do io.write("no") end print()
--> 1 2 3 3 2 1 
for i = 1.0, 2 do io.write(i, " ") end for i = 1, 2, 0.5 do io.write(i, " ") end for i = 1, 2.9 do io.write(i, " ") end print()
--> 1.0 2.0 1.0 1.5 2.0 1 2 
for i = 3, 1, -0.5 do io.write(i, " ") end for i = 0.1, 0.35, 0.1 do io.write(i, " ") end print()
--> 3.0 2.5 2.0 1.5 1.0 0.1 0.2 0.3 
for i = math.maxinteger - 1, math.maxinteger do io.write(i, " ") end
for i = math.mininteger, math.mininteger + 1 do io.write(i, " ") end
for i = math.maxinteger - 1, math.huge do io.write(i, " ") end print()
--> 9223372036854775806 9223372036854775807 -9223372036854775808 -9223372036854775807 9223372036854775806 9223372036854775807 
for i = math.mininteger, math.maxinteger, math.maxinteger do io.write(i, " ") end
for i = 1, -math.huge, -math.maxinteger do io.write(i, " ") end for i = 1, 0/0 do io.write("no") end print()
--> -9223372036854775808 -1 9223372036854775806 1 -9223372036854775806 
for _, f in ipairs { function() for i = 1, 10, 0 do end end, function() for i = 1.0, 10, 0 do end end,
  function() for i = "a", 10 do end end, function() for i = 1, {} do end end, function() for i = 1, 2, {} do end end,
  function() for i = nil, 10 do end end } do print((select(2, pcall(f)))) end
--> control.lua:15: 'for' step is zero
--> control.lua:15: 'for' step is zero
--> control.lua:16: bad 'for' initial value (number expected, got string)
--> control.lua:16: bad 'for' limit (number expected, got table)
--> control.lua:16: bad 'for' step (number expected, got table)
--> control.lua:17: bad 'for' initial value (number expected, got nil)
-- the control variable is a copy, and new in each iteration
local fs = {} for i = 1, 3 do fs[i] = function() i = i + 1 return i end end
print(fs[1](), fs[1](), fs[2](), fs[3]())  --> 2	3	3	4
for i = 1, 3 do local j = i i = i * 10 io.write(j, "/", i, " ") end print()  --> 1/10 2/20 3/30 
local gs = {} for _, v in ipairs { "a", "b" } do gs[#gs + 1] = function() return v end end print(gs[1](), gs[2]())  --> a	b
local ws, n = {}, 0 while n < 3 do n = n + 1 local x = n ws[n] = function() x = x + 1 return x end end
print(ws[1](), ws[1](), ws[2](), ws[3]())  --> 2	3	3	4
-- the limits are computed once, in order
local log = {} local function p(x) log[#log + 1] = x return x end
for i = p(1), p(2), p(1) do p("body") end print(table.concat(log, ","))  --> 1,2,1,body,body
local i = 1 repeat local done = i == 3 i = i + 1 until done print(i)  --> 4
local k = 0 while true do k = k + 1 if k == 5 then break end end print(k)  --> 5
if nil then print("no") elseif 0 then print("zero is true") else print("no") end  --> zero is true
if false then elseif nil then else print("else") end  --> else
-- goto
for i = 1, 3 do for j = 1, 3 do if j == 2 then goto continue end io.write(i, j, " ") ::continue:: end end print()  --> 11 13 21 23 31 33 
do local i = 1 ::top:: if i <= 3 then io.write(i, " ") i = i + 1 goto top end print() end  --> 1 2 3 
for i = 1, 3 do for j = 1, 3 do if i * j == 4 then goto out end end end ::out:: print("out")  --> out
do local fns, i = {}, 1 ::again:: local x = i fns[i] = function() return x end i = i + 1 if i <= 3 then goto again end
  print(fns[1](), fns[2](), fns[3]()) end  --> 1	2	3
do goto a ::b:: io.write("b ") goto c ::a:: io.write("a ") goto b ::c:: print("c") end  --> a b c
local function machine(s) local i, out = 1, {}
  ::start:: local ch = s:sub(i, i) i = i + 1
  if ch == "a" then goto isa elseif ch == "b" then goto isb else goto stop end
  ::isa:: out[#out + 1] = "A" goto start
  ::isb:: out[#out + 1] = "B" if #out > 5 then goto stop end goto start
  ::stop:: return table.concat(out) end
print(machine("abba"), machine("abbbbbbbbbb"), machine(""))  --> ABBA	ABBBBB	
repeat local x = 5 if x then goto cont end x = 6 ::cont:: until true print("ok")  --> ok
while true do do goto brk end ::brk:: break end print("ok")  --> ok
do local n = 0 ::l:: n = n + 1 for i = 1, 3 do if n < 4 then goto l end end print(n) end  --> 4
for i = 1, 2 do ::r:: do local c = (c or 0) + 1 if i == 1 and #log < 7 then log[#log + 1] = 0 goto r end end io.write(#log, " ") end print()  --> 7 7 
-- blocks and shadowing
local x = 1 do local x = x + 1 print(x) do local x = x + 1 print(x) end end print(x)  --> 2
--> 3
--> 1
local x, x = 5, 6 print(x) local y <const> = 7 print(y)  --> 6
--> 7
-- assignment
local a, b, c = 1 print(a, b, c) a, b, c = 1, 2, 3, 4 print(a, b, c) a, b = b, a print(a, b)  --> 1	nil	nil
--> 1	2	3
--> 2	1
local t = {1, 2, 3} local q = 1 q, t[q] = 2, "x" print(q, t[1], t[2])  --> 2	x	2
t[1], t[2], t[3] = t[3], t[1] print(t[1], t[2], t[3])  --> 3	x	nil
local function two() return 10, 20 end
a, b, c = two() print(a, b, c) a, b, c = 0, two() print(a, b, c) a, b, c = two(), 5 print(a, b, c) a, b = (two()) print(a, b)
--> 10	20	nil
--> 0	10	20
--> 10	5	nil
--> 10	nil
t = {} t.x, t.y = two() print(t.x, t.y) t.a, t.b, t.c = 1, two() print(t.a, t.b, t.c)  --> 10	20
--> 1	10	20
-- and, or, not
print(nil and 1, false and 1, 1 and 2, nil or 1, false or nil, 1 or 2, not 1, not nil, 0 and 1, "" and 1)
--> nil	false	2	1	nil	1	false	true	1	1
print(1 and nil or 3, false or false, nil == false, (nil or false) == false, 1 == 1 and "yes" or "no", nil and nil or 7)
--> 3	false	false	true	yes	7
local calls = 0 local function hit(v) calls = calls + 1 return v end
print(hit(false) and hit(1), hit(1) or hit(2), calls, hit(nil) == nil and hit(0))  --> false	1	2	0
-- closures share variables
local function counter() local c = 0 return function() c = c + 1 return c end, function() return c end end
local inc, get = counter() inc() inc() print(get()) local inc2, get2 = counter() inc2() print(get(), get2())  --> 2
--> 2	1
-- generic for: any function, and more than two values
local function range(n) return function(s, c) if c < s then return c + 1, c * 2, "z" end end, n, 0 end
for i, d, z in range(3) do io.write(i, ":", d, z, " ") end print()  --> 1:0z 2:2z 3:4z 
for k, v, w in next, {5} do print(k, v, w) end  --> 1	5	nil
for a in (function() local n = 0 return function() n = n + 1 if n < 4 then return n end end end)() do io.write(a, " ") end print()  --> 1 2 3 
print(pcall(function() for x in 5 do end end))  --> false	control.lua:92: attempt to call a number value (for iterator 'for iterator')
print(pcall(function() for x in pairs(nil) do end end))  --> false	control.lua:93: bad argument #1 to 'for iterator' (table expected, got nil)
for i = math.mininteger, -10e100 do io.write("no ") end for i = math.maxinteger, 10e100, -1 do io.write("no ") end
for i = math.maxinteger - 1, 1e100 do io.write(i, " ") end print("end")   --> 9223372036854775806 9223372036854775807 end

-- Jumps that cross, around a local that functions capture: each pass makes a
-- new one (§3.5).
do
  local list, i = {}, 0
  ::again::
  local n = i * 10
  local function count() n = n + 1 return n end
  list[#list + 1] = count
  i = i + 1
  if i < 3 then goto again end
  goto last
  ::first:: print(list[1](), list[1](), list[2](), list[3](), n)
  goto done
  ::last:: io.write("last ") goto first
  ::done::
end
--> last 1	2	11	21	21
-- A label is visible in the blocks inside its own; the scope of a local ends
-- before the labels at the end of a block, unless `until` follows (§3.5).
print(load("::a:: do ::a:: end"))   --> nil	[string "::a:: do ::a:: end"]:1: label 'a' already defined on line 1
print(load("::a:: return function() ::a:: end") ~= nil, load("goto a local x ::a:: ; ::b::") ~= nil)   --> true	true
print(load("goto a local x ::a:: x = 1"))   --> nil	[string "goto a local x ::a:: x = 1"]:1: <goto a> at line 1 jumps into the scope of local 'x'
print(load("repeat goto a local x ::a:: until x"))   --> nil	[string "repeat goto a local x ::a:: until x"]:1: <goto a> at line 1 jumps into the scope of local 'x'
for i = math.maxinteger, math.maxinteger - 2, -1 do io.write(i, " ") end for i = math.mininteger + 1, math.mininteger, -1 do io.write(i, " ") end print()
--> 9223372036854775807 9223372036854775806 9223372036854775805 -9223372036854775807 -9223372036854775808 
-- The fourth value of a generic `for` is closed when the loop ends (§3.3.5).
local function counted(n, name)
  return function(_, i) i = (i or 0) + 1 if i <= n then return i end end, nil, nil,
    setmetatable({}, { __close = function(_, e) io.write("closed ", name, " ", tostring(e), " ") end })
end
for i in counted(2, "a") do io.write(i, " ") end print()   --> 1 2 closed a nil 
for i in counted(3, "b") do for j in counted(3, "c") do if j == 2 then goto leave end io.write(i, j, " ") end end ::leave:: print()   --> 11 closed c nil closed b nil 
print((function() for i in counted(3, "d") do return "returned", i end end)())   --> closed d nil returned	1
print(pcall(function() for i in counted(3, "e") do error("stop", 0) end end))   --> closed e stop false	stop
print(pcall(function() for i in function() end, nil, nil, 1 do end end))   --> false	control.lua:131: variable '(for state)' got a non-closable value
