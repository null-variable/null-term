#!/usr/bin/env python3
"""Measures null-term's memory with many tabs and splits (T5). Unix only.

    cargo build --release -p null-term && cargo build --release -p mux --example panes
    bench/panes.py

Counts the GUI and the mux, without the programs in the panes. Each case is measured with empty
panes and with a full scrollback. Unlock the screen first: a hidden window may draw nothing.

On macOS the resident size still counts freed pages the system has not taken back, so the physical
footprint, which Activity Monitor shows, is printed as well.
"""

import os
import re
import shlex
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from run import descendants

RELEASE = Path(__file__).resolve().parent.parent / "target/release"
RUNS = 3
TIMEOUT = 30
CASES = [("tabs", 1), ("tabs", 10), ("splits", 16)]
# `descendants` leaves out commands with --probe.
FILL = """$| = 1; print "x" x 200, "\\n" for 1..$ARGV[2];
open F, ">>", $ARGV[1]; print F "ready\\n"; close F; sleep"""


def footprint(pid):
    output = subprocess.run(
        ["footprint", "-f", "bytes", "-p", str(pid)], capture_output=True, text=True, check=True
    ).stdout
    return int(re.search(r"phys_footprint: (\d+)", output)[1]) / 1024 / 1024


def measure(kind, count, lines):
    with tempfile.TemporaryDirectory(prefix="nt-bench-", dir="/tmp") as folder:
        ready = Path(folder, "ready")
        ready.touch()
        shell = Path(folder, "shell")
        fill = ["perl", "-e", FILL, "--", "--probe", str(ready), str(lines)]
        shell.write_text(f"#!/bin/sh\nexec {shlex.join(fill)}\n")
        shell.chmod(0o755)
        env = {**os.environ, "SHELL": str(shell), "NULL_TERM_SOCKET": f"{folder}/mux.sock"}

        def wait_for(panes):
            start = time.monotonic()
            while len(ready.read_text().splitlines()) < panes:
                if time.monotonic() - start > TIMEOUT:
                    raise RuntimeError(f"{kind} {count}: the panes did not start")
                time.sleep(0.05)

        gui = subprocess.Popen([RELEASE / "null-term"], env=env)
        try:
            wait_for(1)
            subprocess.run([RELEASE / "examples/panes", kind, str(count)], env=env, check=True)
            wait_for(count)
            # The rest of the output is parsed and drawn.
            time.sleep(3)
            processes = descendants(gui.pid)
            values = {"resident": sum(processes.values()) / 1024}
            if sys.platform == "darwin":
                values["footprint"] = sum(map(footprint, processes))
            return values
        finally:
            # Includes the mux, which would otherwise wait for a new GUI.
            for pid in descendants(gui.pid):
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            gui.wait()


def main():
    for lines in [0, 12_000]:
        print("full scrollback" if lines else "empty")
        for kind, count in CASES:
            runs = [measure(kind, count, lines) for _ in range(RUNS)]
            for metric in runs[0]:
                values = [run[metric] for run in runs]
                shown = ", ".join(f"{value:.1f}" for value in values)
                median = statistics.median(values)
                print(f"  {kind} {count:<3} {metric:<9} {median:7.1f} MiB  ({shown})", flush=True)


if __name__ == "__main__":
    main()
