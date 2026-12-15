# Snapshot holes, replacements, stable integer ranks, and nested string keys.
d = {("red", "z"): 2, ("blue", "a"): 1, ("red", ""): 1, ("red", "a"): 2}
del d[("blue", "a")]
d[("blue", "a")] = 2
d[("re" + "d", "a")] = 3
items = list(d.items())
values = list(d.values())
ranked = sorted(d.items(), key=lambda p: (-p[1], p[0]))
d.clear()
print(items, values)
print(ranked)
print(list(d.items()), list(d.values()))

rows = [("é", 1, 0), ("e", 1, 1), ("é", 1, 2), ("e", 2, 3), ("", 1, 4)]
for reverse in (False, True):
    print([r[2] for r in sorted(rows, key=lambda r: (r[1], r[0]), reverse=reverse)])

# Promote a homogeneous prefix to general keys on a different shape or type.
keys = [(2, ("a", "b")), (1, ("x", "b")), (2, ("a",)), (1, ("x", "a", "z"))]
print(sorted(keys, key=lambda x: (x[0], x[1])))
print(sorted([(2, "b"), (2, "c"), (2.0, "a")], key=lambda x: (x[0], x[1])))
try:
    sorted([(1, "x"), (1, "z"), (1, 2)], key=lambda x: (x[0], x[1]))
except TypeError:
    print("TypeError")

# Interleaved repeated tokens must still honour the current strip mask.
tokens = "aXb bYa aXb bYa".split()
for i in range(200):
    mask = ("a", "b", "ab")[i % 3]
    cleaned = [s.strip(mask) for s in tokens]
    if i >= 197:
        print(cleaned, [s.capitalize() for s in cleaned])

# Each direction can reuse the same character set, including both halves of
# the ASCII range. Alternate with empty masks and the Unicode fallback.
def strip_edges():
    tokens = ["\0?a@\x7f", "@@??", "", "@\xe9?", "?" + "x" * 32 + "@", "\xe9a\xe9"]
    for i in range(240):
        mask = ("\0?@\x7f", "", "?\xe9", "@")[i % 4]
        result = [(s.strip(mask), s.lstrip(mask), s.rstrip(mask)) for s in tokens]
        if i >= 236:
            print(ascii(result[:2]), [(len(a), len(b), len(c)) for a, b, c in result[2:]])


strip_edges()


# Short string pairs can be compared in packed form. Exercise a different
# last character at the limit, prefix ties, embedded NUL and fallback keys.
def pair_order(extra):
    labels = ["abcdefghb", "abcdefgh", "", "abcdefgha", "a\0a", "a", "a\x7f"]
    rows = [((a, b), i % 3, i) for i, (a, b) in enumerate(
        [(a, b) for a in labels + extra for b in labels + extra] * 2)]
    for reverse in (False, True):
        order = sorted(rows, key=lambda row: (-row[1], row[0]), reverse=reverse)
        print(sum((i + 1) * row[2] for i, row in enumerate(order)))


pair_order([])
pair_order(["abcdefghaa", "é", "a\0"])
