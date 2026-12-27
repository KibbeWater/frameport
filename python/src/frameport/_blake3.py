"""BLAKE3, which the standard library lacks. Only used to hash one short path."""

from __future__ import annotations

import struct

_IV = (
    0x6A09E667,
    0xBB67AE85,
    0x3C6EF372,
    0xA54FF53A,
    0x510E527F,
    0x9B05688C,
    0x1F83D9AB,
    0x5BE0CD19,
)
_PERMUTATION = (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)
_MIXES = (
    (0, 4, 8, 12),
    (1, 5, 9, 13),
    (2, 6, 10, 14),
    (3, 7, 11, 15),
    (0, 5, 10, 15),
    (1, 6, 11, 12),
    (2, 7, 8, 13),
    (3, 4, 9, 14),
)
_CHUNK = 1024
_BLOCK = 64
_CHUNK_START, _CHUNK_END, _PARENT, _ROOT = 1, 2, 4, 8


def _rotate(value: int, bits: int) -> int:
    return (value >> bits | value << (32 - bits)) & 0xFFFFFFFF


def _compress(
    chaining: tuple[int, ...], block: bytes, counter: int, length: int, flags: int
) -> tuple[int, ...]:
    words = struct.unpack("<16I", block.ljust(_BLOCK, b"\0"))
    v = [*chaining, *_IV[:4], counter & 0xFFFFFFFF, counter >> 32, length, flags]
    for _ in range(7):
        for i, (a, b, c, d) in enumerate(_MIXES):
            for word, r1, r2 in ((words[2 * i], 16, 12), (words[2 * i + 1], 8, 7)):
                v[a] = (v[a] + v[b] + word) & 0xFFFFFFFF
                v[d] = _rotate(v[d] ^ v[a], r1)
                v[c] = (v[c] + v[d]) & 0xFFFFFFFF
                v[b] = _rotate(v[b] ^ v[c], r2)
        words = tuple(words[i] for i in _PERMUTATION)
    return tuple(v[i] ^ v[i + 8] for i in range(8))


def _node(data: bytes, first_chunk: int, root: int) -> tuple[int, ...]:
    if len(data) <= _CHUNK:
        chaining: tuple[int, ...] = _IV
        last = max(len(data) - 1, 0) // _BLOCK * _BLOCK
        for start in range(0, last + 1, _BLOCK):
            block = data[start : start + _BLOCK]
            flags = _CHUNK_START if start == 0 else 0
            if start == last:
                flags |= _CHUNK_END | root
            chaining = _compress(chaining, block, first_chunk, len(block), flags)
        return chaining
    # The left subtree holds the largest power of two that leaves some data over.
    left = 1 << ((len(data) - 1) // _CHUNK).bit_length() - 1
    split = left * _CHUNK
    children = _node(data[:split], first_chunk, 0) + _node(data[split:], first_chunk + left, 0)
    return _compress(_IV, struct.pack("<16I", *children), 0, _BLOCK, _PARENT | root)


def hexdigest(data: bytes) -> str:
    return struct.pack("<8I", *_node(data, 0, _ROOT)).hex()
