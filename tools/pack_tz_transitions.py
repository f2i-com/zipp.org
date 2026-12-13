"""Lossless block encoding of the tz transitions, used by gen_tzdata.py (no external dependencies).

The transitions of all zones form one list, read in blocks of 32: a lookup
decodes at most one block. A transition is an instant (seconds since the epoch)
and the UTC offset in force after it, and the instant is stored as a day and a
time of day, because a zone's changes fall on a few times of day (02:00 local,
01:00 UTC, ...) whose days are a few months apart:

- TRANS_BLOCK_DAY, TRANS_BLOCK_TOD: the first transition of each block, as a
  day (floor(t / 86400)) and an index into TRANS_TOD. They are also what a
  search bisects before it reads one block.
- TRANS_TOD: every distinct UTC time of day (seconds), most frequent first.
- TRANS_BYTES: when summer and winter alternate, the time of day is the
  same as two transitions back. Store just the day step (0..254) then.
  Otherwise 255 introduces a signed zigzag varint day step and an unsigned
  varint TRANS_TOD index. This covers longer gaps and steps back across
  zone boundaries. Each block starts with both times set to the first.
- TRANS_BLOCK_LEN: the bytes of each block's later transitions in TRANS_BYTES,
  whose running sums (tzdb.rs takes them once) are where each block starts.
- TRANS_OFFSET: one byte per transition, its offset's index in TRANS_PALETTE
  (the distinct offsets, ascending), so an offset is read without decoding.
"""
from collections import Counter

BLOCK = 32
DAY = 86400


def _varint(data, n):
    while n >= 128:
        data.append((n & 127) | 128)
        n >>= 7
    data.append(n)


def encode_transitions(times, offsets):
    assert len(times) == len(offsets)
    palette = sorted(set(offsets))
    assert len(palette) <= 256, "widen TRANS_OFFSET before updating tzdb"
    pindex = {v: i for i, v in enumerate(palette)}
    tods = [t for t, _ in sorted(Counter(t % DAY for t in times).items(), key=lambda kv: (-kv[1], kv[0]))]
    tindex = {v: i for i, v in enumerate(tods)}
    assert len(tods) <= 65535
    data, block_day, block_tod, block_pos = [], [], [], []
    for i, time in enumerate(times):
        k = i % BLOCK
        if k == 0:
            block_day.append(time // DAY)
            block_tod.append(tindex[time % DAY])
            block_pos.append(len(data))
            continue
        days = time // DAY - times[i - 1] // DAY
        tod = time % DAY
        if 0 <= days < 255 and tod == times[i - min(k, 2)] % DAY:
            data.append(days)
        else:
            data.append(255)
            _varint(data, days * 2 if days >= 0 else -days * 2 - 1)
            _varint(data, tindex[tod])
    assert len(data) <= 65535, "widen the block positions in tzdb.rs before updating tzdb"
    block_len = [end - start for start, end in zip(block_pos, block_pos[1:] + [len(data)])]
    assert all(n < 256 for n in block_len), "widen TRANS_BLOCK_LEN before updating tzdb"
    assert all(-(2**31) <= d < 2**31 for d in block_day)
    offset_index = [pindex[o] for o in offsets]
    assert decode_transitions(block_day, block_tod, block_len, tods, data, len(times)) == list(times)
    return block_day, block_tod, block_len, tods, palette, offset_index, data


def _read_varint(data, pos):
    n, shift = 0, 0
    while True:
        c = data[pos]
        pos += 1
        n |= (c & 127) << shift
        if c < 128:
            return n, pos
        shift += 7


def decode_transitions(block_day, block_tod, block_len, tods, data, count):
    """The instants back from the encoded form, as tzdb.rs reads them."""
    block_pos = [sum(block_len[:i]) for i in range(len(block_len))]
    out = []
    for block in range((count + BLOCK - 1) // BLOCK):
        pos, day = block_pos[block], block_day[block]
        tod = two_back = tods[block_tod[block]]
        out.append(day * DAY + tod)
        for _ in range(1, min(BLOCK, count - block * BLOCK)):
            b = data[pos]
            pos += 1
            if b < 255:
                day += b
                tod, two_back = two_back, tod
            else:
                n, pos = _read_varint(data, pos)
                day += (n >> 1) ^ -(n & 1)
                index, pos = _read_varint(data, pos)
                tod, two_back = tods[index], tod
            out.append(day * DAY + tod)
    return out


def emit_packed_transitions(append, times, offsets):
    arrays = zip(
        ("TRANS_BLOCK_DAY", "TRANS_BLOCK_TOD", "TRANS_BLOCK_LEN", "TRANS_TOD", "TRANS_PALETTE",
         "TRANS_OFFSET", "TRANS_BYTES"),
        ("i32", "u16", "u8", "u32", "i32", "u8", "u8"),
        encode_transitions(times, offsets),
    )
    append("// Blocks of 32 transitions: each block's first instant as a day and a time")
    append("// of day, the rest as day steps and times of day (see tzdb.rs and")
    append("// tools/pack_tz_transitions.py); one offset index per transition.")
    for name, ty, values in arrays:
        append(f"pub(crate) static {name}: &[{ty}] = &[")
        for i in range(0, len(values), 24):
            append("    " + " ".join(f"{n}," for n in values[i:i+24]))
        append("];")
    append("")
