"""Compare Leaf releases in a 130x42 Linux pseudo-terminal, from the repo root.

python3 .github/bench.py ./before ./after --runs 5 --json measurements.json
Use --stress to include the 1 GiB log. Allow 4 GiB of RAM for older Leaf builds.
Each sample uses a new process and home. File caches are not flushed.
Diff keys wait for the line-number footer, not an unrelated idle repaint.
The missing search waits for the result rather than a progress frame.
For board export, first_ms measures the whole command instead of a frame.
"""

import argparse
import contextlib
import errno
import fcntl
import hashlib
import json
import os
import re
import select
import shutil
import signal
import struct
import subprocess
import tempfile
import termios
import zlib
from pathlib import Path
from statistics import median
from time import monotonic, sleep


def fixtures(folder, stress):
    def repeat(name, line, count):
        path = folder / name
        with path.open("wb") as out:
            block = line * 1000
            for _ in range(count // 1000):
                out.write(block)
            out.write(line * (count % 1000))
        return path

    article = repeat("article.md", b"Leaf is a terminal reader for books and articles.\n\n", 30)
    book = repeat(
        "reading.md",
        b"Read the whole source, check each line, and search for results in this paragraph.\n\n",
        30_000,
    )
    log = b"2026-10-20T12:34:56Z INFO api GET /v1/posts 200 OK in 123 ms request=00112233\n"
    source = repeat("source.rs", b"fn uptime() -> u64 { let elapsed = 20; elapsed + 1 }\n", 100_000)
    sheet = repeat("records.csv", b"London,09/10/2026,201,active,weekly\n", 100_000)
    database = shutil.copyfile("examples/bookshop.db", folder / "bookshop.db")
    icon = folder / "shapes.svg"
    icon.write_text(
        '<svg xmlns="http://www.w3.org/2000/svg" width="180" height="140">'
        '<rect width="120" height="90" fill="#144cba" opacity="0.5"/>'
        '<circle cy="75" cx="95" r="40" fill="orange"/></svg>'
    )
    board = folder / "drawing.excalidraw"
    board.write_text(
        """{"type":"excalidraw","version":2,"elements":[
        {"id":"box","type":"rectangle","x":15,"y":15,"width":880,"height":460,
         "strokeColor":"#222222","backgroundColor":"#e4f4fa","fillStyle":"solid","seed":12},
        {"id":"blue","type":"ellipse","x":30,"y":70,"width":231,"height":280,
         "strokeColor":"#1847ac","backgroundColor":"#90b1ce","fillStyle":"solid","seed":5},
        {"id":"label","type":"text","text":"Leaf  123","fontSize":35,"fontFamily":2,
         "x":76,"y":145,"width":114,"height":66,"strokeColor":"#000000"}
        ]}"""
    )
    patch = folder / "import.patch"
    with patch.open("w") as out:
        out.write(
            "diff --git a/model.rs b/model.rs\nnew file mode 100644\n--- /dev/null\n+++ b/model.rs\n@@ -0,0 +1,500000 @@\n"
        )
        for i in range(500_000):
            out.write(f"+pub const VALUE_{i:06} : u32 = {i % 1000};\n")
    paired = folder / "paired.patch"
    with paired.open("w") as out:
        out.write(
            "diff --git a/data.csv b/data.csv\n--- a/data.csv\n+++ b/data.csv\n@@ -1,250000 +1,250000 @@\n"
        )
        for sign, status in [("-", "inactive"), ("+", "active")]:
            for i in range(250_000):
                out.write(f"{sign}account,{i:06},{status}\n")
    picture = folder / "chart.png"
    with picture.open("wb") as out:

        def chunk(name, data):
            out.write(
                struct.pack(">I", len(data))
                + name
                + data
                + struct.pack(">I", zlib.crc32(name + data))
            )

        out.write(b"\x89PNG\r\n\x1a\n")
        chunk(b"IHDR", struct.pack(">IIBBBBB", 4096, 3072, 8, 6, 0, 0, 0))
        encoder = zlib.compressobj(1)
        for y in range(3072):
            row = bytes([y % 256, (y // 10) % 256, 110, 255]) * 4096
            if data := encoder.compress(b"\0" + row):
                chunk(b"IDAT", data)
        chunk(b"IDAT", encoder.flush())
        chunk(b"IEND", b"")

    navigation = [b"G"] + [b"k", b"j"] * 10
    cases = {
        "article": {"args": [article]},
        "code": {"args": ["examples/code.md"]},
        "epub": {"args": ["examples/sample.epub"]},
        "workbook": {"args": ["examples/budget.xlsx"]},
        "sqlite": {"args": [database]},
        "log": {"args": [repeat("server.log", log, 4_000_000)]},
        "js": {"args": [repeat("bundle.js", b"const result = (x) => x + 1; ", 200_000)]},
        "png": {"args": [picture]},
        "svg": {"args": [icon]},
        "board": {"args": ["board", board, "--export", folder / "export.png"]},
        "source": {"args": [source]},
        "markdown": {"args": [book]},
        "find": {"args": [source], "keys": [b"fno_such_symbol\r"]},
        "scroll": {"args": [book], "keys": [b"fthe\r", *navigation]},
        "diff": {"args": ["diff", "--patch", patch], "keys": navigation},
        "inline": {"args": ["diff", "--inline", "--patch", patch], "keys": navigation},
        "paired": {"args": ["diff", "--patch", paired], "keys": navigation},
        "sheet": {"args": [sheet], "keys": [b"j"] + [b"eX\r"] * 10 + [b"u"] * 10},
        "theme": {"args": [article], "theme": True},
        "idle_diff": {"args": ["diff", "--patch", patch], "idle": 2},
    }
    if stress:
        cases["large_log"] = {"args": [repeat("large.log", log, 14_000_000)]}
    return cases


QUERY = re.compile(rb"\x1b\]((?:4;\d+)|11|12);\?\x1b\\|\x1b\[\?996n|\x1b\[0?c|\x1b\[5n|\x1b\[16t")


def respond(fd, request, theme):
    """Answer device attributes, cell size, status and optional OSC color probes."""
    reply = bytearray()
    for match in QUERY.finditer(request):
        if code := match.group(1):
            if theme:
                rgb = b"1010/1111/1212" if code == b"11" else b"eeee/cccc/bbbb"
                reply += b"\x1b]" + code + b";rgb:" + rgb + b"\x1b\\"
        elif match.group().endswith(b"996n"):
            if theme:
                reply += b"\x1b[?997;1n"
        elif match.group().endswith(b"5n"):
            reply += b"\x1b[0n"
        elif match.group().endswith(b"16t"):
            reply += b"\x1b[6;16;8t"
        else:
            if theme:
                sleep(0.005)
            reply += b"\x1b[?62;22c"
    if reply:
        os.write(fd, reply)


def export_png(binary, args, env):
    output = args[-1]
    output.unlink(missing_ok=True)
    start = monotonic()
    with subprocess.Popen([binary, *args], env=env, stdout=subprocess.DEVNULL) as child:
        _, status, usage = os.wait4(child.pid, 0)
        elapsed = monotonic() - start
        child.returncode = os.waitstatus_to_exitcode(status)
        if child.returncode:
            raise RuntimeError(f"board export exited with {child.returncode}")
    return {
        "first_ms": 1000 * elapsed,
        "keys_ms": 0,
        "cpu_ms": 1000 * (usage.ru_utime + usage.ru_stime),
        "rss_mib": usage.ru_maxrss / 1024,
        "frames": 0,
        "png_sha": hashlib.sha256(output.read_bytes()).hexdigest()[:16],
    }


def run(binary, args, keys=(), theme=False, idle=0):
    grid = args[0] == "diff" or Path(args[0]).suffix in {".csv", ".xlsx", ".db"}
    marker = b"\x1b[?25l" if grid else b"\x1b[?2026l"
    with tempfile.TemporaryDirectory() as home:
        config = Path(home) / ".config/leaf"
        config.mkdir(parents=True)
        if not idle:
            (config / "config.toml").write_text("[diff]\nauto_refresh = false\n")
        env = {
            "PATH": os.environ["PATH"],
            "TERM": "xterm-256color",
            "HOME": home,
            "LC_ALL": "C.UTF-8",
            "XDG_DATA_HOME": home + "/.local/share",
        }
        if not theme:
            env["LEAF_THEME"] = "dark"
        if args[0] == "board":
            return export_png(binary, args, env)
        master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 42, 130, 1040, 672))
        start = monotonic()
        pid = os.fork()
        if not pid:
            os.close(master)
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            for fd in range(3):
                os.dup2(slave, fd)
            os.close(slave)
            os.execve(binary, [binary, *args], env)
        os.close(slave)

        pending = bytearray()
        output = bytearray()

        def read(timeout):
            if not select.select([master], [], [], timeout)[0]:
                raise TimeoutError(f"{args}: no response after {output[-200:]!r}")
            try:
                data = os.read(master, 65536)
            except OSError as err:
                if err.errno == errno.EIO:
                    return False
                raise
            output.extend(data)
            pending.extend(data)
            if any(end in pending for end in (b"\x1b[c", b"\x1b[0c", b"\x1b[5n")):
                respond(master, pending, theme)
                pending.clear()
            return bool(data)

        def frame(required=b""):
            offset = len(output)
            deadline = monotonic() + 60
            while True:
                at = output.find(required, offset)
                if at >= 0 and output.find(marker, at) >= 0:
                    return monotonic()
                left = deadline - monotonic()
                if left <= 0:
                    raise TimeoutError(f"{args}: no completed frame for {required!r}")
                if not read(left):
                    raise RuntimeError(f"{args}: early exit: {output[-250:]!r}")

        try:
            first = frame()
            key_time = 0
            for key in keys:
                required = b""
                if args[0] == "diff":
                    required = b"\x1b[42;"
                elif key == b"fno_such_symbol\r":
                    required = b"found"
                then = monotonic()
                os.write(master, key)
                key_time += frame(required) - then
            if idle:
                until = monotonic() + idle
                while select.select([master], [], [], max(0, until - monotonic()))[0]:
                    if not read(2) or monotonic() >= until:
                        break
            status = Path(f"/proc/{pid}/status").read_text()
            rss = int(re.search(r"VmHWM:\s+(\d+)", status)[1])
            drawn = re.search(rb"\x1b\[\d+;\d+H", output)
            if not drawn:
                raise RuntimeError(f"{args}: no screen content")
            digest = hashlib.sha256(output[drawn.start() :]).hexdigest()[:16]
            frames = output.count(marker)
            os.write(master, b"q")
            while read(10):
                pass
        except BaseException:
            with contextlib.suppress(ProcessLookupError):
                os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
            raise
        finally:
            os.close(master)
        _, status, usage = os.wait4(pid, 0)
        if status:
            raise RuntimeError(f"{args}: exit {status}: {output[-250:]!r}")
        return {
            "first_ms": 1000 * (first - start),
            "keys_ms": 1000 * key_time,
            "cpu_ms": 1000 * (usage.ru_utime + usage.ru_stime),
            "rss_mib": rss / 1024,
            "frames": frames,
            "ansi_sha": digest,
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries", nargs="+", type=Path)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--cases", help="comma-separated subset of workloads")
    parser.add_argument("--stress", action="store_true")
    parser.add_argument("--json", type=Path)
    options = parser.parse_args()
    if options.runs < 1:
        parser.error("--runs must be positive")
    binaries = [path.resolve(strict=True) for path in options.binaries]
    data = []
    with tempfile.TemporaryDirectory(prefix="leaf-bench-") as folder:
        cases = fixtures(Path(folder), options.stress)
        for name in options.cases.split(",") if options.cases else cases:
            if name not in cases:
                parser.error(f"choose from {', '.join(cases)}")
            for i in range(options.runs):
                for binary in binaries if i % 2 == 0 else reversed(binaries):
                    result = run(binary, **cases[name])
                    data.append(dict(case=name, binary=str(binary), run=i, **result))
            for binary in binaries:
                rows = [r for r in data if r["case"] == name and r["binary"] == str(binary)]
                values = {
                    key: round(median(r[key] for r in rows), 2)
                    for key in ("first_ms", "keys_ms", "cpu_ms", "rss_mib")
                }
                print(name, binary.name, values, flush=True)
            if options.json:
                options.json.write_text(json.dumps(data, indent=2) + "\n")


if __name__ == "__main__":
    main()
