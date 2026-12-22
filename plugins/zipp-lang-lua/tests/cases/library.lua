-- §6.6 Table Manipulation
local t = {3, 1, 2} table.sort(t) print(table.concat(t, ",")) table.sort(t, function(a, b) return a > b end) print(table.concat(t, ","))  --> 1,2,3
--> 3,2,1
local w = {"banana", "apple", "Cherry"} table.sort(w) print(table.concat(w, " ")) table.sort(w, function(a, b) return a:lower() < b:lower() end) print(table.concat(w, " "))
--> Cherry apple banana
--> apple banana Cherry
local big = {} for i = 1, 1000 do big[i] = (i * 7919) % 1009 end table.sort(big) local ok = true for i = 2, 1000 do ok = ok and big[i - 1] <= big[i] end print(ok)  --> true
local mixed = {1.5, 1, 2, 0.5, math.maxinteger, -1} table.sort(mixed) print(table.concat(mixed, " "))  --> -1 0.5 1 1.5 2 9223372036854775807
print(pcall(table.sort, {1, "x", 2})) print(select("#", table.sort({})))  --> false	attempt to compare string with number
--> 0
print(table.concat({}), table.concat({1, 2, 3}), table.concat({1, 2, 3}, "-", 2), table.concat({1, 2, 3}, "-", 2, 2), table.concat({1.5, "a"}, " ")) print(pcall(table.concat, {1}, ",", 1, 2))
--> 	123	2-3	2	1.5 a
--> false	invalid value (at index 2) in table for 'concat'
local q = {} table.insert(q, "a") table.insert(q, 1, "b") table.insert(q, 3, "c") print(table.concat(q)) print(table.remove(q), table.remove(q, 1), #q, table.remove(q), table.remove(q), #q)  --> bac
--> c	b	1	a	nil	0
print(table.unpack({1, 2, 3})) print(table.unpack({1, 2, 3}, 2)) print(table.unpack({1, nil, 3}, 1, 3)) print(table.unpack({}, 1, 2)) print((table.unpack({1, 2})))
--> 1	2	3
--> 2	3
--> 1	nil	3
--> nil	nil
--> 1
local p = table.pack(1, nil, 3) print(p.n, p[1], p[2], p[3], table.pack().n)  --> 3	1	nil	3	0
print(table.concat(table.move({1, 2, 3}, 1, 3, 2), ",")) print(table.concat(table.move({1, 2, 3}, 2, 3, 1), ",")) print(table.concat(table.move({1, 2}, 1, 2, 3, {9, 9}), ","))
--> 1,1,2,3
--> 2,3,3
--> 9,9,1,2
print(table.remove({}), table.remove({}, 0), pcall(table.remove, {1, 2}, 5))  --> nil	nil	false	bad argument #2 to 'remove' (position out of bounds)
local prox = setmetatable({}, {__index = function(_, i) if i <= 3 then return i * 10 end end, __len = function() return 3 end}) print(table.concat(prox, " "), table.unpack(prox))  --> 10 20 30	10	20	30
-- §6.7 Mathematical Functions
print(math.floor(3.7), math.floor(-3.7), math.ceil(3.2), math.ceil(-3.2), math.floor(5), math.floor(2^70) == 2^70, math.type(math.floor(3.0)))  --> 3	-4	4	-3	5	true	integer
print(math.max(1, 2.5), math.max(3, 2), math.min(1, 2.0, -1), math.max(1.0, 1), math.min(2)) print(pcall(math.max))  --> 2.5	3	-1	1.0	2
--> false	bad argument #1 to 'max' (value expected)
print(math.abs(-5), math.abs(-5.5), math.abs(math.mininteger), math.sqrt(16), math.sqrt(2), math.exp(0), math.log(1), math.log(8, 2), math.log(100, 10), math.log(27, 3))
--> 5	5.5	-9223372036854775808	4.0	1.4142135623731	1.0	0.0	3.0	2.0	3.0
print(math.sin(0), math.cos(0), math.tan(0), math.asin(1), math.acos(1), math.atan(1), math.atan(1, -1), math.pi, math.huge, -math.huge)  --> 0.0	1.0	0.0	1.5707963267949	0.0	0.78539816339745	2.3561944901923	3.1415926535898	inf	-inf
print(math.fmod(7, 3), math.fmod(-7, 3), math.fmod(7, -3), math.fmod(5.5, 2), math.fmod(-6, 2), pcall(math.fmod, 1, 0)) print(math.fmod(1, 0.0) ~= math.fmod(1, 0.0))
--> 1	-1	1	1.5	0	false	bad argument #2 to 'fmod' (zero)
--> true
print(math.modf(3.5)) print(math.modf(-3.5)) print(math.modf(5)) print(math.modf(1/0)) print(math.tointeger(3.0), math.tointeger(3.5), math.tointeger("8"), math.tointeger({}), math.ult(1, -1))
--> 3.0	0.5
--> -3.0	-0.5
--> 5	0.0
--> inf	0.0
--> 3	nil	8	nil	true
print(math.maxinteger, math.mininteger, math.maxinteger // 1 | 0)  --> 9223372036854775807	-9223372036854775808	9223372036854775807
math.randomseed(42) local a, b, c = math.random(100), math.random(), math.random(5, 6) math.randomseed(42) print(math.random(100) == a, math.random() == b, math.random(5, 6) == c, math.type(a), b >= 0 and b < 1)  --> true	true	true	integer	true
print(pcall(math.random, 0) , pcall(math.random, 2, 1)) print(math.type(math.random(0)), pcall(math.random, 1, 2, 3))  --> true	false	bad argument #2 to 'random' (interval is empty)
--> integer	false	wrong number of arguments
-- §6.1 Basic Functions
print(type(nil), type(1), type("s"), type({}), type(print), type(true), type(io.stdout), pcall(type))  --> nil	number	string	table	function	boolean	userdata	false	bad argument #1 to 'type' (value expected)
print(select("#"), select("#", nil), _VERSION, collectgarbage() == 0, type(collectgarbage("count")), collectgarbage("step") ~= nil)  --> 0	1	Lua 5.4	true	number	true
local names = {} for k in pairs(_G) do names[#names + 1] = k end table.sort(names) print(table.concat(names, " "))
--> _G _VERSION arg assert collectgarbage coroutine debug dofile error getmetatable io ipairs load loadfile math next os package pairs pcall print rawequal rawget rawlen rawset require select setmetatable string table tonumber tostring type utf8 warn xpcall
for _, l in ipairs { "string", "table", "math", "os", "io", "coroutine", "utf8" } do local n = {} for k in pairs(_G[l]) do n[#n + 1] = k end table.sort(n) print(l, table.concat(n, " ")) end
--> string	byte char dump find format gmatch gsub len lower match pack packsize rep reverse sub unpack upper
--> table	concat insert move pack remove sort unpack
--> math	abs acos asin atan ceil cos deg exp floor fmod huge log max maxinteger min mininteger modf pi rad random randomseed sin sqrt tan tointeger type ult
--> os	clock date difftime execute exit getenv remove rename setlocale time tmpname
--> io	close flush input lines open output popen read stderr stdin stdout tmpfile type write
--> coroutine	close create isyieldable resume running status wrap yield
--> utf8	char charpattern codepoint codes len offset
-- §6.9 Operating System Facilities
print(os.time{year = 2020, month = 1, day = 1, hour = 12} - os.time{year = 2020, month = 1, day = 1, hour = 0}, os.date("!%Y-%m-%d %H:%M:%S", 0), os.date("!%A %B %j %p %y", 86400 * 40))  --> 43200	1970-01-01 00:00:00	Tuesday February 041 AM 70
local d = os.date("!*t", 1e9 // 1 | 0) print(d.year, d.month, d.day, d.hour, d.min, d.sec, d.wday, d.yday, d.isdst)  --> 2001	9	9	1	46	40	1	252	false
print(os.date("%Y-%m-%d", os.time{year = 2024, month = 14, day = -3}), os.difftime(5, 3), os.getenv("NO_SUCH_VARIABLE_HERE"), type(os.clock()), math.type(os.time()))  --> 2025-01-28	2.0	nil	number	integer
print(pcall(os.date, "%Ez", 0)) print(pcall(os.time, {year = 2020})) print(os.remove("no/such/file"))  --> false	bad argument #1 to 'date' (invalid conversion specifier '%Ez')
--> false	field 'month' missing in date table
--> nil	no/such/file: No such file or directory	2
-- §6.8 Input and Output Facilities
local name = os.tmpname() local f = assert(io.open(name, "w")) print(io.type(f), io.type(5), f:write("line 1\n", 2, " ", 3.5, "\nlast") == f, f:close(), io.type(f))  --> file	nil	true	true	closed file
for l in io.lines(name) do io.write("[", l, "]") end print()  --> [line 1][2 3.5][last]
f = io.open(name) print(f:read("l"), f:read("n", "n"), f:read("L") == "\n", f:read("a"), f:read("a") == "", f:read("l"), f:read(0)) f:close()  --> line 1	2	true	last	true	nil	nil
f = io.open(name, "rb") print(f:seek("end"), f:seek("set", 5), f:read(1), f:seek(), f:read(100)) f:close()  --> 17	5	1	6	
--> 2 3.5
--> last
f = io.open(name, "a") f:write("!") f:close() f = io.open(name) print(#f:read("a")) for l in f:lines() do print(l) end f:close()  --> 18
print(pcall(f.read, f)) print(io.open("no/such/file")) print(pcall(io.lines, "no/such/file"))  --> false	attempt to use a closed file
--> nil	no/such/file: No such file or directory	2
--> false	no/such/file: No such file or directory
for a, b in io.lines(name, 1, "l") do io.write(a, "|", b or "nil", " ") end print()  --> l|ine 1 2| 3.5 l|ast! 
print(pcall(io.open, name, "zz")) print(os.rename(name, name .. ".x"), os.remove(name .. ".x"), io.open(name .. ".x") == nil)  --> false	bad argument #2 to 'open' (invalid mode)
--> true	true	true
io.output():write("via output\n") io.stdout:write("a", 1, 2.0, "\n") print(tostring(io.stdout):match("^file %(") ~= nil, io.output() == io.stdout)  --> via output
--> a12.0
--> true	true
-- §6.3 Modules
package.preload.mymod = function(n, extra) return {name = n, extra = extra} end print(require("mymod").name, require("mymod") == require("mymod"), package.loaded.mymod.extra, package.loaded.string == string)  --> mymod	true	:preload:	true
print((select(2, pcall(require, "no.such.module"))):match("^module 'no.such.module' not found:") ~= nil, package.config:sub(1, 1) == "/" or package.config:sub(1, 1) == "\\")  --> true	true
-- §6.4.2 alignment counts from the start of the data
do
  local x = string.pack("i4i4i4i4", 1, 2, 3, 4)
  print(string.unpack("!4 i4", x, 2), string.unpack("!4 i4", x, -4), string.unpack("!4 i4", x, -7), string.pack("!4 i1 i4", 1, 2) == "\1\0\0\0\2\0\0\0")  --> 2	4	4	true
end
-- §6.5 the iterator of utf8.codes, called by hand
do
  local f = utf8.codes("") print(f("", 2), f("", -1), f("", math.mininteger), pcall(utf8.codes, "\x80a"))
--> nil	nil	nil	false	bad argument #1 to 'codes' (invalid UTF-8 code)
  local g = utf8.codes("\u{e4}b") print(g("\u{e4}b", 0)) print(g("\u{e4}b", 1))
--> 1	228
--> 3	98
end
print(select("#", math.randomseed(42)), math.randomseed(7, 9))   --> 2	7	9
math.randomseed(math.randomseed(5)) local r = math.random(1000) math.randomseed(5) print(r == math.random(1000))   --> true
print(load("#abc"))   --> nil	[string "#abc"]:1: unexpected symbol near '#'
print(pcall(math.max))   --> false	bad argument #1 to 'max' (value expected)
print(io.stdout:setvbuf("no"), io.stdout:setvbuf("full", 1024), pcall(io.stdout.setvbuf, io.stdout, "some"))   --> true	true	false	bad argument #2 to 'setvbuf' (invalid option 'some')
print(load("x", "@" .. ("d/"):rep(40) .. "f.lua"))   --> nil	.../d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/d/f.lua:1: syntax error near <eof>
print(load("x", "=" .. ("n"):rep(70)) == nil, #select(2, load("x", "=" .. ("n"):rep(70))) - #":1: syntax error near <eof>")   --> true	59
local far = setmetatable({}, { __index = function(_, k) io.write(k, " ") end, __newindex = function(_, k) io.write(k, " ") error() end })
pcall(table.move, far, 0, math.maxinteger - 1, 1) pcall(table.move, far, math.mininteger, -2, -5) print()   --> 9223372036854775806 9223372036854775807 -2 9223372036854775801 
