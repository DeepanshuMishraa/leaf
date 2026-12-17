#!/usr/bin/env python3
"""Download a YouTube video with yt-dlp and send Leaf its progress.

Leaf runs this with PATH=/usr/bin:/bin and no HOME, so it finds yt-dlp and
ffmpeg itself and gives yt-dlp a PATH and HOME of its own.
"""

import json
import os
import pwd
import re
import subprocess
import sys
import time
from argparse import ArgumentError, ArgumentParser

HOME = pwd.getpwuid(os.getuid()).pw_dir
SEARCH = ["/opt/homebrew/bin", "/usr/local/bin", os.path.join(HOME, ".local/bin"), "/usr/bin", "/bin"]
TIME = re.compile(r"\d+(:[0-5]?\d){0,2}(\.\d+)?")
PROGRESS = "LEAFPROGRESS "
TITLE = "LEAFTITLE "
SAVED = "LEAFSAVED "
BAR = 24
FRAME = 0.2


def send(**reply):
    print(json.dumps(reply), flush=True)


def usage():
    return ("Give a URL: `leaf ytdl --url https://youtu.be/ID [--start 4:20] [--end 4:43] "
            "[--format mp4|mp3]`. In Rex, run Leaf: Ytdl from the palette to be asked.")


def home(path):
    return os.path.join(HOME, path[2:]) if path == "~" or path.startswith("~/") else path


def parse(request):
    parser = ArgumentParser(add_help=False, exit_on_error=False)
    parser.add_argument("--url")
    parser.add_argument("--start", default="")
    parser.add_argument("--end", default="")
    parser.add_argument("--format", choices=("mp4", "mp3"))
    parser.add_argument("rest", nargs="*")
    try:
        args, unknown = parser.parse_known_args(request["args"])
    except (ArgumentError, SystemExit):
        return None, "Use `--format mp4` or `--format mp3`. " + usage()
    if unknown or len(args.rest) > 1 or (args.rest and args.url):
        return None, usage()
    url = (args.url or (args.rest[0] if args.rest else "")).strip()
    if not re.match(r"https?://\S+$", url):
        return None, usage()
    for label, value in (("start", args.start), ("end", args.end)):
        if value and not TIME.fullmatch(value.strip()):
            return None, f"Write the {label} time as seconds, m:ss or h:mm:ss, such as 4:20."
    settings = request["settings"]
    return {
        "url": url,
        "start": args.start.strip(),
        "end": args.end.strip(),
        "format": args.format or settings.get("format", "mp4"),
        "output": home(settings.get("output_dir") or "~/Downloads"),
        "yt_dlp": settings.get("yt_dlp", ""),
    }, None


def find_yt_dlp(configured):
    if configured:
        path = home(configured)
        return path if os.access(path, os.X_OK) else None
    for folder in SEARCH:
        path = os.path.join(folder, "yt-dlp")
        if os.access(path, os.X_OK):
            return path
    return None


def command(yt_dlp, job):
    template = (PROGRESS + "%(progress.downloaded_bytes)s|%(progress.total_bytes)s|"
                "%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s")
    args = [
        yt_dlp, "--newline", "--progress", "--no-simulate", "--no-colors",
        "--progress-template", "download:" + template,
        "--print", "before_dl:" + TITLE + "%(title)s",
        "--print", "after_move:" + SAVED + "%(filepath)s",
        "-o", os.path.join(job["output"], "%(title)s.%(ext)s"),
    ]
    if job["start"] or job["end"]:
        args += ["--download-sections", f"*{job['start'] or '0'}-{job['end'] or 'inf'}",
                 "--force-keyframes-at-cuts"]
    if job["format"] == "mp3":
        args += ["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "0"]
    else:
        args += ["-f", "bv*+ba/b", "-S", "res,fps", "--merge-output-format", "mp4"]
    return args + ["--", job["url"]]


def number(text):
    try:
        return float(text)
    except ValueError:
        return None


def size(n):
    for unit in ("B", "KiB", "MiB"):
        if n < 1024:
            return f"{int(n)} B" if unit == "B" else f"{n:.1f} {unit}"
        n /= 1024
    return f"{n:.2f} GiB"


def clock(seconds):
    seconds = int(seconds)
    if seconds >= 3600:
        return f"{seconds // 3600}:{seconds // 60 % 60:02}:{seconds % 60:02}"
    return f"{seconds // 60}:{seconds % 60:02}"


def short(path):
    return "~" + path[len(HOME):] if path == HOME or path.startswith(HOME + "/") else path


class Download:
    def __init__(self, job):
        self.job = job
        self.title = ""
        self.stage = "Starting yt-dlp"
        self.percent = None
        self.detail = ""
        self.part = 1
        self.saved = []
        self.errors = []
        self.sent = 0.0

    def header(self):
        clip = ""
        if self.job["start"] or self.job["end"]:
            clip = f" · {self.job['start'] or 'start'} to {self.job['end'] or 'end'}"
        return f"{self.job['format']}{clip} · saves to {short(self.job['output'])}"

    def snapshot(self):
        lines = [self.stage, self.title or self.job["url"], self.header(), ""]
        if self.percent is not None:
            filled = int(self.percent / 100 * BAR)
            lines.append("█" * filled + "░" * (BAR - filled) + f"  {self.percent:3.0f}%")
        if self.detail:
            lines.append(self.detail)
        return "\n".join(lines).rstrip()

    def show(self, force=False):
        now = time.monotonic()
        if not force and now - self.sent < FRAME:
            return
        self.sent = now
        if self.percent is None:
            send(text=self.snapshot())
        else:
            send(text=self.snapshot(), progress=max(0, min(100, int(self.percent))))

    def read(self, line):
        if line.startswith(PROGRESS):
            fields = (line[len(PROGRESS):].split("|") + [""] * 5)[:5]
            done, total, estimate, speed, eta = map(number, fields)
            total = total or estimate
            percent = done / total * 100 if done is not None and total else None
            if percent is not None and self.percent is not None and percent + 20 < self.percent:
                self.part += 1
            self.stage = "Downloading" + (f" part {self.part}" if self.part > 1 else "")
            self.percent = percent
            parts = []
            if done is not None:
                parts.append(size(done) + (f" of {size(total)}" if total else ""))
            if speed:
                parts.append(f"{size(speed)}/s")
            if eta is not None:
                parts.append(f"{clock(eta)} left")
            self.detail = " · ".join(parts)
            self.show()
        elif line.startswith(TITLE):
            self.title = line[len(TITLE):].strip()
            self.show(force=True)
        elif line.startswith(SAVED):
            self.saved.append(line[len(SAVED):].strip())
        elif line.startswith("ERROR:"):
            self.errors.append(line[len("ERROR:"):].strip())
        elif line.startswith(("[Merger]", "[ExtractAudio]", "[VideoConvertor]", "[FixupM3u8]")):
            self.stage = "Converting with ffmpeg"
            self.percent = None
            self.detail = ""
            self.show(force=True)


def main():
    request = json.loads(sys.stdin.readline())
    if request.get("api") != 1:
        send(error="ytdl needs Leaf extension API 1.")
        return
    job, problem = parse(request)
    if problem:
        send(error=problem)
        return
    yt_dlp = find_yt_dlp(job["yt_dlp"])
    if yt_dlp is None:
        send(error="ytdl can't find yt-dlp. Install it with `brew install yt-dlp ffmpeg`, "
                   "or set `yt_dlp` under `[extensions.ytdl]` in the file "
                   "`leaf config path` prints.")
        return
    try:
        os.makedirs(job["output"], exist_ok=True)
    except OSError as error:
        send(error=f"ytdl can't use the folder {short(job['output'])} ({error.strerror}). "
                   "Set `output_dir` under `[extensions.ytdl]`.")
        return

    folder = os.path.dirname(yt_dlp)
    env = {
        "PATH": ":".join([folder] + [f for f in SEARCH if f != folder]),
        "HOME": HOME,
        "LANG": "en_US.UTF-8",
        "PYTHONUNBUFFERED": "1",
    }
    download = Download(job)
    download.show(force=True)
    process = subprocess.Popen(
        command(yt_dlp, job), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, cwd=job["output"], env=env, text=True,
        encoding="utf-8", errors="replace", bufsize=1,
    )
    for line in process.stdout:
        download.read(line.rstrip("\r\n"))
    code = process.wait()

    if code != 0 or not download.saved:
        reason = download.errors[-1] if download.errors else f"yt-dlp exited with status {code}"
        send(error=f"ytdl couldn't download {job['url']}: {reason[:300]}")
        return
    names = "\n".join(short(path) for path in download.saved)
    send(text=f"Saved\n{download.title or job['url']}\n{download.header()}\n\n{names}")


if __name__ == "__main__":
    try:
        main()
    except (BrokenPipeError, KeyboardInterrupt):
        pass
