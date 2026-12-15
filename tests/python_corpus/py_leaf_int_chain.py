# Wide integer intermediates, signed floor/remainder and non-integer fallback.
def wrap(x):
    return (x * 7000000007 + 19) % 65536


def signed(x):
    return (x * 9000000001 - 13) % -97


def divide(x):
    return (x * 50000019 + 55) // -19


def overflow(x):
    return (x * 69000000000001 * 69000000000003 + 1) % 103


def reuse(x, y):
    return x * 79 + 4 + y


def zero(x):
    return (x * 3 + 2) % 0


def exercise():
    acc = 0
    for i in range(-500, 500):
        x = i * 123456789
        acc += wrap(x) + signed(x) + divide(i) + overflow(x) + reuse(i, -i)
    print(acc)
    for v in (-2 ** 45, -1, 0, 1, 2 ** 45, 2 ** 160, 2.5, True):
        print(wrap(v), signed(v), divide(v))
    try:
        zero(5)
    except ZeroDivisionError:
        print("zero")


exercise()
