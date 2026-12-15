import bisect


def exercise():
    for keys in (
        ["z", "abc", "a", "", "abc", "é", "abcdefgh"],
        ["z", "abc", "a", "", "abc", "a\0", "abcdefghi"],
        [3, -7, 4, 0, 4, -7, -1000],
        [3, -7, 4, False, 4.0, -7, 2 ** 100],
    ):
        rows = [(i, key) for i, key in enumerate(keys)]
        print([r[0] for r in sorted(rows, key=lambda r: r[1])])
        rows.sort(key=lambda r: r[1], reverse=True)
        print([r[0] for r in rows])
    print(sorted([(0, 7), (1, -9), (2, 7)], key=lambda r: -r[1]))
    try:
        sorted([(0, 1), (1,), (2, 3)], key=lambda r: r[1])
    except IndexError:
        print("missing")
    for items in ([-4, 2, 2, 3, 6], [-4, 2.0, 2, 3, 6]):
        for x in (-5, 2, 3, 7):
            print(bisect.bisect_left(items, x), bisect.bisect_right(items, x))
            bisect.insort_left(items, x)
            bisect.insort_right(items, x)
        print(items)


exercise()
