#!/usr/bin/env python3
"""Send Leaf the current time, then update it when the displayed time changes."""

import json
import sys
import time
from argparse import ArgumentParser, ArgumentError
from datetime import datetime
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError


def main():
    request = json.loads(sys.stdin.readline())
    if request["api"] != 1:
        sys.exit("clock requires Leaf extension API 1")
    parser = ArgumentParser(add_help=False, exit_on_error=False)
    parser.add_argument("--timezone")
    parser.add_argument("--format", choices=("12h", "24h"))
    parser.add_argument("--seconds", dest="show_seconds", action="store_true")
    parser.add_argument("--no-seconds", dest="show_seconds", action="store_false")
    parser.set_defaults(**request["settings"])
    try:
        args, unknown = parser.parse_known_args(request["args"])
        if unknown:
            raise ValueError()
        settings = vars(args)
    except (ArgumentError, ValueError):
        print(json.dumps({"error": "Use --timezone Asia/Kolkata, --format 12h or 24h, --seconds or --no-seconds."}))
        return
    try:
        zone = ZoneInfo(settings["timezone"])
    except (ValueError, ZoneInfoNotFoundError):
        print(json.dumps({"error": "Set extensions.clock.timezone to an IANA time zone, such as Asia/Kolkata."}))
        return

    twelve = settings["format"] == "12h"
    seconds = settings["show_seconds"]
    pattern = "%I:%M" if twelve else "%H:%M"
    if seconds:
        pattern += ":%S"
    if twelve:
        pattern += " %p"
    interval = 1 if seconds else 60
    while True:
        now = datetime.now(zone)
        text = f"{now.strftime(pattern)} {zone.key}"
        print(json.dumps({"text": text}), flush=True)
        time.sleep(interval - time.time() % interval)


if __name__ == "__main__":
    try:
        main()
    except (BrokenPipeError, KeyboardInterrupt):
        pass
