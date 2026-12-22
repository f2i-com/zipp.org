-- §3.1 Lexical conventions
print("a\tb\\n\"\'")          --> a	b\n"'
print('\65\066\x43\u{44}', #"\z
       abc", "x\
y")
--> ABCD	3	x
--> y
print(#"\u{7FF}", #"\u{FFFF}", #"\u{10FFFF}", #"\u{7FFFFFFF}")  --> 2	3	4	6
print([[
first newline dropped]], [==[a]]b]=]c]==])     --> first newline dropped	a]]b]=]c
print(#[[

x]])                             --> 2
--[[ a long
comment ]] print("after")        --> after
--[==[ ]] ]=] still ]==] print("level")  --> level
---[[ not a long comment
print("line")                    --> line
--]]
print(0xff, 0XA, 0x.8p1, 0xA.8, 0x1p-2, 0x1P+4)  --> 255	10	1.0	10.5	0.25	16.0
print(3, 3., .5, 3e2, 3E-2, 314.16e-2, 0.31416E1)  --> 3	3.0	0.5	300.0	0.03	3.1416	3.1416
print(0xffffffffffffffff, 0x1ffffffffffffffff, 9223372036854775807, 9223372036854775808)
--> -1	-1	9223372036854775807	9.2233720368548e+18
local a <const>, b = 1, 2; print(a, b);;;  --> 1	2
local and1, end_, _x, x1 = 1, 2, 3, 4 print(and1 + end_ + _x + x1)  --> 10
-- names JavaScript gives a meaning
local class, new, var, this, null, let, yield, await, arguments, eval, typeof, undefined, NaN, static =
  1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14
print(class, new, var, this, null, let, yield, await, arguments, eval, typeof, undefined, NaN, static)
--> 1	2	3	4	5	6	7	8	9	10	11	12	13	14
delete, void, switch, Object, Infinity, globalThis = 1, 2, 3, 4, 5, 6
print(delete, void, switch, Object, Infinity, globalThis)  --> 1	2	3	4	5	6
print(Array, Math, console, undefinedname)  --> nil	nil	nil	nil
local t = {class = 1, ["for"] = 2, ["a b"] = 3, [""] = 4, ["0"] = 5}
print(t.class, t["for"], t["a b"], t[""], t["0"], t[0])  --> 1	2	3	4	5	nil
print("caf\xc3\xa9", #"é", ("é"):byte(1, -1))  --> café	2	195	169
print(1--[[x]]+--[[y]]2)         --> 3
print(a.."x"..1 .."y", 2^-1, - -3, not not nil)  --> 1x1y	0.5	3	false
for _, s in ipairs { "x = = 1", "x = 'abc", "x = \"a\nb\"", "x = [[abc", "x = 3x", "x = 0x", "x = '\\q'", "x = '\\300'",
  "x = '\\u{110000000}'", "for", "x = }", "local function end", "goto nowhere", "break", "return return",
  "local x <const> = 1; x = 2", "local x <foo> = 1", "::a:: ::a::", "x = 1 y", "f(", "x = @", "print(...) function f() return ... end",
  "do goto l1; local a; ::l1:: a = 1 end", "if x then", "(a) = 1 b", "a.b:c = 1", "x, y() = 1", "--[[ open" } do
  print((select(2, load(s, "=in"))))
end
--> in:1: unexpected symbol near '='
--> in:1: unfinished string near <eof>
--> in:1: unfinished string near '"a'
--> in:1: unfinished long string (starting at line 1) near <eof>
--> in:1: malformed number near '3x'
--> in:1: malformed number near '0x'
--> in:1: invalid escape sequence near ''\q'
--> in:1: decimal escape too large near ''\300''
--> in:1: UTF-8 value too large near ''\u{110000000'
--> in:1: <name> expected near <eof>
--> in:1: unexpected symbol near '}'
--> in:1: <name> expected near 'end'
--> in:1: no visible label 'nowhere' for <goto> at line 1
--> in:1: break outside a loop at line 1
--> in:1: unexpected symbol near 'return'
--> in:1: attempt to assign to const variable 'x'
--> in:1: unknown attribute 'foo'
--> in:1: label 'a' already defined on line 1
--> in:1: syntax error near <eof>
--> in:1: unexpected symbol near <eof>
--> in:1: unexpected symbol near '@'
--> in:1: cannot use '...' outside a vararg function near '...'
--> in:1: <goto l1> at line 1 jumps into the scope of local 'a'
--> in:1: 'end' expected near <eof>
--> in:1: syntax error near '='
--> in:1: function arguments expected near '='
--> in:1: syntax error near '='
--> in:1: unfinished long comment (starting at line 1) near <eof>
