import os
import struct
from UnityPy.helpers.Tpk import get_typetree, generate_node

MASK = 0xFFFFFFFF
ROUND3 = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15]
SKIPPED_CLASSES = {114}
ARRAY_TYPES = {"Array", "TypelessData"}


def rotate(x, s):
    return ((x << s) | (x >> (32 - s))) & MASK


def md4(message):
    length = len(message) * 8
    message += b"\x80"
    message += b"\0" * ((56 - len(message)) % 64) + struct.pack("<Q", length)
    state = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476]
    for offset in range(0, len(message), 64):
        words = struct.unpack("<16I", message[offset : offset + 64])
        a, b, c, d = state
        for i in range(48):
            if i < 16:
                value = ((b & c) | (~b & d)) + words[i]
                shift = (3, 7, 11, 19)[i % 4]
            elif i < 32:
                j = i - 16
                value = ((b & c) | (b & d) | (c & d)) + words[(j % 4) * 4 + j // 4] + 0x5A827999
                shift = (3, 5, 9, 13)[i % 4]
            else:
                value = (b ^ c ^ d) + words[ROUND3[i - 32]] + 0x6ED9EBA1
                shift = (3, 9, 11, 15)[i % 4]
            a, b, c, d = d, rotate((a + value) & MASK, shift), b, c
        state = [(x + y) & MASK for x, y in zip(state, (a, b, c, d))]
    return struct.pack("<4I", *state)


def flatten(node):
    yield node
    for child in node.m_Children:
        yield from flatten(child)


def type_flags(node):
    return (node.m_TypeFlags or 0) | (1 if node.m_Type in ARRAY_TYPES else 0)


def type_hash(root):
    data = b"".join(
        n.m_Type.encode() + n.m_Name.encode() + struct.pack("<iiii", n.m_ByteSize, type_flags(n), n.m_Version, n.m_MetaFlag & 0x4000)
        for n in flatten(root)
    )
    return md4(data)[:8]


def version_key(v):
    return (v.major, v.minor, v.build, v.type, v.type_number)


def main():
    tpk = get_typetree()
    versions = sorted({version_key(v) for v in tpk.Versions})
    entries = []
    for class_id in sorted(tpk.ClassInformation):
        if class_id in SKIPPED_CLASSES:
            continue
        history = sorted(((version_key(v), info) for v, info in tpk.ClassInformation[class_id]), key=lambda item: item[0])
        ranges = []
        for i, (start, info) in enumerate(history):
            end = history[i + 1][0] if i + 1 < len(history) else None
            covered = [k for k, v in enumerate(versions) if v >= start and (end is None or v < end)]
            if info is None or info.ReleaseRootNode is None or not covered:
                continue
            digest = type_hash(generate_node(info))
            if ranges and ranges[-1][0] == digest and ranges[-1][2] + 1 == covered[0]:
                ranges[-1][2] = covered[-1]
            else:
                ranges.append([digest, covered[0], covered[-1]])
        entries.extend((class_id, *r) for r in ranges)
    out = struct.pack("<II", len(versions), len(entries))
    out += b"".join(struct.pack("<HBBBB", *v) for v in versions)
    out += b"".join(struct.pack("<i8sHH", class_id, digest, first, last) for class_id, digest, first, last in entries)
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src", "type_hashes.bin")
    with open(path, "wb") as f:
        f.write(out)
    print(f"{len(versions)} versions, {len(entries)} ranges, {len(out)} bytes")


if __name__ == "__main__":
    main()
