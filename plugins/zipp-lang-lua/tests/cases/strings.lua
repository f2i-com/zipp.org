-- §6.4 String Manipulation
print(("abc"):upper(), ("ABC"):lower(), ("abc"):len(), ("abc"):reverse(), ("ab"):rep(3), ("ab"):rep(3, "-"), ("ab"):rep(0), ("ab"):rep(-1))
--> ABC	abc	3	cba	ababab	ab-ab-ab		
print(("hello"):sub(2, 3), ("hello"):sub(-3), ("hello"):sub(2), ("hello"):sub(-100, 2), ("hello"):sub(4, 100), ("hello"):sub(3, 2) == "", ("hello"):sub(0))
--> el	llo	ello	he	lo	true	hello
print(("hello"):byte(), ("hello"):byte(-1), ("hello"):byte(2, 4)) print(("hello"):byte(10)) print(string.char(72, 105), string.char() == "")
--> 104	111	101	108	108
--> 
--> Hi	true
print(pcall(string.char, 256))  --> false	bad argument #1 to 'char' (value out of range)
-- find
print(("hello world"):find("wor")) print(("hello world"):find("o", 6)) print(("hello"):find("xyz")) print(("hello"):find("")) print(("hello"):find("", 10))
--> 7	9
--> 8	8
--> nil
--> 1	0
--> nil
print(("a.b"):find(".", 1, true)) print(("a.b"):find("%.")) print(("a+b"):find("+", 1, true)) print(("hello"):find("l+")) print(("hello"):find("(l)(l)"))
--> 2	2
--> 2	2
--> 2	2
--> 3	4
--> 3	4	l	l
print(("hello"):find("()ll()")) print(("abc"):find("b", -2)) print(("abc"):find("^b")) print(("abc"):find("^b", 2)) print(("a\0b"):find("\0"))
--> 3	4	3	5
--> 2	2
--> nil
--> 2	2
--> 2	2
-- match: classes, sets, repetitions, captures, anchors
print(("key = value"):match("^(%w+)%s*=%s*(%w+)$")) print(("  trim  "):match("^%s*(.-)%s*$") .. "|") print(("2024-01-02"):match("(%d+)-(%d+)-(%d+)"))
--> key	value
--> trim|
--> 2024	01	02
print(("[[x]]"):match("%[%[(.*)%]%]"), ("a-b"):match("[%a-]+"), ("a]b"):match("[]]"), ("a^b"):match("[%^]"), ("x-y"):match("[a%-z]"), ("abc123"):match("[^%d]+"), ("été"):match("[\xc3]") == "\xc3")
--> x	a-b	]	^	-	abc	true
print(("aaa"):match("a-"), ("aaa"):match("a-$"), ("aaab"):match("a*b"), ("b"):match("a*b"), ("b"):match("a+b"), ("ab"):match("a?b"), ("color colour"):match("colou?r$"))
--> 	aaa	aaab	b	nil	ab	colour
print(("f(a(b)c)d"):match("%b()"), ("x = [[a]]"):match("%b[]"), ("THE (quick) fox"):find("%((%a+)%)")) print(("THE (quick) fox"):find("%f[%a]%a+%f[%A]"), ("word"):match("%f[%w]%w+"))
--> (a(b)c)	[[a]]	5	11	quick
--> 1	word
print(("hello hello"):match("(%w+) %1"), ("abab"):match("(ab)%1"), ("abcabd"):match("(ab)c%1"), ([["it's"]]):match([[(["'])(.-)%1]]))
--> hello	ab	ab	"	it's
print(("hello"):match(".", 3), ("hello"):match("^l", 3), ("hello"):match("()", 4), ("a\nb"):match("a.b") ~= nil, ("%d"):match("%%d"), ("a$"):match("a$"), ("a$b"):match("a$b"))
--> l	l	4	true	%d	nil	a$b
print(("x"):match("%x"), ("g"):match("%x"), ("_"):match("%p"), ("\t"):match("%c") == "\t", ("A"):match("%u"), ("A"):match("%l"), (" "):match("%g"), ("é"):match("%a"), ("a1"):match("%W"))
--> nil	nil	_	true	A	nil	nil	nil	nil
for _, p in ipairs { "(", "%", "[a", "(a", "a)", "%1", "[%", "%b", "%f" } do print((select(2, pcall(string.find, "aaa", p)))) end
--> unfinished capture
--> malformed pattern (ends with '%')
--> malformed pattern (missing ']')
--> unfinished capture
--> invalid pattern capture
--> invalid capture index %1
--> malformed pattern (missing ']')
--> malformed pattern (missing arguments to '%b')
--> missing '[' after '%f' in pattern
-- gmatch
for w in ("one two  three"):gmatch("%a+") do io.write(w, ";") end for k, v in ("a=1, b=2"):gmatch("(%w+)=(%w+)") do io.write(k, v, ";") end print()  --> one;two;three;a1;b2;
for p in ("abc"):gmatch("()") do io.write(p, " ") end for m in ("aXbX"):gmatch("(.-)X") do io.write(m, " ") end for m in ("ab"):gmatch("^a") do io.write("[", m, "]") end print()  --> 1 2 3 4 a b 
for a in ("abc"):gmatch("%a", 2) do io.write(a) end print()  --> bc
-- gsub
print(("hello world"):gsub("o", "0")) print(("hello world"):gsub("o", "0", 1)) print(("hello"):gsub("", "-")) print(("abc"):gsub("%w", "%0%0")) print(("abc"):gsub("(a)(b)", "%2%1"))
--> hell0 w0rld	2
--> hell0 world	1
--> -h-e-l-l-o-	6
--> aabbcc	3
--> bac	1
print(("$name is $age"):gsub("%$(%w+)", {name = "Bob", age = 42})) print(("abc"):gsub("%w", function(c) if c == "b" then return "[b]" end end)) print(("x"):gsub("x", "%%"))
--> Bob is 42	2
--> a[b]c	3
--> %	1
print(("hello world"):gsub("(%w+) (%w+)", "%2 %1")) print(("abc"):gsub(".", {a = 1, b = true and "B", c = false})) print(("a b c"):gsub(" ", "", 0)) print(("abc"):gsub("b*", "x"))
--> world hello	1
--> 1Bc	3
--> a b c	0
--> xaxcx	3
print(pcall(string.gsub, "abc", "b", "%2")) print(pcall(string.gsub, "abc", "b", "%x")) print(pcall(string.gsub, "abc", "b", function() return {} end)) print(pcall(string.gsub, "abc", "b"))
--> false	invalid capture index %2 in replacement string
--> false	invalid use of '%' in replacement string
--> false	invalid replacement value (a table)
--> false	bad argument #3 to 'gsub' (string/function/table expected, got no value)
print((("path/to/file.txt"):gsub("^.*/", "")), (("a,b,,c"):gsub(",", ";")), (("  x "):gsub("^%s+", "")), (("CamelCaseName"):gsub("(%u)", " %1")))
--> file.txt	a;b;;c	x 	 Camel Case Name
-- format
print(string.format("%d %5d|%-5d|%05d %+d %x %X %#x %o %c %i", 1, 42, 42, 42, 7, 255, 255, 255, 8, 65, 3.0))  --> 1    42|42   |00042 +7 ff FF 0xff 10 A 3
print(string.format("%.2f %8.3f|%-8.1f|%e %.3E %g %g %g %.3g %f", 3.14159, 2.5, 2.5, 12345.678, 0.00012, 1e20, 0.1, 100, 1234.5, 1/3))
--> 3.14    2.500|2.5     |1.234568e+04 1.200E-04 1e+20 0.1 100 1.23e+03 0.333333
print(string.format("%s %10s|%-10s|%.2s %s %s %s", "a", "b", "c", "defg", nil, true, 1.5), string.format("%%"), string.format("%5s%5s", 1, 2.0))
--> a          b|c         |de nil true 1.5	%	    1  2.0
print(string.format("%q", 'a "quoted"\n\\ \0 \r\t' .. "\0001"), string.format("%q %q %q", 1, 1.5, math.mininteger), string.format("%a", 1.0))
--> "a \"quoted\"\
--> \\ \0 \13\9\0001"	1 0x1.8p+0 0x8000000000000000	0x1p+0
print(string.format("%g %g %g %.0f %.0f %5.1f|", 1e15, 1e-5, 123456789, 0.5, 1.5, -0.05), string.format("%d", "10"), string.format("%.14g", 0.1), string.format("%i", -5))
--> 1e+15 1e-05 1.23457e+08 0 2  -0.1|	10	0.1	-5
print(string.format("%.20f", 0.1), string.format("%.3f", 2/3), string.format("%10.4f|", math.pi), string.format("%g", 0/0) == "nan" or "sign", string.format("%f %.1f", 1/0, -1/0))
--> 0.10000000000000000555	0.667	    3.1416|	true	inf -inf
print(string.format("%x", -1), string.format("%5.2s|", "abc"), string.format("% d", 5), string.format("%s", setmetatable({}, {__tostring = function() return "T!" end})))
--> ffffffffffffffff	   ab|	 5	T!
for _, a in ipairs { {"%d", 1.5}, {"%d", "x"}, {"%d"}, {"%y", 1}, {"%", 1}, {"%s"}, {"%.123d", 1}, {"%q", {}} } do print((select(2, pcall(string.format, table.unpack(a))))) end
--> bad argument #2 to 'format' (number has no integer representation)
--> bad argument #2 to 'format' (number expected, got string)
--> bad argument #2 to 'format' (no value)
--> invalid conversion '%y' to 'format'
--> invalid conversion '%' to 'format'
--> bad argument #2 to 'format' (no value)
--> invalid conversion '%.123d' to 'format'
--> bad argument #2 to 'format' (value has no literal form)
-- strings are numbers when they can be
print(("5"):rep("2"), ("x"):rep(2.0), ("abc"):sub("2"), #string.rep("ab", 1000), string.len(12.5), string.upper(1e15), string.sub(12345, 2, 3))  --> 55	xx	bc	2000	4	1E+15	23
print(tostring(12), tostring(-0.0), tostring("s"), tostring(nil), tostring(true), #tostring(print) > 10)  --> 12	-0.0	s	nil	true	true
-- a string's fields are the library's
string.shout = function(s) return s:upper() .. "!" end print(("hi"):shout(), ("x").upper == string.upper, #"abc" + 1, -"2" + 0)  --> HI!	true	4	-2
-- pack, unpack, packsize
print(string.pack("i4", 100):byte(1, -1)) print(string.unpack("i4", string.pack("i4", -2))) print(string.pack(">I2", 258):byte(1, -1)) print(string.unpack("<i2 >i2", "\1\2\1\2"))
--> 100	0	0	0
--> -2	5
--> 1	2
--> 513	258	5
print(string.unpack("z s1 B", string.pack("z s1 B", "abc", "de", 7))) print(string.packsize("i4 i8 !8 d"), string.unpack("d", string.pack("d", 1.5))) print(string.unpack("f", string.pack("f", 0.5)))
--> abc	de	7	9
--> 24	1.5	9
--> 0.5	5
print(string.unpack("j n", string.pack("j n", math.mininteger, 0.1))) print(pcall(string.pack, "i1", 200)) print(pcall(string.unpack, "i4", "abc"))
--> -9223372036854775808	0.1	17
--> false	bad argument #2 to 'pack' (integer overflow)
--> false	bad argument #2 to 'unpack' (data string too short)
-- §6.5 UTF-8
print(utf8.char(72, 228, 8364, 128512), utf8.len("häß€"), utf8.codepoint("hä", 1, -1)) print(utf8.offset("a€b", 3), utf8.offset("a€b", -1), utf8.len("\xff"))
--> Hä€😀	4	104	228
--> 5	5	nil	1
for p, c in utf8.codes("a€😀") do io.write(p, ":", c, " ") end print(utf8.charpattern == "[\0-\x7F\xC2-\xFD][\x80-\xBF]*") for ch in ("aé€"):gmatch(utf8.charpattern) do io.write(#ch, " ") end print()
--> 1:97 2:8364 5:128512 true
--> 1 2 3 
print(pcall(function() for _ in utf8.codes("a\xffb") do end end)) print(pcall(utf8.codepoint, "\xff"))  --> false	strings.lua:135: invalid UTF-8 code
--> false	invalid UTF-8 code
print(("a\0b"):find("%z"), ("\0\0a"):match("%z*()"), (("a\0b"):gsub("[%z]", "-")), (("a\0b"):gsub("%Z", "x")) == "x\0x")   --> 2	3	a-b	true
print(string.format("%u %5u|%-5u|", 3, 42, 7), string.format("%u", -1))   --> 3    42|7    |	18446744073709551615
print(pcall(string.format, "%5s", "a\0"))   --> false	bad argument #2 to 'format' (string contains zeros)
print(string.format("%s", "a\0") == "a\0", pcall(tostring, setmetatable({}, { __tostring = function() return {} end })))   --> true	false	'__tostring' must return a string
print(pcall(string.sub, "a", 2.0 ^ 100))   --> false	bad argument #2 to 'sub' (number has no integer representation)
print(pcall(string.format, "%F", 1), pcall(string.format, "%" .. ("1"):rep(40) .. "d", 1))   --> false	false	invalid format (too long)
