"""Makes the samples in this folder: `python make.py`.

Nobody has written a program for .lzh in decades, so this packs with every method that is
still common. NanaZip reads all of them but method 1, which it does not know.
"""

import struct
from pathlib import Path

HERE = Path(__file__).parent
NOTES = "".join(f"line {n} of a text that is easy to compress\r\n" for n in range(1200)).encode()
DOS_DATE = (2021 - 1980) << 25 | 3 << 21 | 4 << 16 | 5 << 11 | 6 << 5 | 8 >> 1
UNIX_DATE = 1614834368  # 2021-03-04 05:06:08 in UTC


class Bits:
    def __init__(self):
        self.text = []

    def put(self, value, count):
        if count:
            self.text.append(f"{value:0{count}b}")

    def bytes(self):
        text = "".join(self.text)
        text += "0" * (-len(text) % 8)
        return bytes(int(text[i : i + 8], 2) for i in range(0, len(text), 8))


def matches(data, window, longest):
    """Letters, and (length, distance) for what was there before."""
    last, at = {}, 0
    while at < len(data):
        old = last.get(data[at : at + 3], -1)
        length = 0
        if old >= 0 and at - old <= window:
            while length < longest and at + length < len(data) and data[old + length] == data[at + length]:
                length += 1
        step = length if length >= 3 else 1
        yield (length, at - old) if length >= 3 else data[at]
        for i in range(at, at + step):
            last[data[i : i + 3]] = i
        at += step


def codes(lengths):
    """The code for each symbol, shorter ones first."""
    result, code, before = {}, 0, 0
    for length, symbol in sorted((length, symbol) for symbol, length in enumerate(lengths) if length):
        code <<= length - before
        result[symbol] = (code, length)
        code, before = code + 1, length
    return result


def static(data, window_bits, places, place_bits):
    """Methods 4 to 7: blocks with their own codes."""
    # Codes of a fixed length would do, but some have to be longer.
    letters = [8] * 2 + [9] * 508
    distances = {14: [3] * 2 + [4] * 12, 16: [4] * 16, 17: [4] * 15 + [5] * 2}[places]
    letter_codes, distance_codes = codes(letters), codes(distances)
    items, bits = list(matches(data, 1 << window_bits, 256)), Bits()
    for start in range(0, len(items), 1000):
        block = items[start : start + 1000]
        bits.put(len(block), 16)
        # The codes for the lengths of the codes: only 8 and 9 occur, as 10 and 11.
        bits.put(12, 5)
        bits.put(0, 9)
        bits.put(3, 2)
        for symbol in range(6, 12):
            bits.put(symbol >= 10, 3)
        bits.put(510, 9)
        for length in letters:
            bits.put(length - 8, 1)
        bits.put(places, place_bits)
        for length in distances:
            bits.put(length, 3)
        for item in block:
            if isinstance(item, int):
                bits.put(*letter_codes[item])
                continue
            length, distance = item
            bits.put(*letter_codes[256 + length - 3])
            distance -= 1
            size = distance.bit_length()
            bits.put(*distance_codes[size])
            if size > 1:
                bits.put(distance - (1 << size - 1), size - 1)
    return bits.bytes()


def adaptive(data):
    """Method 1: a single code, which changes with every symbol."""
    symbols = 256 - 2 + 60
    table = symbols * 2 - 1
    root = table - 1
    freq, parent, son = [0] * (table + 1), [0] * (table + symbols), [0] * table
    for i in range(symbols):
        freq[i], son[i], parent[i + table] = 1, i + table, i
    i = 0
    for j in range(symbols, root + 1):
        freq[j], son[j] = freq[i] + freq[i + 1], i
        parent[i] = parent[i + 1] = j
        i += 2
    freq[table] = 0xFFFF
    upper = codes([3] + [4] * 3 + [5] * 8 + [6] * 12 + [7] * 24 + [8] * 16)
    bits = Bits()

    def put(symbol):
        text, node = "", parent[symbol + table]
        while node != root:
            text = str(node & 1) + text
            node = parent[node]
        bits.text.append(text)
        assert freq[root] < 0x8000, "it would have to start again"
        node = parent[symbol + table]
        while True:
            freq[node] += 1
            count, other = freq[node], node + 1
            if count > freq[other]:
                while count > freq[other + 1]:
                    other += 1
                freq[node], freq[other] = freq[other], count
                a, b = son[node], son[other]
                parent[a] = other
                if a < table:
                    parent[a + 1] = other
                son[other] = a
                parent[b] = node
                if b < table:
                    parent[b + 1] = node
                son[node] = b
                node = other
            node = parent[node]
            if node == 0:
                break

    for item in matches(data, 4096, 60):
        if isinstance(item, int):
            put(item)
        else:
            length, distance = item
            put(length + 253)
            bits.put(*upper[(distance - 1) >> 6])
            bits.put((distance - 1) & 63, 6)
    return bits.bytes()


def crc16(data):
    crc = 0
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = crc >> 1 ^ (0xA001 if crc & 1 else 0)
    return crc


def level_0(method, name, packed, data, attributes=0x20):
    name = name.replace(b"/", b"\\")
    rest = method + struct.pack("<IIIBBB", len(packed), len(data), DOS_DATE, attributes, 0, len(name))
    rest += name + struct.pack("<H", crc16(data))
    return bytes([len(rest), sum(rest) & 255]) + rest + packed


def extras(name, more=()):
    folder, _, name = name.rpartition(b"/")
    parts = list(more)
    if name:
        parts.append(b"\x01" + name)
    if folder:
        parts.append(b"\x02" + folder.replace(b"/", b"\xff") + b"\xff")
    return parts


def level_1(method, name, packed, data, attributes=0x20):
    parts = extras(name)
    chain = b"".join(
        part + struct.pack("<H", len(after) + 2 if after else 0) for part, after in zip(parts, parts[1:] + [b""])
    )
    rest = method + struct.pack("<IIIBBB", len(packed) + len(chain), len(data), DOS_DATE, attributes, 1, 0)
    rest += struct.pack("<HcH", crc16(data), b"M", len(parts[0]) + 2)
    return bytes([len(rest), sum(rest) & 255]) + rest + chain + packed


def level_2(method, name, packed, data, attributes=0x20):
    parts = extras(name, [b"\0\0\0"])
    chain = b"".join(
        part + struct.pack("<H", len(after) + 2 if after else 0) for part, after in zip(parts, parts[1:] + [b""])
    )
    rest = method + struct.pack("<IIIBB", len(packed), len(data), UNIX_DATE, attributes, 2)
    rest += struct.pack("<HcH", crc16(data), b"U", len(parts[0]) + 2) + chain
    header = struct.pack("<H", len(rest) + 2) + rest
    if len(header) % 256 == 0:
        header = struct.pack("<H", len(rest) + 3) + rest + b"\0"
    # The sum of the header is in its first part, and counts as zero in it.
    return header[:27] + struct.pack("<H", crc16(header)) + header[29:] + packed


PACKED = {
    "0": NOTES,
    "1": adaptive(NOTES),
    "4": static(NOTES, 12, 14, 4),
    "5": static(NOTES, 13, 14, 4),
    "6": static(NOTES, 15, 16, 5),
    "7": static(NOTES, 16, 17, 5),
}

for number, level in enumerate((level_0, level_1, level_2)):
    archive = level(b"-lhd-", b"empty/", b"", b"")
    archive += level(b"-lh0-", b"nothing", b"", b"")
    archive += level(b"-lh0-", b"k\x84se.txt", b"cheese", b"cheese", 0x21)
    for method, packed in PACKED.items():
        if method != "0" or number == 0:
            archive += level(f"-lh{method}-".encode(), f"a/b/{method}.txt".encode(), packed, NOTES)
    if number == 2:
        archive += level(b"-lhd-", b"a/link|b/5.txt", b"", b"")
    (HERE / f"level{number}.lzh").write_bytes(archive + b"\0")
