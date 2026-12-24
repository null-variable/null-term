#!/usr/bin/env python3
"""Compares terminals on startup (T1), throughput (T3, T7) and memory (T5). Unix only.

    cargo build --release
    bench/run.py null-term=target/release/null-term alacritty=/path/to/alacritty

Each terminal opens a window and runs this file as its shell. The probe asks for the cursor
position and waits for the reply, which a terminal sends only after parsing everything before it.
Startup therefore ends at the first reply, not at the first visible glyph, and includes starting
Python. Compare it between terminals rather than with an absolute target.
"""

import argparse
import json
import os
import shlex
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

MIB = 1024 * 1024
# What null-term's initial window holds, so every terminal draws the same grid.
COLS, ROWS = 88, 42
TIMEOUT = 120
LINES = {
    "ascii": "2026-01-01T00:00:00Z INFO request served path=/api/v1/items status=200 bytes=5123\n",
    "cjk": "한글 출력 처리량 확인 漢字 かな 🙂 mixed with plain text 0123456789\n",
}


def now():
    """Unlike time.monotonic() on macOS, comparable between processes."""
    return time.clock_gettime(time.CLOCK_MONOTONIC)


def command(name, binary):
    """The command that opens a window running $SHELL, or the given program."""
    if name == "alacritty":
        size = [f"window.dimensions.columns={COLS}", f"window.dimensions.lines={ROWS}"]
        options = [arg for option in size for arg in ("-o", option)]
        return lambda shell: [binary, "--config-file", "/dev/null", *options, "-e", shell]
    if name == "wezterm":
        size = ["--config", f"initial_cols={COLS}", "--config", f"initial_rows={ROWS}"]
        return lambda shell: [binary, "-n", *size, "start", "--always-new-process", "--", shell]
    if name == "ghostty":
        options = [
            "--config-default-files=false",
            f"--window-width={COLS}",
            f"--window-height={ROWS}",
            "--window-save-state=never",
            "--quit-after-last-window-closed=true",
            "--confirm-close-surface=false",
            "--shell-integration=none",
            "--auto-update=off",
        ]
        return lambda shell: [binary, *options, f"--command=direct:{shell}"]
    if name == "null-term":
        return lambda shell: [binary]
    sys.exit(f"unknown terminal: {name}")


def probe(results, mib):
    import termios
    import tty

    saved = termios.tcgetattr(0)
    tty.setraw(0)

    def sync():
        os.write(1, b"\x1b[6n")
        reply = b""
        # Typed keys may arrive first. Only a cursor report ends in R after an escape.
        while not (b"\x1b[" in reply and reply.endswith(b"R")):
            reply += os.read(0, 1)

    def report(**values):
        with open(results, "a") as file:
            file.write(json.dumps(values) + "\n")

    sync()
    ready = now()
    # Give the window time to settle at its final size before anything is measured.
    time.sleep(2)
    report(event="ready", at=ready, size=list(os.get_terminal_size(1)))
    time.sleep(1)
    for name, line in LINES.items():
        chunk = line.replace("\n", "\r\n").encode()
        chunk *= MIB // len(chunk)
        start = now()
        for _ in range(mib):
            view = memoryview(chunk)
            while view:
                view = view[os.write(1, view) :]
        sync()
        report(event=name, rate=len(chunk) * mib / MIB / (now() - start))
    time.sleep(1)
    report(event="done")
    time.sleep(1)
    termios.tcsetattr(0, termios.TCSANOW, saved)


def descendants(root):
    """Maps the pid of `root` and everything it started to resident KiB, without the probe."""
    table = subprocess.run(
        ["ps", "-axo", "pid=,ppid=,rss=,command="], capture_output=True, text=True, check=True
    ).stdout
    rows = [line.split(None, 3) for line in table.splitlines()]
    found = {root}
    while True:
        more = {int(row[0]) for row in rows if int(row[1]) in found} - found
        if not more:
            break
        found |= more
    return {
        int(row[0]): int(row[2])
        for row in rows
        if int(row[0]) in found and "--probe" not in row[-1]
    }


def measure(make_command, mib):
    with tempfile.TemporaryDirectory(prefix="nt-bench-", dir="/tmp") as folder:
        results = Path(folder, "results")
        shell = Path(folder, "shell")
        run = [sys.executable, str(Path(__file__).resolve()), "--probe", str(results)]
        shell.write_text(f"#!/bin/sh\nexec {shlex.join(run)} --mib {mib}\n")
        shell.chmod(0o755)
        env = {**os.environ, "SHELL": str(shell), "NULL_TERM_SOCKET": f"{folder}/mux.sock"}

        start = now()
        terminal = subprocess.Popen(
            make_command(str(shell)), env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        seen = {}
        processes = {}
        try:
            while "done" not in seen:
                if now() - start > TIMEOUT:
                    raise RuntimeError(f"timed out after {TIMEOUT}s, saw {list(seen)}")
                if terminal.poll() is not None:
                    raise RuntimeError(f"exited early with status {terminal.returncode}")
                time.sleep(0.05)
                lines = results.read_text().splitlines() if results.exists() else []
                for line in lines[len(seen) :]:
                    event = json.loads(line)
                    processes = descendants(terminal.pid)
                    seen[event["event"]] = {**event, "rss": sum(processes.values()) / 1024}
            try:
                terminal.wait(10)
            except subprocess.TimeoutExpired:
                pass
        finally:
            if terminal.poll() is None:
                # Includes the mux, which would otherwise wait for a new GUI.
                for pid in processes or [terminal.pid]:
                    try:
                        os.kill(pid, signal.SIGKILL)
                    # Some terminals start shells through `login`, which belongs to root.
                    except (ProcessLookupError, PermissionError):
                        pass
                terminal.wait()
        return seen["ready"]["size"], {
            "startup ms": (seen["ready"]["at"] - start) * 1000,
            **{f"{name} MiB/s": seen[name]["rate"] for name in LINES},
            "idle MiB": seen["ready"]["rss"],
            "full scrollback MiB": seen["done"]["rss"],
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("terminals", nargs="*", metavar="NAME=BINARY")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--mib", type=int, default=100, help="output per throughput test")
    parser.add_argument("--probe", help=argparse.SUPPRESS)
    # A terminal may add login shell flags.
    args, unknown = parser.parse_known_args()
    if args.probe:
        return probe(args.probe, args.mib)
    if unknown or not args.terminals:
        parser.error("expected NAME=BINARY")

    terminals = {}
    for terminal in args.terminals:
        name, _, binary = terminal.partition("=")
        terminals[name] = command(name, str(Path(binary).resolve()))
    samples = {name: [] for name in terminals}
    # Interleaved, so that a slow spell of the machine does not hit only one terminal.
    for _ in range(args.runs):
        for name, make_command in terminals.items():
            size, values = measure(make_command, args.mib)
            print(name, f"{size[0]}x{size[1]}", {k: round(v, 1) for k, v in values.items()}, flush=True)
            samples[name].append(values)

    print("\nmedian (largest deviation from it)")
    for name, runs in samples.items():
        print(name)
        for metric in runs[0]:
            values = [run[metric] for run in runs]
            median = statistics.median(values)
            spread = max(abs(value - median) for value in values) / median
            print(f"  {metric:<20} {median:8.1f}  ±{spread:.1%}")


if __name__ == "__main__":
    main()
