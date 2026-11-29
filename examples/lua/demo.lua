-- ZIPP Modular Plugin Demo: Lua running directly on ZIPP's VM + native JIT!
local function fib(n)
    if n <= 1 then return n end
    return fib(n - 1) + fib(n - 2)
end

local items = {10, 20, 30, 40}
table.insert(items, 50)
local sum = 0
for i, v in ipairs(items) do
    sum = sum + v
end

local greet = function(who)
    return "Hello, " .. string.upper(who) .. "!"
end

print(greet("zipp modular vm"))
print("fib(20) =", fib(20))
print("table len =", #items, "sum =", sum)
print("concat =", table.concat(items, "-"))
