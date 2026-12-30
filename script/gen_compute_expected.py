#!/usr/bin/env python3
"""Regenerate expected.txt for the compute samples from the real tools.

grep_test uses the system `grep`, regex_test Python's `re`, lz4_test the `lz4`
command line tool, and zlib_test Python's `zlib`. lz4_compress_test uses lz4() below,
and `lz4 -d` has to restore every frame. None of them uses Typhoon, so a wrong compiler cannot approve its own output.
"""

import re
import subprocess
import zlib
from pathlib import Path

SAMPLES = Path(__file__).resolve().parent.parent / "tests" / "correctness" / "samples"


def grep_text() -> str:
    """Same generator as make_text() in grep_test/main.ty."""
    seed = 42

    def rand(n: int) -> int:
        nonlocal seed
        seed = (seed * 1103515245 + 12345) % 2147483648
        return (seed >> 16) % n

    return "".join(
        "".join("abcde "[rand(6)] for _ in range(rand(40))) + "\n" for _ in range(400)
    )


def grep_expected() -> str:
    patterns = re.findall(r'grep\(out, text, "(.*)"\)', source("grep_test"))
    out = ""
    for pat in patterns:
        hits = subprocess.run(
            ["grep", "-nF", "--", pat], input=grep_text(), capture_output=True, text=True
        )
        assert hits.returncode in (0, 1), hits.stderr
        out += f"== {pat}\n{hits.stdout}"
    return out


def regex_expected() -> str:
    def strings(name: str) -> list[str]:
        body = re.search(rf"let {name} = \[(.*)\]\n", source("regex_test")).group(1)
        return [s.replace("\\\\", "\\") for s in re.findall(r'"([^"]*)"', body)]

    out = ""
    for pat in strings("patterns"):
        for text in strings("texts"):
            m = re.search(pat, text)
            out += f"{pat}\t{text}\t{f'{m.start()}-{m.end()}' if m else '-'}\n"
    return out


def decoder_expected(sample: str, decode) -> str:
    """`decode` returns the bytes, or None for input that must be rejected."""
    out = ""
    for name, data in re.findall(r'show\(out, "(.*)", "(.*)"\)', source(sample)):
        text = decode(bytes.fromhex(data))
        if text is None:
            out += f"{name} rejected\n"
            continue
        out += f"{name} {len(text)} {zlib.adler32(text)}\n"
        if len(text) < 1500:
            out += text.decode() + "\n"
    return out


def unlz4(data: bytes) -> bytes | None:
    run = subprocess.run(["lz4", "-dcq"], input=data, capture_output=True)
    return run.stdout if run.returncode == 0 else None


def lz4(data: bytes) -> bytes:
    """Same method as compress() in lz4_compress_test/main.ty."""

    def length(n: int) -> bytes:
        return b"" if n < 15 else b"\xff" * ((n - 15) // 255) + bytes([(n - 15) % 255])

    def sequence(literals: bytes, offset: int = 0, match: int = 4) -> bytes:
        run, extra = len(literals), match - 4
        out = bytes([min(run, 15) << 4 | min(extra, 15)]) + length(run) + literals
        return out + offset.to_bytes(2, "little") + length(extra) if offset else out

    def block(src: bytes) -> bytes:
        out, seen, anchor, p = b"", {}, 0, 0
        while p <= len(src) - 12:
            h = (int.from_bytes(src[p : p + 4], "little") * 40503 & 0xFFFFFFFF) >> 20
            q, seen[h], n = seen.get(h), p, 0
            if q is not None:
                while p + n < len(src) - 5 and src[q + n] == src[p + n]:
                    n += 1
            if n >= 4:
                out += sequence(src[anchor:p], p - q, n)
                anchor = p = p + n
            else:
                p += 1
        return out + sequence(src[anchor:])

    frame = bytes.fromhex("04224d18604082")
    for i in range(0, len(data), 65536):
        raw = data[i : i + 65536]
        packed = block(raw)
        if len(packed) < len(raw):
            frame += len(packed).to_bytes(4, "little") + packed
        else:
            frame += (len(raw) | 1 << 31).to_bytes(4, "little") + raw
    return frame + bytes(4)


def lz4_compress_expected() -> str:
    alphabet = re.search(r'let alphabet = "(.*)"', source("lz4_compress_test")).group(1)

    def noise(size: int, letters: int) -> str:
        seed, text = 42, ""
        for _ in range(size):
            seed = (seed * 1103515245 + 12345) % 2147483648
            text += alphabet[(seed >> 16) % letters]
        return text

    names = {"noise": noise, "repeat": lambda part, times: part * times}
    out = ""
    for name, text in re.findall(r'show\(out, "(\w+)", (.*)\)\n', source("lz4_compress_test")):
        data = eval(text.replace(" as Int64", ""), names).encode()
        frame = lz4(data)
        assert unlz4(frame) == data, name
        out += f"{name} {len(data)} {len(frame)} {zlib.adler32(frame)}\n"
        if len(frame) < 400:
            out += frame.hex() + "\n"
    return out


def unzlib(data: bytes) -> bytes | None:
    try:
        return zlib.decompress(data)
    except zlib.error:
        return None


def source(sample: str) -> str:
    return (SAMPLES / sample / "main.ty").read_text()


for sample, expected in (
    ("grep_test", grep_expected()),
    ("regex_test", regex_expected()),
    ("lz4_test", decoder_expected("lz4_test", unlz4)),
    ("lz4_compress_test", lz4_compress_expected()),
    ("zlib_test", decoder_expected("zlib_test", unzlib)),
):
    (SAMPLES / sample / "expected.txt").write_text(expected)
