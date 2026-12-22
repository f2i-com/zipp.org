-- §3.4.1 Arithmetic, §3.4.2 Bitwise, §3.4.3 Conversions
print(7 + 2, 7 - 2, 7 * 2, 7 / 2, 7 // 2, 7 % 2, 7 ^ 2, -7)   --> 9	5	14	3.5	3	1	49.0	-7
print(7.0 + 2, 7 - 2.0, 6 / 2, 7.0 // 2, 7.5 % 2, 2^53)       --> 9.0	5.0	3.0	3.0	1.5	9.007199254741e+15
print(-7 // 2, 7 // -2, -7 // -2, -7 % 3, 7 % -3, -7 % -3)     --> -4	-4	3	2	-2	-1
print(-7.5 // 2, 7.5 // -2, -7.5 % 2, 7.5 % -2, -0.0, 0.0)     --> -4.0	-4.0	0.5	-0.5	-0.0	0.0
print(0 // 5, 0 % -5, -0 // 5, 0 * -5, -6 % 3, 6 % -3)         --> 0	0	0	0	0	0
print(1 // 0.0, -1 // 0.0, 1 % math.huge, -1 % math.huge, 1 % -math.huge)  --> inf	-inf	1.0	inf	-inf
print(pcall(function() return 1 // 0 end))   --> false	numbers.lua:8: attempt to divide by zero
print(pcall(function() return 1 % 0 end))    --> false	numbers.lua:9: attempt to perform 'n%0'
-- integers wrap around
print(math.maxinteger + 1 == math.mininteger, math.mininteger - 1 == math.maxinteger)  --> true	true
print(math.maxinteger * 2, math.mininteger * -1, -math.mininteger, math.mininteger // -1)
--> -2	-9223372036854775808	-9223372036854775808	-9223372036854775808
print(math.mininteger % -1, math.maxinteger // 2, math.maxinteger % 10, math.maxinteger - math.maxinteger)
--> 0	4611686018427387903	7	0
print(9007199254740991 + 1, 9007199254740992 + 1, 9007199254740993 - 2, 9007199254740993 * 1)
--> 9007199254740992	9007199254740993	9007199254740991	9007199254740993
print(3037000500 * 3037000500, 4294967296 * 4294967296, 4294967295 * 4294967297)
--> -9223372036709301616	0	-1
print(1 << 62, 1 << 63, 1 << 64, 1 << -1, -1 >> 1, -1 >> 63, -1 << 63, 2 >> -3)
--> 4611686018427387904	-9223372036854775808	0	0	9223372036854775807	1	-9223372036854775808	16
print(5 & 3, 5 | 3, 5 ~ 3, ~5, ~0, 0xF0 & 0x3C, -1 & 0xFFFFFFFF, -2 | 1, -1 ~ 5)
--> 1	7	6	-6	-1	48	4294967295	-1	-6
print(0xFFFFFFFF & 0x1FFFFFFFF, 0x100000000 | 1, 0x123456789AB ~ 0xFFF, ~0x100000000, 0xFFFFFFFF << 8, 0x1FF00000000 >> 32)
--> 4294967295	4294967297	1250999895636	-4294967297	1099511627520	511
print(3.0 & 1, "7" + 3, 2^40 | 0, "0x10" + 0, "1e1" + 0, " 10 " * 1, "10" // "3", -"2", -"0x1p4")
--> 1	10	1099511627776	16	10.0	10	3	-2	-16.0
print(1e308 * 10, -1e308 * 10, 2^1023 * 2, 5e-324 / 2)   --> inf	-inf	inf	0.0
-- comparison across the two kinds is exact
print(1 == 1.0, 1 < 1.5, 2^53 == 2^53 + 1, 9007199254740993 == 2^53, 9007199254740993 > 2^53)
--> true	true	true	false	true
print(math.maxinteger < 2^63, math.maxinteger + 0.0 == 2^63, math.maxinteger == 2^63, math.mininteger == -2^63)
--> true	true	false	true
print(0.0 == -0.0, 1/0.0 == 1/-0.0, 0/0 == 0/0, 0/0 ~= 0/0)  --> true	false	false	true
-- text
print(1e15, 1e14, 123456.789, 1e-5, 0.0001, 100000000000000, 1e100, 2^63, -1.5e-10)
--> 1e+15	1e+14	123456.789	1e-05	0.0001	100000000000000	1e+100	9.2233720368548e+18	-1.5e-10
print(3.14159265358979, 0.1 + 0.2, 1/3, 100/3, 12345678901234.5, 1e14/3)
--> 3.1415926535898	0.3	0.33333333333333	33.333333333333	12345678901234.0	33333333333333.0
print(1 .. "", 1.0 .. "", -0.0 .. "", 2^31 .. "|" .. 10 // 1)  --> 1	1.0	-0.0	2147483648.0|10
print(math.type(1), math.type(1.0), math.type("1"), math.type(2^31 | 0))  --> integer	float	nil	integer
print(tonumber("10"), tonumber("10."), tonumber(".5"), tonumber("0x"), tonumber("1e"), tonumber("1 2"), tonumber("inf"), tonumber("nan"))
--> 10	10.0	0.5	nil	nil	nil	nil	nil
print(tonumber("  0x1F  "), tonumber("-0x10"), tonumber("- 1"), tonumber("+7"), tonumber("0x1.8p1"), tonumber("9223372036854775808"))
--> 31	-16	nil	7	3.0	9.2233720368548e+18
print(tonumber("z", 36), tonumber("-ff", 16), tonumber("8", 8), tonumber("1010", 2), tonumber("7fffffffffffffff", 16))
--> 35	-255	nil	10	9223372036854775807
print(10 == "10", "abc" < "abd", "Z" < "a", "" < "a", "a" < "ab", "10" < "9")  --> false	true	true	true	true	true
print(2^2^3, -2^2, 2^-1, (2^2)^3, -3 % 5, -(3 % 5), 1 .. 2 == "12", 1 + 2 < 4)
--> 256.0	-4.0	0.5	64.0	2	-3	true	true
print(5 // 0.3, 5.3 % 0.5 < 0.31, 1e15 + 0.5, 2^53 // 1, 7 // 1.0)  --> 16.0	true	1e+15	9.007199254741e+15	7.0
local x = 5 x = x / 5 print(x, x * 3, x + 1, x == 1, 3 | x)   --> 1.0	3.0	2.0	true	3
for _, f in ipairs { function() return 1.5 & 1 end, function() return "a" | 1 end, function() return 2^70 | 0 end,
  function() return {} & 1 end, function() return "1.5" | 0 end, function() return 1 << nil end } do
  print((select(2, pcall(f))))
end
--> numbers.lua:53: number has no integer representation
--> numbers.lua:53: attempt to perform bitwise operation on a string value (constant 'a')
--> numbers.lua:53: number has no integer representation
--> numbers.lua:54: attempt to perform bitwise operation on a table value
--> numbers.lua:54: attempt to perform bitwise operation on a string value (constant '1.5')
--> numbers.lua:54: attempt to perform bitwise operation on a nil value
-- the same operations when they run often
local function hot(n)
  local a, b, c, d = 0, 0.0, 1, 1
  for i = 1, n do
    a = a + i * 3 - i // 2
    b = b + i / 4
    c = c * 3 + 1
    d = (d * 1103515245 + 12345) & 0x7fffffff
  end
  return a, b, c, d
end
print(hot(10))      --> 140	13.75	88573	267834847
print(hot(100000))  --> 12500150000	1250012500.0	3725597458245626049	72206433

-- the ends of the range that a double holds exactly, and of the doubles
local top = 9007199254740991
print(~top, ~-top, ~(top + 1), -top - 1, math.type(~top))  --> -9007199254740992	9007199254740990	-9007199254740993	-9007199254740992	integer
print(-5e-324 % 1e-10, 5e-324 % -1e-10, -1 % math.huge, 1 % -math.huge, 5.5 % math.huge)  --> 1e-10	-1e-10	inf	-inf	5.5
print(1e999, -1e999, -math.huge, -(1/0), 2^1024, -(2^1024), pcall(function(x) return x * -1e999 end, 2))  --> inf	-inf	-inf	-inf	inf	-inf	true	-inf
print(tonumber("+1Z", 36), tonumber(" +ff ", 16), tonumber("+-1", 10))   --> 71	255	nil
print(tonumber("0x3." .. ("0"):rep(1000)), tonumber("0xe03" .. ("0"):rep(1000) .. "p-4000"), 0x1p-1074 > 0)   --> 3.0	3587.0	true
