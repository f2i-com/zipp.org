-- §2.6 Coroutines, §6.2 Coroutine Manipulation
local co = coroutine.create(function(a, b)
  print("start", a, b)
  local c = coroutine.yield(a + b) print("got", c)
  local d, e = coroutine.yield(c * 2) print("got", d, e)
  return "end", 99
end)
print(coroutine.status(co), coroutine.resume(co, 1, 2))  --> start	1	2
--> suspended	true	3
print(coroutine.resume(co, 10)) print(coroutine.resume(co, "x", "y")) print(coroutine.status(co), coroutine.resume(co))
--> got	10
--> true	20
--> got	x	y
--> true	end	99
--> dead	false	cannot resume dead coroutine
local function gen(n) return coroutine.wrap(function() for i = 1, n do coroutine.yield(i) end end) end
for v in gen(4) do io.write(v, " ") end print()  --> 1 2 3 4 
-- a yield from calls within calls, loops and conditions
local function walk(t) if t then walk(t.l) coroutine.yield(t.v) walk(t.r) end end
local tree = {v = 4, l = {v = 2, l = {v = 1}, r = {v = 3}}, r = {v = 6, l = {v = 5}}}
for v in coroutine.wrap(function() walk(tree) end) do io.write(v, " ") end print()  --> 1 2 3 4 5 6 
-- values both ways, nil and none
local echo = coroutine.wrap(function(...) local args = {n = select("#", ...), ...} while true do args = table.pack(coroutine.yield(args.n, table.unpack(args, 1, args.n))) end end)
print(echo()) print(echo(nil)) print(echo(1, nil, 3)) print(echo(nil, nil))  --> 0
--> 1	nil
--> 3	1	nil	3
--> 2	nil	nil
-- errors
local bad = coroutine.create(function() coroutine.yield(1) error("oops") end)
print(coroutine.resume(bad)) print(coroutine.resume(bad)) print(coroutine.status(bad), coroutine.resume(bad))  --> true	1
--> false	coroutines.lua:29: oops
--> dead	false	cannot resume dead coroutine
print(type(select(2, pcall(coroutine.wrap(function() error({}) end))))) print(pcall(coroutine.wrap(function() error("w", 0) end)))
--> table
--> false	w
print(pcall(coroutine.yield, 1)) print(coroutine.isyieldable(), select(2, coroutine.running()))  --> false	attempt to yield from outside a coroutine
--> false	true
-- pcall around a yield
local p = coroutine.wrap(function()
  local ok, v = pcall(function() local x = coroutine.yield("in pcall") error("got " .. x, 0) end)
  coroutine.yield(ok, v)
  local ok2, v2 = xpcall(function() coroutine.yield("in xpcall") return "fine" end, print)
  return ok2, v2
end)
print(p()) print(p("arg")) print(p()) print(p())  --> in pcall
--> false	got arg
--> in xpcall
--> true	fine
-- status
local outer outer = coroutine.create(function()
  local inner = coroutine.create(function() print(coroutine.status(outer), coroutine.isyieldable()) end)
  print(coroutine.status(outer), coroutine.status(inner)) coroutine.resume(inner) print(coroutine.status(inner))
  print(coroutine.resume(outer)) print(coroutine.resume(coroutine.running()))
end)
coroutine.resume(outer)  --> running	suspended
--> normal	true
--> dead
--> false	cannot resume non-suspended coroutine
--> false	cannot resume non-suspended coroutine
-- close
local cl = coroutine.create(function() local x <close> = setmetatable({}, {__close = function() print("closed") end}) coroutine.yield() end)
coroutine.resume(cl) print(coroutine.close(cl), coroutine.status(cl)) print(coroutine.close(coroutine.create(print)))  --> closed
--> true	dead
--> true
-- generic for with a yielding body, methods and tail calls
local Q = {} Q.__index = Q function Q:push(x) self[#self + 1] = x coroutine.yield(#self) return self end
local q = setmetatable({}, Q)
local w = coroutine.wrap(function() for i, v in ipairs({"a", "b"}) do q:push(v) end return Q.push(q, "c") end)
print(w(), w(), w(), w() == q, #q)  --> 1	2	3	true	3
-- producer and consumer
local function producer() return coroutine.create(function() for _, l in ipairs{"x", "y"} do coroutine.yield(l) end return nil end) end
local function filter(prod) return coroutine.create(function() local n = 1 while true do local _, l = coroutine.resume(prod) if not l then return nil end coroutine.yield(n .. ":" .. l) n = n + 1 end end) end
local f = filter(producer()) while true do local _, l = coroutine.resume(f) if not l then break end io.write(l, " ") end print()  --> 1:x 2:y 
-- permutations, from the book
local function permgen(a, n) n = n or #a if n <= 1 then coroutine.yield(a) else
  for i = 1, n do a[n], a[i] = a[i], a[n] permgen(a, n - 1) a[n], a[i] = a[i], a[n] end end end
for p in coroutine.wrap(function() permgen{1, 2, 3} end) do io.write(table.concat(p), " ") end print()  --> 231 321 312 132 213 123 
print(type(co), tostring(co):match("^thread: ") ~= nil, coroutine.wrap(function(...) return select("#", ...) end)(1, 2, 3))  --> thread	true	3
local many = {} for i = 1, 1000 do many[i] = coroutine.wrap(function() local s = i while true do s = s + coroutine.yield(s) end end) many[i]() end
local s = 0 for i = 1, 1000 do s = s + many[i](1) end print(s)  --> 501500
print(select(2, coroutine.resume(coroutine.create(function() return table.sort({3, 2, 1}, function(a, b) coroutine.yield() end) end))))
--> attempt to yield across a C-call boundary
goto fin do print("no") end ::fin:: print("end")  --> end
print(coroutine.isyieldable(coroutine.create(function() end)), coroutine.isyieldable())   --> true	false
coroutine.wrap(function() string.gsub("a", "a", function() io.write(tostring(coroutine.isyieldable()), " ") end) print(coroutine.isyieldable()) end)()   --> false true
local own
own = coroutine.create(function() local x <close> = setmetatable({}, { __close = function() print(pcall(coroutine.close, own)) end }) coroutine.yield() end)
coroutine.resume(own) print(coroutine.close(own), coroutine.status(own))
--> false	cannot close a running coroutine
--> true	dead
-- `__close` may yield (§3.3.8), but not while coroutine.close runs it.
local slow = { __close = function(_, e) coroutine.yield("closing " .. tostring(e)) end }
local late = coroutine.wrap(function() do local x <close> = setmetatable({}, slow) end for _ in function() end, nil, nil, setmetatable({}, slow) do end
  return pcall(function() local x <close> = setmetatable({}, slow) error("e", 0) end) end)
print(late(), late(), late(), late())   --> closing nil	closing nil	closing e	false	e
local shut = coroutine.create(function() local x <close> = setmetatable({}, slow) coroutine.yield() end)
coroutine.resume(shut) print(coroutine.close(shut))   --> false	attempt to yield across a C-call boundary
-- Jumps that cross, in a function that may yield.
local function jumps()
  local list, i = {}, 0
  ::again::
  local n = i * 10
  list[#list + 1] = function() n = n + 1 return n end
  i = i + 1
  if i < 2 then goto again end
  goto last
  ::first:: print(list[1](), list[1](), list[2]())
  goto done
  ::last:: coroutine.yield(n) goto first
  ::done::
end
local j = coroutine.wrap(jumps) print(j()) j() print(pcall(jumps))
--> 10
--> 1	2	11
--> false	attempt to yield from outside a coroutine
